// #64a order-state reconciliation regression tests. Run with `npm test`.
//
// These exercise the pure state transition helpers used by `useDesk`:
// delayed dispatcher binds, immediate stale-cache refills, spot/perp private
// reports, optimistic cancel/amend rows and OCO conditional cancels.

import assert from "node:assert/strict";
import { test } from "node:test";

import { estimateSpotFreeze } from "../src/lib/deskFreeze";
import { normalizeOrderReport } from "../src/lib/deskPatch";
import {
  applyStateSnapshot,
  ocoPairsToRemove,
  reduceOrderReport,
  retryFreshState,
  stateHasExpectedOrder,
  type EventCursor,
  type PendingAmendOverlay,
  type SnapshotApplyResult,
} from "../src/lib/stateFreshness";
import type {
  DeskConditionalOrder,
  DeskOrderEntry,
  DeskOrderReport,
  DeskState,
} from "../src/lib/types";

function orderEntry(sequence: number, price = "100", volume = "1"): DeskOrderEntry {
  return {
    order: {
      sequence,
      side: "Buy",
      price,
      volume,
      live: "Limit",
      tif: "GTC",
      post_only: false,
      display_volume: "0",
      hidden_volume: "0",
      stop_price: "0",
    },
    economics: null,
  };
}

function spotEconomics(amount: string, referencePrice: string): NonNullable<DeskOrderEntry["economics"]> {
  return {
    freeze: {
      amount,
      asset: "USDT",
      role: "maker",
      basis: "quote_notional",
      fee_rate: "0",
      reference_price: referencePrice,
    },
    maker: null,
    taker: null,
  };
}

function state(
  orders: DeskOrderEntry[],
  cursor: EventCursor | null = { log_index: 5, ordinal: 0 },
  ledgerSeq: number | null = null,
  conditionals?: DeskConditionalOrder[],
): DeskState {
  return {
    node: {
      id: 1,
      http_addr: "http://127.0.0.1:21001",
      healthy: true,
      ready: true,
      is_leader: true,
      leader_id: 1,
      leader_addr: null,
      term: 1,
      raft_state: "Leader",
    },
    symbol: {
      config: {
        symbol_id: 1,
        base_asset: { code: "BTC", class: "crypto", decimals: 8 },
        quote_asset: { code: "USDT", class: "stablecoin", decimals: 2 },
        price_decimals: 2,
        price_tick: "0.01",
        base_lot: "0.0001",
        fee_asset_policy: "received",
      },
      locked: true,
    },
    book: {
      sequence: 10,
      spread: null,
      last_trade_price: null,
      depth: { bids: [], asks: [] },
    },
    orders: { items: orders, total: orders.length },
    stops: { items: [] },
    freeze: null,
    stateVersion: cursor,
    events: { last_event_id: cursor },
    ledgerSeq,
    perp: conditionals
      ? {
          instrument: 1,
          account: { user: 7, asset: 0, available: "1000", held: "0" },
          positions: [],
          mark: null,
          risk: null,
          account_risk: null,
          conditionals,
          transfers: [],
          seq: ledgerSeq ?? 0,
        }
      : null,
  };
}

function report(overrides: Partial<DeskOrderReport> = {}): DeskOrderReport {
  return {
    e: "executionReport",
    E: 1,
    s: "BTCUSDT",
    c: "client-1",
    S: "BUY",
    o: "LIMIT",
    f: "GTC",
    q: "0.01",
    p: "1.1",
    x: "NEW",
    X: "NEW",
    i: 137074,
    l: "0",
    z: "0",
    L: "0",
    n: "0",
    N: "",
    t: 1,
    O: 1,
    Z: "0",
    Q: "0",
    m: false,
    R: false,
    prev: null,
    remaining: "0.01",
    eventId: "6:0",
    logIndex: 6,
    ordinal: 0,
    ...overrides,
  };
}

