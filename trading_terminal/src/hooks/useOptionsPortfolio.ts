// Per-contract positions, transfers and settlements across the options cell.
// Each BFF options target reads its own contract's `user_state`; the terminal
// merges them for the bottom panel and chain position cells.

import { useCallback, useEffect, useState } from "react";
import { getOptionState, type OptionStateResponse } from "../lib/options";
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
            return { target, state } satisfies OptionsPortfolioEntry;
          } catch {
            return null;
          }
        }),
      );
      if (cancelled) return;
      const next = results.filter(
        (entry): entry is OptionsPortfolioEntry =>
          entry !== null && Boolean(entry.state?.state),
      );
      setEntries(next);
      setWarning(next.length === 0 ? "no options account state available" : null);
    };

    void tick();
    const timer = setInterval(tick, PORTFOLIO_INTERVAL_MS);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [targetKey, userId, revision, targets]);

  const refresh = useCallback(() => setRevision((value) => value + 1), []);

  return { entries, warning, refresh };
}
