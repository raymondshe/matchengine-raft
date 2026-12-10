// Chain polling with request-generation guarding.
//
// A pricer-backed target returns the whole underlying chain (all configured
// strikes) from one call. Without a pricer the ledger fallback returns only
// the target's own contract, so a multi-target demo merges those per-target
// pages and dedupes by contract id.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { getOptionChain, type OptionChainRow } from "../lib/options";
import { isTransientFeedError } from "../lib/feedErrors";
import { stressChainRows } from "../lib/optionsStress";
import type { DeskTarget } from "../lib/types";

const CHAIN_INTERVAL_MS = 1000;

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
): OptionsChainState {
  const [rows, setRows] = useState<OptionChainRow[]>([]);
  const [loading, setLoading] = useState(true);
  const [warning, setWarning] = useState<string | null>(null);
  const [revision, setRevision] = useState(0);
  const generation = useRef(0);
  const busy = useRef(false);

  const targetKey = useMemo(
    () => targets.map((target) => target.id).sort().join(","),
    [targets],
  );

  useEffect(() => {
    generation.current += 1;
    const request = generation.current;
    setRows([]);
    setLoading(true);
    setWarning(null);
    if (import.meta.env.DEV) {
      const params = new URLSearchParams(window.location.search);
      const stress = Number(params.get("optionsStress") ?? 0);
      if (Number.isFinite(stress) && stress >= 10) {
        let tick = 0;
        const emit = () => {
          tick += 1;
          setRows(stressChainRows(stress, underlying ?? "QQQ", tick));
        };
        emit();
        setLoading(false);
        const timer = setInterval(emit, 1_000);
        return () => clearInterval(timer);
      }
    }
    if (!source) return;

    let cancelled = false;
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
        for (const page of pages) {
          for (const row of page.contracts) {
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
        setRows(merged);
        setWarning(null);
      } catch (error) {
        if (
          !cancelled &&
          request === generation.current &&
          !isTransientFeedError(error)
        ) {
          setWarning(error instanceof Error ? error.message : String(error));
        }
      } finally {
        busy.current = false;
        if (!cancelled && request === generation.current) setLoading(false);
      }
    };

    void tick();
    const timer = setInterval(tick, CHAIN_INTERVAL_MS);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [source, targetKey, underlying, revision, targets]);

  const refresh = useCallback(() => setRevision((value) => value + 1), []);

  return { rows, source, loading, warning, refresh };
}