function conditional(id: string, stateValue: DeskConditionalOrder["state"]): DeskConditionalOrder {
  return {
    id,
    client_key: `key-${id}`,
    user: 7,
    instrument: 1,
    side: "sell",
    price: "100",
    volume: "1",
    leverage: 10,
    reduce_only: true,
    trigger_kind: id === "a" ? "take_profit" : "stop_loss",
    trigger_price: id === "a" ? "105" : "95",
    trigger_source: "mark",
    order_type: "limit",
    state: stateValue,
    decision_id: null,
    created_seq: 10,
    updated_seq: 10,
  };
}

function applied(result: SnapshotApplyResult) {
  assert.equal(result.applied, true);
  if (!result.applied) throw new Error("snapshot was rejected");
  return result;
}

test("spot place/cancel/amend ignore delayed cached snapshots and reconcile fresh ones", () => {
  const key = "gbpusd:4";
  const initial = applied(
    applyStateSnapshot({
      key,
      next: state([]),
      lastReportCursor: null,
      lastStateCursor: null,
      lastLedgerSeq: null,
      pendingCancels: {},
      pendingAmends: {},
      optimisticConditionalKeys: new Set(),
    }),
  );
  assert.equal(initial.state.orders.items.length, 0);
  assert.deepEqual(initial.stateCursor, { log_index: 5, ordinal: 0 });

  // Delayed dispatcher bind: the private NEW report arrives, then an eager
  // cached /state snapshot from before the bind must be rejected.
  const rested = report();
  const placed = reduceOrderReport(
    { state: initial.state, conditionals: [] },
    rested,
    null,
    initial.stateCursor,
  );
  assert.equal(placed.applied, true);
  assert.equal(placed.state.orders.items.length, 1);
  assert.equal(placed.state.orders.items[0].order.sequence, 137074);
  assert.deepEqual(placed.nextReportCursor, { log_index: 6, ordinal: 0 });
  const staleBind = applyStateSnapshot({
    key,
    next: state([]),
    lastReportCursor: placed.nextReportCursor,
    lastStateCursor: initial.stateCursor,
    lastLedgerSeq: null,
    pendingCancels: {},
    pendingAmends: {},
    optimisticConditionalKeys: new Set(),
  });
  assert.equal(staleBind.applied, false, "pre-bind cached snapshot must not erase the order");
  const freshBind = applied(
    applyStateSnapshot({
      key,
      next: state([orderEntry(137074, "1.1", "0.01")], { log_index: 6, ordinal: 0 }),
      lastReportCursor: placed.nextReportCursor,
      lastStateCursor: initial.stateCursor,
      lastLedgerSeq: null,
      pendingCancels: {},
      pendingAmends: {},
      optimisticConditionalKeys: new Set(),
    }),
  );
  assert.equal(freshBind.state.orders.items.length, 1);

  // Cancel: the private CANCELED report removes the row; a cached pre-cancel
  // snapshot containing it must be rejected.
  const cancelled = reduceOrderReport(
    { state: placed.state, conditionals: [] },
    report({ x: "CANCELED", X: "CANCELED", eventId: "7:0", logIndex: 7, ordinal: 0 }),
    placed.nextReportCursor,
    freshBind.stateCursor,
  );
  assert.equal(cancelled.applied, true);
  assert.equal(cancelled.state.orders.items.length, 0);
  assert.deepEqual(cancelled.clearedCancels, [137074]);
  const staleCancel = applyStateSnapshot({
    key,
    next: state([orderEntry(137074, "1.1", "0.01")], { log_index: 6, ordinal: 0 }),
    lastReportCursor: cancelled.nextReportCursor,
    lastStateCursor: freshBind.stateCursor,
    lastLedgerSeq: null,
    pendingCancels: { [`${key}:137074`]: true },
    pendingAmends: {},
    optimisticConditionalKeys: new Set(),
  });
  assert.equal(staleCancel.applied, false, "pre-cancel cached snapshot must not resurrect the row");
  const freshCancel = applied(
    applyStateSnapshot({
      key,
      next: state([], { log_index: 7, ordinal: 0 }),
      lastReportCursor: cancelled.nextReportCursor,
      lastStateCursor: freshBind.stateCursor,
      lastLedgerSeq: null,
      pendingCancels: { [`${key}:137074`]: true },
      pendingAmends: {},
      optimisticConditionalKeys: new Set(),
    }),
  );
  assert.deepEqual(freshCancel.pendingCancels, {});

  // Amend: a reprice replaces the old sequence; the pre-amend cached snapshot
  // must be rejected, and the new sequence/price reconciled.
  const oldOrder = state([orderEntry(138375, "1.1", "0.01")], { log_index: 8, ordinal: 0 });
  const amended = reduceOrderReport(
    { state: oldOrder, conditionals: [] },
    report({
      i: 138394,
      prev: 138375,
      p: "1.10001",
      x: "AMENDMENT",
      X: "NEW",
      eventId: "9:0",
      logIndex: 9,
      ordinal: 0,
    }),
    { log_index: 8, ordinal: 0 },
    { log_index: 8, ordinal: 0 },
  );
  assert.equal(amended.applied, true);
  assert.equal(amended.state.orders.items[0].order.sequence, 138394);
  assert.equal(amended.state.orders.items[0].order.price, "1.10001");
  assert.deepEqual(amended.clearedAmends, [138394, 138375]);
  const staleAmend = applyStateSnapshot({
    key,
    next: oldOrder,
    lastReportCursor: amended.nextReportCursor,
    lastStateCursor: { log_index: 8, ordinal: 0 },
    lastLedgerSeq: null,
    pendingCancels: {},
    pendingAmends: { [`${key}:138375`]: { price: "1.10001" } },
    optimisticConditionalKeys: new Set(),
  });
  assert.equal(staleAmend.applied, false, "pre-amend cached snapshot must not keep the old sequence");
  const freshAmend = applied(
    applyStateSnapshot({
      key,
      next: state([orderEntry(138394, "1.10001", "0.01")], { log_index: 9, ordinal: 0 }),
      lastReportCursor: amended.nextReportCursor,
      lastStateCursor: { log_index: 8, ordinal: 0 },
      lastLedgerSeq: null,
      pendingCancels: {},
      pendingAmends: { [`${key}:138375`]: { price: "1.10001" } },
      optimisticConditionalKeys: new Set(),
    }),
  );
  assert.equal(freshAmend.state.orders.items[0].order.sequence, 138394);
  assert.deepEqual(freshAmend.pendingAmends, {});
});

