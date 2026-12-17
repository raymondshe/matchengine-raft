// Pure desk order patch for normalized Binance-style execution reports.
//
// The private stream emits `executionReport` (spot) / `ORDER_TRADE_UPDATE`
// (perp) frames before the raw event page. Patching open orders here lets a
// fill/cancel update the table without a `/demo/api/state` snapshot read; any
// unpatched event still falls back to that snapshot path in `useDesk`.

import type {
  DeskAccountPositionUpdate,
  DeskAccountUpdate,
  DeskConditionalOrder,
  DeskOrderEntry,
  DeskOrderReport,
  DeskPerpMark,
  DeskPerpPosition,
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
      let volume: string;
      if (existing && report.x === "TRADE") {
        const current = base?.volume ?? report.remaining ?? report.q;
        volume = report.l ? subtractAmounts(current, report.l) : current;
      } else {
        // NEW/REPLACED/AMENDMENT carry the post-event open volume; prefer it
        // over the pre-amend row's volume so an amend patches without a
        // `/demo/api/state` snapshot.
        volume = report.remaining ?? report.q ?? base?.volume ?? "0";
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


/**
 * Patch perp positions from `ACCOUNT_UPDATE` while preserving the current
 * replicated mark (or the state snapshot's mark for the same instrument).
 * Never drop a known mark to null just because the delta omits it (TERM-203).
 */
export function patchDeskPositions(
  current: DeskPerpPosition[] | null,
  rows: DeskAccountPositionUpdate[] | undefined,
  stateMark: DeskPerpMark | null,
  stateInstrument: number | undefined,
  userId: number,
): DeskPerpPosition[] | null {
  if (!Array.isArray(rows)) return current;
  const byInstrument = new Map<number, DeskPerpPosition>();
  for (const entry of current ?? []) {
    byInstrument.set(entry.position.instrument, entry);
  }
  return rows.map((row) => {
    const instrument = Number(row.i ?? 0);
    const existing = byInstrument.get(instrument);
    const mark: DeskPerpMark | null =
      existing?.mark ??
      (stateMark && stateInstrument === instrument ? stateMark : null);
    return {
      position: {
        user: existing?.position.user ?? userId,
        instrument,
        size: row.pa,
        entry_price: row.ep,
        margin: row.iw,
        realized_pnl: row.pnl ?? existing?.position.realized_pnl ?? "0",
        funding_index: row.fi ?? existing?.position.funding_index ?? "0",
        liquidation_price: row.liq ?? existing?.position.liquidation_price ?? "0",
        state: existing?.position.state ?? "open",
        opened_seq: existing?.position.opened_seq ?? 0,
        updated_seq: existing?.position.updated_seq ?? 0,
      },
      mark,
    };
  });
}


/**
 * Normalize a private-stream order frame. Spot `executionReport` frames are
 * flat, while perp `ORDER_TRADE_UPDATE` frames carry the Binance-shaped nested
 * `o` payload. Flatten the perp body so patching, ticket banners and
 * notifications share one shape.
 */
export function normalizeOrderReport(frame: Record<string, unknown>): DeskOrderReport {
  const nested =
    frame.o && typeof frame.o === "object" ? (frame.o as Record<string, unknown>) : null;
  if (!nested) return frame as unknown as DeskOrderReport;
  return { ...frame, ...nested } as unknown as DeskOrderReport;
}


/**
 * Mark the matching pending conditional triggered when its generated engine
 * order appears on the private stream. The ledger reuses the conditional's
 * `client_key` for the triggered order; the normalized frame `c` carries that
 * key when no string client order id exists.
 */
export function patchDeskConditionals(
  current: DeskConditionalOrder[],
  report: Pick<DeskOrderReport, "c" | "x">,
): DeskConditionalOrder[] {
  if (!report.c || !["NEW", "TRADE", "REPLACED", "AMENDMENT"].includes(report.x)) {
    return current;
  }
  if (!current.some((entry) => entry.state === "pending" && entry.client_key === report.c)) {
    return current;
  }
  return current.map((entry) =>
    entry.state === "pending" && entry.client_key === report.c
      ? { ...entry, state: "triggered" }
      : entry,
  );
}

/**
 * Apply a pushed perp `ACCOUNT_UPDATE` to both the standalone positions list
 * and the cached perp state block. Keeps marks when a delta omits them and
 * updates account/risk fields pushed by the BFF.
 */
export function patchDeskAccountState(
  state: DeskState,
  positions: DeskPerpPosition[] | null,
  update: DeskAccountUpdate,
  userId: number,
): { state: DeskState; positions: DeskPerpPosition[] | null } {
  const nextMark =
    update.mark !== undefined ? update.mark : (state.perp?.mark ?? null);
  let nextPositions = patchDeskPositions(
    positions,
    update.a?.P,
    nextMark,
    state.perp?.instrument,
    userId,
  );
  // A mark-only push still refreshes every displayed position's (and the
  // aggregate PnL's) mark without another REST snapshot.
  if (nextPositions && update.a?.P === undefined && update.mark !== undefined) {
    nextPositions = nextPositions.map((entry) => ({
      ...entry,
      mark: nextMark,
    }));
  }
  let nextState = state;
  if (state.perp) {
    const perp = { ...state.perp };
    let changed = false;
    if (update.acct) {
      perp.account = update.acct;
      changed = true;
    }
    if (nextPositions !== null) {
      perp.positions = nextPositions;
      changed = true;
    }
    if (update.mark !== undefined) {
      perp.mark = update.mark;
      changed = true;
    }
    if (update.instrument_risk !== undefined) {
      perp.risk = update.instrument_risk;
      changed = true;
    }
    if (update.account_risk !== undefined) {
      perp.account_risk = update.account_risk;
      changed = true;
    }
    if (changed) nextState = { ...state, perp };
  }
  return { state: nextState, positions: nextPositions };
}
