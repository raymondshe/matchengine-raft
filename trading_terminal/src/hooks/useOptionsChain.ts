// Chain polling with request-generation guarding.
//
// A pricer-backed target returns the whole underlying chain (all configured
// strikes) from one call. Without a pricer the ledger fallback returns only
// the target's own contract, so a multi-target demo merges those per-target
// pages and dedupes by contract id.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { getOptionChain, type OptionChainRow, type OptionMarkTick } from "../lib/options";
import { isTransientFeedError } from "../lib/feedErrors";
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
  const [revision, setRevision] = useState(0);
  const generation = useRef(0);
  const busy = useRef(false);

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
  // static chain from it instead of reading the pricer chain: last/volume and
  // marks arrive on the public socket, so no REST snapshot is needed.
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
    setRawRows([]);
    setLoading(true);
    setWarning(null);
    if (import.meta.env.DEV) {
      const params = new URLSearchParams(window.location.search);
      const stress = Number(params.get("optionsStress") ?? 0);
      if (Number.isFinite(stress) && stress >= 10) {
        let tick = 0;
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
    const hasCatalog = catalogRows.length > 0;
    if (hasCatalog) {
      setRawRows(catalogRows);
      setLoading(false);
    }
    if (!source) return;

    let cancelled = false;
    let retryTimer: ReturnType<typeof setTimeout> | undefined;
    const tick = async () => {
      if (busy.current || document.hidden) return;
      busy.current = true;
      try {
        let pages;
        if (source.options_pricer) {
          try {
            pages = [await getOptionChain(source.id, undefined, 500)];
          } catch {
            // The pricer is optional; fall back to the per-target ledger
            // chain so a degraded cell still shows its own contract.
            pages = await Promise.all(
              targets.map((target) => getOptionChain(target.id, undefined, 500)),
            );
          }
        } else {
          pages = await Promise.all(
            targets.map((target) => getOptionChain(target.id, undefined, 500)),
          );
        }
        if (cancelled || request !== generation.current) return;
        const seen = new Set<number>();
        const merged: OptionChainRow[] = [];
        // A pricer chain can contain contracts the BFF has not mapped to an
        // engine target. Showing one would let the ticket reserve collateral
        // for a contract no dispatcher can write, so keep only tradeable rows
        // when the target list advertises contract ids.
        const mapped = new Set(
          targets
            .map((target) => target.options_contract)
            .filter((value): value is number => typeof value === "number" && value > 0),
        );
        const now = Date.now();
        for (const page of pages) {
          for (const row of page.contracts) {
            if (row.expiryTs <= now) continue;
            if (seen.has(row.contract)) continue;
            if (mapped.size > 0 && !mapped.has(row.contract)) continue;
            seen.add(row.contract);
            merged.push(row);
          }
        }
        merged.sort(
          (a, b) =>
            a.expiryTs - b.expiryTs ||
            a.strike.localeCompare(b.strike, undefined, { numeric: true }) ||
            a.option_side.localeCompare(b.option_side),
        );
        if (hasCatalog) {
          // Seed last/OI/volume from one snapshot; the catalog owns structure
          // and the websocket owns subsequent marks/last/volume/OI.
          const byContract = new Map(merged.map((row) => [row.contract, row]));
          setRawRows(
            catalogRows.map((row) => {
              const live = byContract.get(row.contract);
              if (!live) return row;
              return {
                ...row,
                last: live.last || row.last,
                volume: live.volume || row.volume,
                openInterest: live.openInterest || row.openInterest,
              };
            }),
          );
        } else {
          setRawRows(merged);
        }
        setWarning(null);
      } catch (error) {
        if (!cancelled && request === generation.current) {
          if (!isTransientFeedError(error)) {
            setWarning(error instanceof Error ? error.message : String(error));
          }
          // Retry a transient 503/network chain failure with a bounded backoff.
          if (retryTimer === undefined) {
            retryTimer = setTimeout(() => {
              retryTimer = undefined;
              if (!cancelled && request === generation.current) void tick();
            }, 1_000);
          }
        }
      } finally {
        busy.current = false;
        if (!cancelled && request === generation.current) setLoading(false);
      }
    };

    void tick();
    return () => {
      cancelled = true;
      if (retryTimer !== undefined) clearTimeout(retryTimer);
    };
    // The catalog rows are derived from `structureKey`; the source id and
    // family revision are the only external refresh triggers.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [structureKey, sourceId, underlying, revision, chainRevision]);

  // Patch the live public mark/IV/Greeks/stress/BBO into the snapshot rows.
  const rows = useMemo(() => {
    if (marks.size === 0) return rawRows;
    return rawRows.map((row) => {
      const tick = marks.get(row.contract);
      if (!tick) return row;
      return {
        ...row,
        mark: tick.mark || row.mark,
        iv: tick.iv || row.iv,
        last: tick.last && tick.last !== "0" ? tick.last : row.last,
        volume: tick.volume && tick.volume !== "0" ? tick.volume : row.volume,
        bidIv: tick.bid ? tick.bidIv : null,
        askIv: tick.ask ? tick.askIv : null,
        greeks: tick.greeks,
        stressImPerContract: tick.stressIm,
        stressMmPerContract: tick.stressMm,
        // The engine BBO is authoritative for the book columns. A zero side
        // clears any REST/pricer fallback instead of showing a synthetic quote.
        bid: tick.bid ?? "0",
        ask: tick.ask ?? "0",
        tsMs: tick.tsMs || row.tsMs,
      };
    });
  }, [rawRows, marks]);

  const refresh = useCallback(() => setRevision((value) => value + 1), []);

  return { rows, source, loading, warning, refresh };
}