test("perp nested execution reports use the same cursor guard and optimistic overlays", () => {
  const key = "btcusdt:4";
  const initial = applied(
    applyStateSnapshot({
      key,
      next: state([orderEntry(174221, "43285.94", "0.001")], { log_index: 10, ordinal: 0 }),
      lastReportCursor: null,
      lastStateCursor: null,
      lastLedgerSeq: null,
      pendingCancels: {},
      pendingAmends: {},
      optimisticConditionalKeys: new Set(),
    }),
  );
  const nested = normalizeOrderReport({
    e: "ORDER_TRADE_UPDATE",
    E: 99,
    eventId: "11:0",
    logIndex: 11,
    ordinal: 0,
    o: {
      s: "BTCUSDT",
      c: "perp-1",
      S: "BUY",
      o: "LIMIT",
      f: "GTC",
      q: "0.001",
      p: "43285.94",
      x: "CANCELED",
      X: "CANCELED",
      i: 174221,
      l: "0",
      z: "0",
      L: "0",
      n: "0",
      N: "USDT",
      t: 1,
      O: 90,
      Z: "0",
      Q: "0",
      m: false,
      R: false,
      remaining: "0.001",
    },
  });
  const cancelled = reduceOrderReport(
    { state: initial.state, conditionals: [] },
    nested,
    null,
    initial.stateCursor,
  );
  assert.equal(cancelled.applied, true);
  assert.equal(cancelled.state.orders.items.length, 0);
  const stale = applyStateSnapshot({
    key,
    next: initial.state,
    lastReportCursor: cancelled.nextReportCursor,
    lastStateCursor: initial.stateCursor,
    lastLedgerSeq: null,
    pendingCancels: {},
    pendingAmends: {},
    optimisticConditionalKeys: new Set(),
  });
  assert.equal(stale.applied, false);

  // A same-price volume amend keeps the sequence and clears once the new
  // volume is present; the overlay stays until then.
  const resting = state([orderEntry(20, "100", "2")], { log_index: 12, ordinal: 0 });
  const pending = { [`${key}:20`]: { volume: "3" } };
  const stillOld = applied(
    applyStateSnapshot({
      key,
      next: state([orderEntry(20, "100", "2")], { log_index: 12, ordinal: 0 }),
      lastReportCursor: null,
      lastStateCursor: { log_index: 12, ordinal: 0 },
      lastLedgerSeq: null,
      pendingCancels: {},
      pendingAmends: pending,
      optimisticConditionalKeys: new Set(),
    }),
  );
  assert.deepEqual(stillOld.pendingAmends, pending);
  const matched = applied(
    applyStateSnapshot({
      key,
      next: state([orderEntry(20, "100", "3")], { log_index: 13, ordinal: 0 }),
      lastReportCursor: null,
      lastStateCursor: { log_index: 12, ordinal: 0 },
      lastLedgerSeq: null,
      pendingCancels: {},
      pendingAmends: pending,
      optimisticConditionalKeys: new Set(),
    }),
  );
  assert.deepEqual(matched.pendingAmends, {});
  assert.equal(resting.orders.items.length, 1);
});

