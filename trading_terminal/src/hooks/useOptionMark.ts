// Underlying/contract mark poll for the options header and selected ticket.
// One request returns the underlying price, IV/Greeks and stress margins.

import { useEffect, useState } from "react";
import { getOptionMark, type OptionMark } from "../lib/options";
import type { DeskTarget } from "../lib/types";

const MARK_INTERVAL_MS = 1500;

export function useOptionMark(target: DeskTarget | null): OptionMark | null {
  const [mark, setMark] = useState<OptionMark | null>(null);

  useEffect(() => {
    setMark(null);
    if (!target) return;
    let cancelled = false;
    const tick = async () => {
      if (document.hidden) return;
      try {
        const next = await getOptionMark(target.id);
        if (!cancelled) setMark(next);
      } catch {
        // Keep the last mark; the chain and ticket surface freshness.
      }
    };
    void tick();
    const timer = setInterval(tick, MARK_INTERVAL_MS);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [target]);

  return mark;
}
