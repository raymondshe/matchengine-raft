// Ledger-wide option orders for the current user. The BFF reads
// `orders:<user>` / `open_orders:<user>` from the options ledger, so one
// request covers every contract in the cell.

import { useCallback, useEffect, useRef, useState } from "react";
import { getOptionOrders, type OptionOrderView } from "../lib/options";
import { isTransientFeedError } from "../lib/feedErrors";
import type { DeskTarget } from "../lib/types";

const ORDERS_INTERVAL_MS = 1200;

export interface OptionsOrdersState {
  orders: OptionOrderView[];
  warning: string | null;
  refresh: () => void;
}

export function useOptionsOrders(
  source: DeskTarget | null,
  userId: number,
  externalRevision = 0,
): OptionsOrdersState {
  const [orders, setOrders] = useState<OptionOrderView[]>([]);
  const [warning, setWarning] = useState<string | null>(null);
  const [revision, setRevision] = useState(0);
  const busy = useRef(false);

  useEffect(() => {
    setOrders([]);
    setWarning(null);
    if (!source) return;
    let cancelled = false;

    const tick = async () => {
      if (busy.current || document.hidden) return;
      busy.current = true;
      try {
        const rows = await getOptionOrders(source.id, userId, false, 128);
        if (!cancelled) {
          setOrders(rows);
          setWarning(null);
        }
      } catch (error) {
        if (!cancelled && !isTransientFeedError(error)) {
          setWarning(error instanceof Error ? error.message : String(error));
        }
      } finally {
        busy.current = false;
      }
    };

    void tick();
    const timer = setInterval(tick, ORDERS_INTERVAL_MS);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [source, userId, revision, externalRevision]);

  const refresh = useCallback(() => setRevision((value) => value + 1), []);

  return { orders, warning, refresh };
}