test("private NEW and AMENDMENT reports clear stale freeze economics until fresh state", () => {
  const key = "gbpusd:1";
  const initial = applied(
    applyStateSnapshot({
      key,
      next: state(
        [{ ...orderEntry(10, "100", "2"), economics: spotEconomics("200", "100") }],
        { log_index: 5, ordinal: 0 },
      ),
      lastReportCursor: null,
      lastStateCursor: null,
      lastLedgerSeq: null,
      pendingCancels: {},
      pendingAmends: {},
      optimisticConditionalKeys: new Set(),
    }),
  );

  // An amend that replaces sequence 10 with sequence 11 at new terms must not
  // carry the pre-amend freeze estimate onto the new row.
  const amended = reduceOrderReport(
    { state: initial.state, conditionals: [] },
    report({
      i: 11,
      prev: 10,
      p: "101",
      q: "2.5",
      remaining: "2.5",
      x: "AMENDMENT",
      X: "NEW",
      eventId: "6:0",
      logIndex: 6,
    }),
    null,
    initial.stateCursor,
  );
  assert.equal(amended.applied, true);
  assert.equal(amended.state.orders.items.length, 1);
  assert.equal(amended.state.orders.items[0].order.sequence, 11);
  assert.equal(amended.state.orders.items[0].order.price, "101");
  assert.equal(amended.state.orders.items[0].order.volume, "2.5");
  assert.equal(
    amended.state.orders.items[0].economics,
    null,
    "amended order must clear its stale freeze estimate before the state reconcile",
  );
  const estimatedAmend = estimateSpotFreeze(
    amended.state.orders.items[0].order,
    initial.state.symbol.config,
    amended.state.book.last_trade_price,
  );
  assert.equal(estimatedAmend?.amount, "252.5");
  assert.equal(estimatedAmend?.asset, "USDT");
  assert.equal(estimatedAmend?.reference_price, "101");

  const freshAmend = applied(
    applyStateSnapshot({
      key,
      next: state(
        [{ ...orderEntry(11, "101", "2.5"), economics: spotEconomics("252.5", "101") }],
        { log_index: 6, ordinal: 0 },
      ),
      lastReportCursor: amended.nextReportCursor,
      lastStateCursor: initial.stateCursor,
      lastLedgerSeq: null,
      pendingCancels: {},
      pendingAmends: {},
      optimisticConditionalKeys: new Set(),
    }),
  );
  assert.equal(freshAmend.state.orders.items[0].economics?.freeze.amount, "252.5");
  assert.equal(freshAmend.state.orders.items[0].economics?.freeze.reference_price, "101");

  // A NEW report inserts a row with no estimate; the fresh snapshot fills it.
  const rested = reduceOrderReport(
    { state: initial.state, conditionals: [] },
    report({
      i: 12,
      p: "99",
      q: "3",
      remaining: "3",
      x: "NEW",
      X: "NEW",
      eventId: "7:0",
      logIndex: 7,
    }),
    null,
    initial.stateCursor,
  );
  assert.equal(rested.applied, true);
  const inserted = rested.state.orders.items.find((entry) => entry.order.sequence === 12);
  assert.ok(inserted);
  assert.equal(inserted.economics, null);
  assert.equal(
    estimateSpotFreeze(inserted.order, initial.state.symbol.config)?.amount,
    "297",
  );

  const freshNew = applied(
    applyStateSnapshot({
      key,
      next: state(
        [
          { ...orderEntry(12, "99", "3"), economics: spotEconomics("297", "99") },
          { ...orderEntry(10, "100", "2"), economics: spotEconomics("200", "100") },
        ],
        { log_index: 7, ordinal: 0 },
      ),
      lastReportCursor: rested.nextReportCursor,
      lastStateCursor: initial.stateCursor,
      lastLedgerSeq: null,
      pendingCancels: {},
      pendingAmends: {},
      optimisticConditionalKeys: new Set(),
    }),
  );
  const reconciled = freshNew.state.orders.items.find((entry) => entry.order.sequence === 12);
  assert.ok(reconciled);
  assert.equal(reconciled.economics?.freeze.amount, "297");
});

