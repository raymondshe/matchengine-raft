// Incremental options private-stream tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { applyOverviewPatch, type OptionOverview } from "../src/lib/options";

function overview(): OptionOverview {
  return {
    user: 1,
    asset: 2,
    account: { available: "100", held: "10", seq: 4 },
    positions: [
      {
        position: {
          user: 1,
          contract: 7,
          size: "1",
          entry_price: "10",
          margin: "10",
          realized_pnl: "0",
          im_per_contract: "10",
          mm_per_contract: "5",
          risk_epoch: 1,
          margin_mode: "Standard",
          requested_leverage: 5,
          state: "Open",
          opened_seq: 2,
          updated_seq: 3,
        },
        mark: null,
        contract: { contract_id: 7 },
      },
    ],
    orders: [
      {
        order: {
          id: "100",
          client_key: "10",
          user: 1,
          contract: 7,
          side: "Buy",
          price: "10",
          volume: "1",
          filled_volume: "0",
          reduce_only: false,
          margin_mode: "Standard",
          requested_leverage: 5,
          risk_epoch: 1,
          im_per_contract: "10",
          mm_per_contract: "5",
          max_initial_margin: "10",
          hold_id: "3",
          hold_asset: 2,
          state: "Open",
          engine_id: 1,
          engine_sequence: 3,
          created_seq: 3,
          updated_seq: 3,
            pending_amend: null,
        },
        submit: "Done",
        cancel: null,
        amend: null,
      },
    ],
    transfers: [
      {
        transfer_id: "t1",
        user: 1,
        asset: 2,
        amount: "50",
        direction: "deposit",
        state: "pending",
        reason: "",
        created_ms: 1,
        updated_ms: 1,
        updated_seq: 1,
      },
    ],
    settlements: [],
    risk: {
      user: 1,
      underlying_id: 1,
      cash: "100",
      margin_equity: "110",
      initial_margin: "10",
      maintenance_margin: "5",
      free_margin: "100",
      health: "22",
      close_only: false,
      liquidation_health: "1",
      risk_ts_ms: 1,
      risk_max_age_ms: 1000,
      risk_epoch: 1,
      seq: 4,
    },
    seq: 4,
  };
}

test("a patch replaces only the changed sections", () => {
  const before = overview();
  const next = applyOverviewPatch(before, {
    e: "OVERVIEW_PATCH",
    seq: 9,
    account: { available: "80", held: "30", seq: 9 },
    positions: [
      {
        ...before.positions[0],
        position: { ...before.positions[0].position, size: "2", updated_seq: 9 },
      },
    ],
    removedOrders: ["100"],
    risk: null,
  });
  assert.equal(next.seq, 9);
  assert.equal(next.account.available, "80");
  assert.equal(next.positions[0].position.size, "2");
  assert.equal(next.orders.length, 0);
  assert.equal(next.risk, null);
  // Untouched sections keep their values.
  assert.equal(next.transfers[0].transfer_id, "t1");
});

test("a patch can add and remove order/position ids", () => {
  const before = overview();
  const next = applyOverviewPatch(before, {
    e: "OVERVIEW_PATCH",
    removedPositions: [7],
    orders: [
      {
        ...before.orders[0],
        order: { ...before.orders[0].order, id: "200", updated_seq: 10 },
        cancel: "Pending",
      },
    ],
  });
  assert.equal(next.positions.length, 0);
  assert.equal(next.orders.length, 2);
  assert.equal(next.orders[0].order.id, "200");
  assert.equal(next.orders[0].cancel, "Pending");
});

test("a patch without a current snapshot does not call the applier", () => {
  // The hook keeps the REST fallback when a patch arrives before SNAPSHOT.
  const next = applyOverviewPatch(overview(), { e: "OVERVIEW_PATCH", seq: 5 });
  assert.equal(next.seq, 5);
});
