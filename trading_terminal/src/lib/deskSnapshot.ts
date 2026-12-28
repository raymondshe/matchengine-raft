// Client-side desk snapshot composition from user-scoped order/account data.
//
// The terminal no longer reads the legacy combined `/api/v1/state` view. Its
// initial state arrives in the private-stream SNAPSHOT; writes and explicit
// reconciliations use the focused openOrders + perp-account endpoints.

import type {
  DeskConditionalOrder,
  DeskEventId,
  DeskOpenOrderRow,
  DeskOrderEntry,
  DeskOrderProjection,
  DeskPerpState,
  DeskState,
  DeskWalletTransfer,
  SymbolConfig,
} from "./types";

export interface DeskSnapshotParts {
  product?: string;
  config: SymbolConfig;
  lastTradePrice?: string | null;
  orders?: readonly DeskOrderProjection[] | null;
  perp?: DeskPerpState | null;
  stateVersion?: DeskEventId | null;
}

export interface BuiltDeskSnapshot {
  state: DeskState;
  conditionals: DeskConditionalOrder[];
  transfers: DeskWalletTransfer[];
}

export function orderEntryFromProjection(
  projection: DeskOrderProjection,
): DeskOrderEntry {
  return {
    order: projection.order,
    economics: projection.economics ?? null,
  };
}

export function projectionsFromOpenOrders(
  rows: readonly DeskOpenOrderRow[],
): DeskOrderProjection[] {
  const projections: DeskOrderProjection[] = [];
  for (const row of rows) {
    const desk = row?.desk;
    if (desk?.order) projections.push(desk);
  }
  return projections;
}

export function splitDeskOrderProjections(
  projections: readonly DeskOrderProjection[] | null | undefined,
): { orders: DeskOrderEntry[]; stops: DeskOrderEntry[] } {
  const orders: DeskOrderEntry[] = [];
  const stops: DeskOrderEntry[] = [];
  for (const projection of projections ?? []) {
    if (!projection?.order) continue;
    const entry = orderEntryFromProjection(projection);
    if (projection.parked) stops.push(entry);
    else orders.push(entry);
  }
  return { orders, stops };
}

export function stateFromProjections(input: DeskSnapshotParts): BuiltDeskSnapshot {
  const { orders, stops } = splitDeskOrderProjections(input.orders);
  const perp = input.perp ?? null;
  return {
    state: {
      product: input.product,
      symbol: { config: input.config, locked: true },
      book: { last_trade_price: input.lastTradePrice ?? null },
      orders: { items: orders, total: orders.length },
      stops: { items: stops },
      stateVersion: input.stateVersion ?? null,
      ledgerSeq: perp?.seq ?? null,
      perp,
    },
    conditionals: perp?.conditionals ?? [],
    transfers: perp?.transfers ?? [],
  };
}
