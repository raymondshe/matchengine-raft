// Pure desk order patch for normalized Binance-style execution reports.
//
// The private stream emits `executionReport` (spot) / `ORDER_TRADE_UPDATE`
// (perp) frames before the raw event page. Patching open orders here lets a
// fill/cancel update the table without a REST snapshot read; explicit writes
// and errors reconcile through the scoped openOrders/perp-account reads.

import type {
  DeskAccountPositionUpdate,
  DeskAccountUpdate,
  DeskConditionalOrder,
  DeskOrderEntry,
  DeskOrderReport,
  DeskPerpMark,
  DeskPerpPosition,
  DeskPerpState,
  DeskState,
  Economics,
} from "./types";
import { subtractAmounts } from "./format";
import {
  derivativeMetaFromEconomics,
  estimateDerivativeEconomics,
  type DerivativeEconomicsMeta,
} from "./deskFreeze";

/** Order terms that determine the BFF's spot/perp freeze estimate. */
function orderTermsUnchanged(
  existing: DeskOrderEntry | undefined,
  order: DeskOrderEntry["order"],
): boolean {
  return Boolean(
    existing &&
      existing.order.side === order.side &&
      existing.order.price === order.price &&
      existing.order.volume === order.volume &&
      existing.order.live === order.live &&
      existing.order.tif === order.tif,
  );
}

type DerivativeProduct = "perpetual" | "delivery";

function derivativeProduct(
  current: DeskState,
  existing?: DeskOrderEntry,
): DerivativeProduct | null {
  const explicit = current.product?.trim().toLowerCase();
  if (explicit === "perpetual" || explicit === "delivery") return explicit;
  if (explicit) return null;
  const fromExisting = existing?.economics?.product;
  return fromExisting === "perpetual" || fromExisting === "delivery"
    ? fromExisting
    : null;
}

function derivativeTemplate(
  current: DeskState,
  existing: DeskOrderEntry | undefined,
  product: DerivativeProduct,
): { meta: DerivativeEconomicsMeta; order: DeskOrderEntry["order"] } | null {
  if (existing?.economics) {
    const meta = derivativeMetaFromEconomics(existing.economics, existing.order);
    if (meta && meta.product === product) return { meta, order: existing.order };
  }
  for (const entry of [...current.orders.items, ...current.stops.items]) {
    const meta = derivativeMetaFromEconomics(entry.economics, entry.order);
    if (meta && meta.product === product) return { meta, order: entry.order };
  }
  return null;
}

function patchedEconomics(
  current: DeskState,
  existing: DeskOrderEntry | undefined,
  order: DeskOrderEntry["order"],
  report: DeskOrderReport,
): Economics | null {
  if (orderTermsUnchanged(existing, order) && existing?.economics) {
    return existing.economics;
  }
  const product = derivativeProduct(current, existing);
  if (!product) return null;
  const template = derivativeTemplate(current, existing, product);
  if (!template) return null;
  const reduceOnly =
    typeof report.R === "boolean" ? report.R : template.meta.reduceOnly;
  return estimateDerivativeEconomics(order, current.symbol?.config ?? null, template.meta, {
    reduceOnly,
    fallbackPrice: current.book?.last_trade_price ?? null,
  });
}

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
        // REST snapshot.
        volume = report.remaining ?? report.q ?? base?.volume ?? "0";
      }
      const product = derivativeProduct(current, existing);
      const template =
        product === null ? null : derivativeTemplate(current, existing, product);
      const order: DeskOrderEntry["order"] = {
        // Preserve fee rates and volume metadata carried by the `/state`
        // snapshot so a patched row can still be priced client-side.
        ...(base ?? {}),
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
      };
      if (product) {
        // A brand-new derivative row carries no snapshot metadata, so inherit
        // the fee/unit fields from a sibling or the previous row before the
        // debounced fresh `/state` read settles.
        order.maker_fee_rate ??= template?.order.maker_fee_rate ?? "0";
        order.taker_fee_rate ??= template?.order.taker_fee_rate ?? "0";
        order.volume_unit ??= template?.order.volume_unit ?? "base";
      }
      const entry: DeskOrderEntry = {
        order,
        // Private order frames carry no economics. Re-price derivatives (and
        // keep an unchanged spot estimate) from the preserved order/ledger
        // metadata; spot rows fall back to `estimateSpotFreeze` in the table.
        economics: patchedEconomics(current, existing, order, report),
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

/** Apply one pushed perp `ACCOUNT_UPDATE` to the user-scoped account block. */
export function patchDeskPerpState(
  perp: DeskPerpState,
  positions: DeskPerpPosition[] | null,
  update: DeskAccountUpdate,
  userId: number,
): { perp: DeskPerpState; positions: DeskPerpPosition[] | null } {
  const nextMark =
    update.mark !== undefined ? update.mark : (perp.mark ?? null);
  let nextPositions = patchDeskPositions(
    positions,
    update.a?.P,
    nextMark,
    perp.instrument,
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
  const next: DeskPerpState = { ...perp };
  let changed = false;
  if (update.acct) {
    next.account = update.acct;
    changed = true;
  }
  if (nextPositions !== null) {
    next.positions = nextPositions;
    changed = true;
  }
  if (update.mark !== undefined) {
    next.mark = update.mark;
    changed = true;
  }
  if (update.instrument_risk !== undefined) {
    next.risk = update.instrument_risk;
    changed = true;
  }
  if (update.account_risk !== undefined) {
    next.account_risk = update.account_risk;
    changed = true;
  }
  return { perp: changed ? next : perp, positions: nextPositions };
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
  if (!state.perp) return { state, positions };
  const patched = patchDeskPerpState(state.perp, positions, update, userId);
  return {
    state:
      patched.perp === state.perp ? state : { ...state, perp: patched.perp },
    positions: patched.positions,
  };
}
