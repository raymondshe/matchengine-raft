// State snapshot freshness and optimistic-order outcome helpers. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  amendStatusOutcome,
  cancelStatusOutcome,
  compareEventCursors,
  isConditionalTerminal,
  isStaleStateSnapshot,
  normalizeDecimal,
  reportEventCursor,
  sameDecimal,
  stateHasExpectedOrder,
  stateSnapshotCursor,
} from "../src/lib/stateFreshness";
import type { DeskOrderReport, DeskOrderStatus, DeskState } from "../src/lib/types";

function status(overrides: Partial<DeskOrderStatus> = {}): DeskOrderStatus {
  return {
    schema_version: 1,
    target: "gbpusd",
    intent_id: "1",
    state: "pending_submit",
    engine_sequence: null,
    cancel_pending: false,
    amend_pending: false,
    submit: "done",
    cancel: null,
    amend: null,
    ...overrides,
  };
}

function state(sequence: number, price = "100", volume = "1"): DeskState {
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
    orders: {
      items: [
        {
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
        },
      ],
      total: 1,
    },
    stops: { items: [] },
    freeze: null,
    stateVersion: { log_index: 5, ordinal: 0 },
    events: { last_event_id: { log_index: 5, ordinal: 0 } },
  };
}

test("event cursors compare by log index then ordinal", () => {
  assert.equal(compareEventCursors({ log_index: 5, ordinal: 1 }, { log_index: 5, ordinal: 0 }), 1);
  assert.equal(compareEventCursors({ log_index: 4, ordinal: 9 }, { log_index: 5, ordinal: 0 }), -1);

  const report = {
    i: 9,
    logIndex: 7,
    ordinal: 2,
  } as unknown as DeskOrderReport;
  assert.deepEqual(reportEventCursor(report), { log_index: 7, ordinal: 2 });
  const nested = { i: 9, eventId: "8:3" } as unknown as DeskOrderReport;
  assert.deepEqual(reportEventCursor(nested), { log_index: 8, ordinal: 3 });
  assert.equal(reportEventCursor({ i: 9 } as unknown as DeskOrderReport), null);

  const withLegacy = state(9);
  delete withLegacy.stateVersion;
  assert.deepEqual(stateSnapshotCursor(withLegacy), { log_index: 5, ordinal: 0 });
});

test("a cached state snapshot without a newer cursor cannot overwrite a private patch", () => {
  const report = { log_index: 8, ordinal: 0 };
  // Snapshot before the cancel event (log 5) must be ignored once log 8 applied.
  assert.equal(isStaleStateSnapshot({ log_index: 5, ordinal: 0 }, report, null), true);
  assert.equal(isStaleStateSnapshot({ log_index: 8, ordinal: 0 }, report, null), false);
  assert.equal(isStaleStateSnapshot({ log_index: 9, ordinal: 0 }, report, null), false);
  // Unversioned snapshots are the oldest cursor and cannot erase a patch.
  assert.equal(isStaleStateSnapshot(null, report, null), true);
  assert.equal(isStaleStateSnapshot(null, null, null), false);
  // A delayed older response cannot replace a newer snapshot either.
  assert.equal(
    isStaleStateSnapshot({ log_index: 6, ordinal: 0 }, null, { log_index: 7, ordinal: 0 }),
    true,
  );
});

test("expected resting orders match sequence and normalized decimal terms", () => {
  const current = state(138394, "1.10001", "0.01");
  assert.equal(stateHasExpectedOrder(current, { sequence: 138394, side: "Buy" }), true);
  assert.equal(
    stateHasExpectedOrder(current, { sequence: 138394, price: "1.100010", volume: "0.010" }),
    true,
  );
  assert.equal(stateHasExpectedOrder(current, { sequence: 138375 }), false);
  assert.equal(stateHasExpectedOrder(current, { sequence: 138394, price: "1.1" }), false);
  assert.equal(normalizeDecimal("01.2300"), "1.23");
  assert.equal(normalizeDecimal("0.000"), "0");
  assert.equal(sameDecimal("1.10000", "1.1"), true);
});

test("async cancel and amend intent outcomes resolve only on terminal or rejected states", () => {
  assert.equal(cancelStatusOutcome(status({ state: "open", cancel_pending: true, cancel: "pending" })), "pending");
  assert.equal(cancelStatusOutcome(status({ state: "open", cancel_pending: true, cancel: "done" })), "pending");
  assert.equal(cancelStatusOutcome(status({ state: "cancelled", cancel: "done" })), "resolved");
  assert.equal(cancelStatusOutcome(status({ state: "filled" })), "resolved");
  assert.equal(cancelStatusOutcome(status({ state: "open", cancel_pending: false, cancel: "dead" })), "rejected");

  assert.equal(amendStatusOutcome(status({ state: "open", amend_pending: true, amend: "done" })), "pending");
  assert.equal(amendStatusOutcome(status({ state: "open", amend_pending: false, amend: "done", engine_sequence: 11 })), "resolved");
  assert.equal(amendStatusOutcome(status({ state: "open", amend_pending: false, amend: "dead" })), "rejected");
  assert.equal(amendStatusOutcome(status({ state: "filled", amend_pending: false })), "resolved");

  assert.equal(isConditionalTerminal("cancelled"), true);
  assert.equal(isConditionalTerminal("cancel_pending"), false);
  assert.equal(isConditionalTerminal("pending"), false);
});