test("OCO cancel keeps both legs pending-cancel and drops the pair only when both are terminal", () => {
  const key = "btcusdt:4";
  const prefix = `${key}:`;
  const pendingPair = [conditional("a", "pending"), conditional("b", "pending")];
  const initial = applied(
    applyStateSnapshot({
      key,
      next: state([], { log_index: 5, ordinal: 0 }, 10, pendingPair),
      lastReportCursor: null,
      lastStateCursor: null,
      lastLedgerSeq: null,
      pendingCancels: {},
      pendingAmends: {},
      optimisticConditionalKeys: new Set(),
    }),
  );
  assert.equal(initial.conditionals.length, 2);

  // Both legs are optimistically cancel_pending immediately after the click,
  // while the ledger is still at seq 10.
  const optimistic = new Set([`${prefix}a`, `${prefix}b`]);
  const beforeCancel = applied(
    applyStateSnapshot({
      key,
      next: state([], { log_index: 5, ordinal: 0 }, 10, pendingPair),
      lastReportCursor: null,
      lastStateCursor: { log_index: 5, ordinal: 0 },
      lastLedgerSeq: 10,
      pendingCancels: {},
      pendingAmends: {},
      optimisticConditionalKeys: new Set(optimistic),
    }),
  );
  assert.deepEqual(
    beforeCancel.conditionals.map((entry) => entry.state),
    ["cancel_pending", "cancel_pending"],
  );
  assert.equal(beforeCancel.optimisticConditionalKeys.size, 2);

  const pairs = { [`${prefix}a`]: "b", [`${prefix}b`]: "a" };
  assert.deepEqual(ocoPairsToRemove(beforeCancel.conditionals, pairs, prefix), []);

  // The cancel response carries updated_seq = 10, so the post-cancel ledger
  // sequence is 11. An in-flight snapshot still at seq 10 is stale.
  const staleAfterClick = applyStateSnapshot({
    key,
    next: state([], { log_index: 5, ordinal: 0 }, 10, pendingPair),
    lastReportCursor: null,
    lastStateCursor: { log_index: 5, ordinal: 0 },
    lastLedgerSeq: 11,
    pendingCancels: {},
    pendingAmends: {},
    optimisticConditionalKeys: beforeCancel.optimisticConditionalKeys,
  });
  assert.equal(staleAfterClick.applied, false);

  const oneTerminal = applied(
    applyStateSnapshot({
      key,
      next: state(
        [],
        { log_index: 5, ordinal: 0 },
        11,
        [conditional("a", "cancelled"), conditional("b", "pending")],
      ),
      lastReportCursor: null,
      lastStateCursor: { log_index: 5, ordinal: 0 },
      lastLedgerSeq: 11,
      pendingCancels: {},
      pendingAmends: {},
      optimisticConditionalKeys: beforeCancel.optimisticConditionalKeys,
    }),
  );
  assert.deepEqual(
    oneTerminal.conditionals.map((entry) => entry.state),
    ["cancelled", "cancel_pending"],
  );
  assert.deepEqual(ocoPairsToRemove(oneTerminal.conditionals, pairs, prefix), []);

  const bothTerminal = applied(
    applyStateSnapshot({
      key,
      next: state(
        [],
        { log_index: 5, ordinal: 0 },
        13,
        [conditional("a", "cancelled"), conditional("b", "cancelled")],
      ),
      lastReportCursor: null,
      lastStateCursor: { log_index: 5, ordinal: 0 },
      lastLedgerSeq: 12,
      pendingCancels: {},
      pendingAmends: {},
      optimisticConditionalKeys: oneTerminal.optimisticConditionalKeys,
    }),
  );
  assert.equal(bothTerminal.optimisticConditionalKeys.size, 0);
  assert.deepEqual(
    ocoPairsToRemove(bothTerminal.conditionals, pairs, prefix).sort(),
    [`${prefix}a`, `${prefix}b`],
  );

  // A snapshot with the pre-cancel ledgerSeq is rejected once the cancel
  // response advanced the known ledger sequence to updated_seq + 1.
  const stale = applyStateSnapshot({
    key,
    next: state([], { log_index: 5, ordinal: 0 }, 11, pendingPair),
    lastReportCursor: null,
    lastStateCursor: { log_index: 5, ordinal: 0 },
    lastLedgerSeq: 12,
    pendingCancels: {},
    pendingAmends: {},
    optimisticConditionalKeys: new Set(optimistic),
  });
  assert.equal(stale.applied, false, "older perp ledgerSeq snapshot must not restore pending legs");
});

