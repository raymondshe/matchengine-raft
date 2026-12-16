// Pure desk order patch for normalized Binance-style execution reports.
//
// The private stream emits `executionReport` (spot) / `ORDER_TRADE_UPDATE`
// (perp) frames before the raw event page. Patching open orders here lets a
// fill/cancel update the table without a `/demo/api/state` snapshot read; any
// unpatched event still falls back to that snapshot path in `useDesk`.

import type {
  DeskOrderEntry,
  DeskOrderReport,
  DeskState,
} from "./types";
import { subtractAmounts } from "./format";

export function patchDeskStateOrder(
  current: DeskState,
  report: DeskOrderReport,
): DeskState {
  const sequence = Number(report.i);
  if (!Number.isFinite(sequence) || sequence <= 0) return current;
  const previous = report.prev == null ? null : Number(report.prev);
  const rejected = report.x === "REJECTED" || report.X === "REJECTED";
  const terminal = ["FILLED", "CANCELED", "CANCELLED", "EXPIRED"].includes(
    report.X,
  );
  const creating = ["NEW", "REPLACED", "AMENDMENT"].includes(report.x);
  if (rejected) {
    // A rejected cancel/amend leaves the resting order unchanged; a rejected
    // placement has no row yet. Never remove an existing order for a rejection.
    return current;
  }
  const patchOrders = (items: DeskOrderEntry[], allowCreate: boolean) => {
    const existing = items.find(
      (entry) =>
        entry.order.sequence === sequence ||
        (previous !== null && entry.order.sequence === previous),
    );
    let next = items.filter(
      (entry) =>
        entry.order.sequence !== sequence &&
        (previous === null || entry.order.sequence !== previous),
    );
    if (!terminal && (existing || (allowCreate && creating))) {
      const base = existing?.order;
      let volume = base?.volume ?? report.remaining ?? report.q;
      if (existing && report.x === "TRADE" && report.l) {
        volume = subtractAmounts(volume, report.l);
      } else if (!existing) {
        volume = report.remaining ?? report.q;
      }
      const entry: DeskOrderEntry = {
        order: {
          sequence,
          side: report.S === "BUY" ? "Buy" : "Sell",
          price: report.p || base?.price || "0",
          volume,
          live: report.o === "MARKET" ? "Market" : "Limit",
          tif: base?.tif ?? report.f,
          post_only: base?.post_only ?? false,
          display_volume: base?.display_volume ?? "0",
          hidden_volume: base?.hidden_volume ?? "0",
          stop_price: base?.stop_price ?? report.sp ?? "0",
        },
        economics: existing?.economics ?? null,
      };
      next = [entry, ...next];
    }
    return { items: next, delta: next.length - items.length };
  };
  const orders = patchOrders(current.orders.items, true);
  const stops = current.stops.items.filter(
    (entry) =>
      entry.order.sequence !== sequence &&
      (previous === null || entry.order.sequence !== previous),
  );
  return {
    ...current,
    orders: {
      items: orders.items,
      total: Math.max(0, current.orders.total + orders.delta),
    },
    stops: { ...current.stops, items: stops },
  };
}
