// Per-contract positions, transfers and settlements across the options cell.
// Each BFF options target reads its own contract's `user_state`; the terminal
// merges them for the bottom panel and chain position cells.

import { useCallback, useEffect, useState } from "react";
import { getOptionState, type OptionStateResponse } from "../lib/options";
import { isTransientFeedError } from "../lib/feedErrors";
import type { DeskTarget } from "../lib/types";

const PORTFOLIO_INTERVAL_MS = 2000;

export interface OptionsPortfolioEntry {
  target: DeskTarget;
  state: OptionStateResponse;
}

export interface OptionsPortfolioState {
  entries: OptionsPortfolioEntry[];
  warning: string | null;
  refresh: () => void;
}

export function useOptionsPortfolio(
  targets: DeskTarget[],
  userId: number,
  externalRevision = 0,
): OptionsPortfolioState {
  const [entries, setEntries] = useState<OptionsPortfolioEntry[]>([]);
  const [warning, setWarning] = useState<string | null>(null);
  const [revision, setRevision] = useState(0);

  const targetKey = targets.map((target) => target.id).sort().join(",");

  useEffect(() => {
    let cancelled = false;
    setEntries([]);
    setWarning(null);
    if (targets.length === 0) return;

    const tick = async () => {
      if (document.hidden) return;
      const results = await Promise.all(
        targets.slice(0, 64).map(async (target) => {
          try {
            const state = await getOptionState(target.id, userId);
            return { target, state, error: null as unknown };
          } catch (error) {
            return { target, state: null, error };
          }
        }),
      );
      if (cancelled) return;
      const next = results
        .filter(
          (entry): entry is { target: DeskTarget; state: OptionStateResponse; error: null } =>
            entry.state !== null && Boolean(entry.state.state),
        )
        .map(({ target, state }) => ({ target, state }));
      if (next.length > 0) {
        setEntries(next);
        setWarning(null);
        return;
      }
      // A BFF roll can fail every request for a second or two. Keep the last
      // good portfolio and stay quiet; only a real empty/API result warns.
      const errors = results.map((entry) => entry.error).filter((error) => error !== null);
      if (errors.length === results.length && errors.every(isTransientFeedError)) return;
      setEntries([]);
      setWarning("no options account state available");
    };

    void tick();
    const timer = setInterval(tick, PORTFOLIO_INTERVAL_MS);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [targetKey, userId, revision, externalRevision, targets]);

  const refresh = useCallback(() => setRevision((value) => value + 1), []);

  return { entries, warning, refresh };
}
