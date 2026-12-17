// Pending/202 intent visibility helper tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  intentStatusResolved,
  pendingOrderFromResponse,
  removePendingOrder,
} from "../src/lib/orderTracking";
import type { DeskOrderStatus } from "../src/lib/types";

const body = {
  side: "Buy" as const,
  type: "Limit" as const,
  tif: "GTC" as const,
  price: "45000",
  volume: "0.1",
  volume_unit: "base" as const,
};

test("a 202 response creates an optimistic pending row; a synced response does not", () => {
  const pending = pendingOrderFromResponse(
    body,
    { intent_id: "123", state: "pending_submit" },
    "btcusdt-perp",
    2,
    1000,
  );
  assert.ok(pending);
  assert.equal(pending?.intentId, "123");
  assert.equal(pending?.price, "45000");
  assert.equal(pending?.createdAt, 1000);

  assert.equal(
    pendingOrderFromResponse(
      body,
      { intent_id: "123", sequence: 9, state: "open" },
      "btcusdt-perp",
      2,
      1000,
    ),
    null,
  );
  assert.equal(
    pendingOrderFromResponse(body, { sequence: 9 }, "btcusdt-perp", 2, 1000),
    null,
  );
});

test("intent polling resolves on bind or terminal state, not while pending", () => {
  const base: DeskOrderStatus = {
    schema_version: 1,
    target: "btcusdt-perp",
    intent_id: "123",
    state: "pending_submit",
    engine_sequence: null,
    cancel_pending: false,
    amend_pending: false,
    submit: "pending",
    cancel: null,
    amend: null,
  };
  assert.equal(intentStatusResolved(base), false);
  assert.equal(intentStatusResolved({ ...base, state: "pending_cancel" }), false);
  assert.equal(intentStatusResolved({ ...base, engine_sequence: 42 }), true);
  assert.equal(intentStatusResolved({ ...base, state: "open", engine_sequence: 42 }), true);
  assert.equal(intentStatusResolved({ ...base, state: "filled" }), true);
  assert.equal(intentStatusResolved({ ...base, state: "rejected" }), true);
  assert.equal(intentStatusResolved({ ...base, cancel_pending: true }), true);
});

test("pending rows are scoped by target, user and intent id", () => {
  const a = pendingOrderFromResponse(body, { intent_id: "1", state: "pending_submit" }, "gbpusd", 1, 1)!;
  const b = pendingOrderFromResponse(body, { intent_id: "1", state: "pending_submit" }, "gbpusd", 2, 1)!;
  const rows = [a, b];
  assert.equal(removePendingOrder(rows, "gbpusd", 1, "1").length, 1);
  assert.equal(removePendingOrder(rows, "gbpusd", 1, "1")[0].userId, 2);
});
