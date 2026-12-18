// Chain snapshot loading with request-generation guarding and bounded retry.
//
// A pricer-backed target returns the whole underlying chain (all configured
// strikes) from one call. Without a pricer the ledger fallback returns only
// the target's own contract, so a capped legacy path merges a few per-target
// pages after the primary read succeeds. A failed read keeps the last good
// snapshot, surfaces a degraded state and retries with bounded backoff/jitter;
// it never fans out across every configured option target.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { type OptionChainRow, type OptionMarkTick } from "../lib/options";
import {
  OptionChainRetry,
  applyLiveMarkOverrides,
  fetchOptionChainRows,
  filterMappedChainRows,
  isTransientChainError,
  mergeChainProjection,
  runOptionChainLoop,
} from "../lib/optionsChain";
import { listedOptionTarget } from "../lib/optionLifecycle";
import { stressChainRows } from "../lib/optionsStress";
import type { DeskTarget } from "../lib/types";

// Catalog targets build the chain locally. An older target file without
// expiry/strike/right terms gets one bounded chain snapshot on mount; it is
// not polled. Marks/last/volume arrive in @optionMarkPrice and OI on
// @optionOpenInterest, so no recurring chain read is needed.

export interface OptionsChainState {
  rows: OptionChainRow[];
  source: DeskTarget | null;
  loading: boolean;
  warning: string | null;
  refresh: () => void;
  /** True when the last chain read failed and rows are last-good/catalog. */
  degraded: boolean;
  /** Delay before the next automatic retry (milliseconds), if known. */
  retryInMs: number | null;
  /** True once repeated failures pause automatic probes until refresh. */
  circuitOpen: boolean;
  /** Timestamp of the last successful chain snapshot (or catalog seed). */
  lastGoodAt: number | null;
}