test("fresh state reconciliation retries past an immediate stale cache refill", async () => {
  const key = "gbpusd:4";
  const staleCached = state([]);
  const fresh = state([orderEntry(137074, "1.1", "0.01")], { log_index: 6, ordinal: 0 });
  const queue = [staleCached, staleCached, fresh];
  let current: { key: string; state: DeskState } = { key, state: state([]) };
  let lastReport: EventCursor | null = null;
  let lastState: EventCursor | null = { log_index: 5, ordinal: 0 };
  let pendingCancels: Record<string, true> = {};
  let pendingAmends: Record<string, PendingAmendOverlay> = {};
  let optimistic = new Set<string>();
  let calls = 0;
  const refresh = async () => {
    const next = queue.shift() ?? fresh;
    calls += 1;
    const reduction = applyStateSnapshot({
      key,
      next,
      lastReportCursor: lastReport,
      lastStateCursor: lastState,
      lastLedgerSeq: null,
      pendingCancels,
      pendingAmends,
      optimisticConditionalKeys: optimistic,
    });
    if (reduction.applied) {
      current = { key, state: reduction.state };
      lastState = reduction.stateCursor;
      lastReport = lastReport; // unchanged by a state snapshot
      pendingCancels = reduction.pendingCancels;
      pendingAmends = reduction.pendingAmends;
      optimistic = reduction.optimisticConditionalKeys;
    }
  };
  const ok = await retryFreshState(
    key,
    () => key,
    refresh,
    () => current,
    (candidate) =>
      stateHasExpectedOrder(candidate, { sequence: 137074, side: "Buy", price: "1.1" }),
    { attempts: 5, baseMs: 0, maxMs: 0, sleep: async () => undefined },
  );
  assert.equal(ok, true);
  assert.equal(calls, 3, "the stale cached snapshots are retried until the bound order appears");
  assert.equal(stateHasExpectedOrder(current.state, { sequence: 137074 }), true);

  // Switching user/target aborts reconciliation.
  const aborted = await retryFreshState(
    key,
    () => "gbpusd:5",
    async () => undefined,
    () => ({ key, state: fresh }),
    () => true,
    { attempts: 2, baseMs: 0, maxMs: 0, sleep: async () => undefined },
  );
  assert.equal(aborted, false);
});
