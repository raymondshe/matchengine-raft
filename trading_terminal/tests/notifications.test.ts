// Notification formatting tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  appendNotification,
  cancelReasonText,
  notificationFromOrderReport,
  notificationFromTransfer,
  notificationFromTransferResult,
  unreadCount,
} from "../src/lib/notifications";
import type { DeskOrderReport } from "../src/lib/types";

function report(overrides: Partial<DeskOrderReport> = {}): DeskOrderReport {
  return {
    e: "ORDER_TRADE_UPDATE",
    E: 1,
    T: 1,
    s: "BTCUSDT",
    c: "client-1",
    S: "BUY",
    o: "LIMIT",
    f: "GTC",
    q: "1",
    p: "45000",
    x: "TRADE",
    X: "FILLED",
    i: 12,
    l: "1",
    z: "1",
    L: "45000",
    n: "0",
    N: "",
    t: 1,
    O: 1,
    Z: "45000",
    Q: "45000",
    m: false,
    R: false,
    ...overrides,
  };
}

test("filled, partial, cancelled, rejected and expired reports become notifications", () => {
  const filled = notificationFromOrderReport(report(), "BTC/USDT");
  assert.equal(filled?.kind, "fill");
  assert.match(filled?.message ?? "", /Buy 1 BTC\/USDT at 45000/);
  const partial = notificationFromOrderReport(report({ X: "PARTIALLY_FILLED", l: "0.4" }));
  assert.equal(partial?.kind, "partial_fill");
  const canceled = notificationFromOrderReport(
    report({ x: "CANCELED", X: "CANCELED", r: "self_trade_prevented", l: "0" }),
  );
  assert.equal(canceled?.kind, "canceled");
  assert.match(canceled?.message ?? "", /Self-trade prevention/);
  const rejected = notificationFromOrderReport(report({ x: "REJECTED", X: "REJECTED" }));
  assert.equal(rejected?.kind, "rejected");
  assert.match(rejected?.message ?? "", /rejected/);
  const expired = notificationFromOrderReport(report({ x: "EXPIRED", X: "EXPIRED" }));
  assert.equal(expired?.kind, "expired");
});

test("resting new reports do not create noisy notifications", () => {
  assert.equal(
    notificationFromOrderReport(report({ x: "NEW", X: "NEW", l: "0", z: "0" })),
    null,
  );
  const triggered = notificationFromOrderReport(
    report({ x: "NEW", X: "NEW", k: "triggered", l: "0", z: "0" }),
  );
  assert.equal(triggered?.kind, "triggered");
  assert.match(triggered?.title ?? "", /triggered/i);
  const silentCancel = notificationFromOrderReport(
    report({ x: "CANCELED", X: "CANCELED", r: "", l: "0" }),
  );
  assert.match(silentCancel?.message ?? "", /band sweep/);
});

test("cancel reasons are humanized and unknown technical values remain readable", () => {
  assert.equal(cancelReasonText("self_trade_prevented"), "Self-trade prevention cancelled the order.");
  assert.equal(cancelReasonText("target_closed"), "The market is closed for new orders.");
  assert.equal(cancelReasonText("some_backend_reason"), "some backend reason.");
  assert.match(cancelReasonText(""), /Cancelled by the backend.*band sweep/);
});

test("transfer states produce completion/failure notifications and unread counts", () => {
  const pending = notificationFromTransfer({
    transfer_id: "tr-1",
    direction: "deposit",
    state: "pending",
    amount: "10",
    reason: "",
    account: "perp",
  }, "USDT");
  assert.equal(pending.tone, "warn");
  assert.match(pending.message, /10 USDT spot → perp/);
  const failed = notificationFromTransferResult({
    transfer_id: "tr-2",
    state: "failed",
    amount: "99",
    message: "insufficient_collateral",
    route: ["perp", "options"],
  }, "USDT");
  assert.equal(failed.tone, "bad");
  assert.equal(failed.title, "Transfer failed");

  let items = appendNotification([], pending, "n1", 100);
  items = appendNotification(items, failed, "n2", 101);
  assert.equal(items.length, 2);
  assert.equal(unreadCount(items), 2);
  items = items.map((item) => ({ ...item, read: true }));
  assert.equal(unreadCount(items), 0);
});