export function useOptionsChain(
  targets: DeskTarget[],
  source: DeskTarget | null,
  underlying: string | null,
  marks: Map<number, OptionMarkTick>,
): OptionsChainState {
  const [rawRows, setRawRows] = useState<OptionChainRow[]>([]);
  const [loading, setLoading] = useState(true);
  const [warning, setWarning] = useState<string | null>(null);
  const [degraded, setDegraded] = useState(false);
  const [retryInMs, setRetryInMs] = useState<number | null>(null);
  const [circuitOpen, setCircuitOpen] = useState(false);
  const [lastGoodAt, setLastGoodAt] = useState<number | null>(null);
  const [revision, setRevision] = useState(0);
  const generation = useRef(0);
  const retryRef = useRef(new OptionChainRetry());
  const chainKeyRef = useRef("");
  const lastGoodRef = useRef<number | null>(null);

  // Structure and the LiveContract family revision decide when to re-seed.
  // A phase/readiness poll that leaves the chain unchanged must not tear down
  // the snapshot or issue a new chain read (#53c).
  const structureKey = useMemo(
    () =>
      targets
        .map((target) =>
          [
            target.id,
            target.options_contract,
            target.options_expiry_ts,
            target.options_strike,
            target.options_right,
            target.options_symbol,
            target.status ?? "",
            target.tradingStatus ?? "",
            target.lastTradeTs ?? "",
            target.cutoffTime ?? "",
          ].join(":"),
        )
        .sort()
        .join("|"),
    [targets],
  );
  const chainRevision = useMemo(
    () => Math.max(0, ...targets.map((target) => target.chain_revision ?? 0)),
    [targets],
  );
  const sourceId = source?.id ?? null;

  // The catalog already carries every tradeable contract's terms. Build the
  // static chain from it; the REST snapshot seeds quote fields and the
  // websocket owns subsequent live overrides.
  const catalogRows = useMemo<OptionChainRow[]>(() => {
    const rows: OptionChainRow[] = [];
    const now = Date.now();
    for (const target of targets) {
      const contract = target.options_contract;
      const expiryTs = target.options_expiry_ts;
      const strike = target.options_strike?.trim();
      const right = target.options_right?.trim().toLowerCase();
      if (!contract || !expiryTs || !strike || !right) return [];
      if (!listedOptionTarget(target, now)) continue;
      const isCall = right === "call" || right === "c" || right === "buy";
      rows.push({
        symbol: target.options_symbol?.trim() || target.id,
        option_side: isCall ? "CALL" : "PUT",
        contract,
        expiryTs,
        right: isCall ? "Call" : "Put",
        strike,
        status: target.status,
        tradingStatus: target.tradingStatus,
        lastTradeTs: target.lastTradeTs ?? null,
        settlementTs: target.settlementTs ?? null,
        cutoffTime: target.cutoffTime ?? null,
        bid: "0",
        ask: "0",
        last: "0",
        mark: "0",
        iv: "0",
        greeks: { delta: "0", gamma: "0", vega: "0", theta: "0", rho: "0" },
        openInterest: "0",
        volume: "0",
        stressImPerContract: "0",
        stressMmPerContract: "0",
        tsMs: 0,
      });
    }
    rows.sort(
      (a, b) =>
        a.expiryTs - b.expiryTs ||
        a.strike.localeCompare(b.strike, undefined, { numeric: true }) ||
        a.option_side.localeCompare(b.option_side),
    );
    return rows;
  }, [targets]);

  useEffect(() => {
    generation.current += 1;
    const request = generation.current;
    const key = `${underlying ?? ""}|${sourceId ?? ""}|${structureKey}`;
    const keyChanged = chainKeyRef.current !== key;
    if (keyChanged) {
      chainKeyRef.current = key;
      retryRef.current = new OptionChainRetry();
      const seededAt = catalogRows.length > 0 ? Date.now() : null;
      lastGoodRef.current = seededAt;
      setRawRows(catalogRows);
      setLoading(catalogRows.length === 0);
      setWarning(null);
      setDegraded(false);
      setRetryInMs(null);
      setCircuitOpen(false);
      setLastGoodAt(seededAt);
    } else {
      // Manual refresh keeps the last good rows visible while re-reading.
      setLoading(lastGoodRef.current === null);
    }
    if (import.meta.env.DEV) {
      const params = new URLSearchParams(window.location.search);
      const stress = Number(params.get("optionsStress") ?? 0);
      if (Number.isFinite(stress) && stress >= 10) {
        let tick = 642;
        const emit = () => {
          tick += 1;
          setRawRows(stressChainRows(stress, underlying ?? "QQQ", tick));
        };
        emit();
        setLoading(false);
        const timer = setInterval(emit, 1_000);
        return () => clearInterval(timer);
      }
    }
    if (!source) {
      setLoading(false);
      return;
    }

    let cancelled = false;
    let retryTimer: ReturnType<typeof setTimeout> | undefined;
    let retryResolver: (() => void) | undefined;
    const hasCatalog = catalogRows.length > 0;
    const wait = (delayMs: number) =>
      new Promise<void>((resolve) => {
        retryResolver = resolve;
        retryTimer = setTimeout(() => {
          retryTimer = undefined;
          retryResolver = undefined;
          resolve();
        }, delayMs);
      });

    void runOptionChainLoop<OptionChainRow[]>({
      retry: retryRef.current,
      wait,
      isCancelled: () => cancelled || request !== generation.current,
      load: async () => {
        const rows = await fetchOptionChainRows({ source, targets });
        return filterMappedChainRows(rows, targets, Date.now());
      },
      onSuccess: (rows) => {
        if (cancelled || request !== generation.current) return;
        const merged = hasCatalog ? mergeChainProjection(catalogRows, rows) : rows;
        const at = Date.now();
        lastGoodRef.current = at;
        setRawRows(merged);
        setLoading(false);
        setWarning(null);
        setDegraded(false);
        setRetryInMs(null);
        setCircuitOpen(false);
        setLastGoodAt(at);
      },
      onFailure: (error, outcome) => {
        if (cancelled || request !== generation.current) return;
        setLoading(false);
        setDegraded(true);
        setRetryInMs(outcome.delayMs);
        setCircuitOpen(outcome.circuitOpen);
        if (!isTransientChainError(error)) {
          setWarning(error instanceof Error ? error.message : String(error));
        }
      },
    });

    return () => {
      cancelled = true;
      if (retryTimer !== undefined) clearTimeout(retryTimer);
      retryResolver?.();
    };
    // The catalog rows are derived from `structureKey`; the source id and
    // family revision are the only external refresh triggers.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [structureKey, sourceId, underlying, revision, chainRevision]);

  // Patch the live public mark/IV/Greeks/stress/BBO over the REST/catalog rows.
  const rows = useMemo(
    () => applyLiveMarkOverrides(rawRows, marks),
    [rawRows, marks],
  );

  const refresh = useCallback(() => {
    retryRef.current = new OptionChainRetry();
    setRevision((value) => value + 1);
  }, []);

  return {
    rows,
    source,
    loading,
    warning,
    refresh,
    degraded,
    retryInMs,
    circuitOpen,
    lastGoodAt,
  };
}
