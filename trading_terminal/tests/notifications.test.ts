// Notification formatting, scoping and coalescing tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  appendNotification,
  cancelReasonText,
  clearScope,
  markScopeRead,
  mergeNotification,
  notificationAccountForView,
  notificationAccountLabel,
  notificationFromOrderReport,
  notificationFromTransfer,
  notificationFromTransferResult,
  notificationRouteLabel,
  notificationScopeKey,
  notificationSymbolForTarget,
  normalizeNotificationSymbol,
  notificationsForScope,
  pushNotificationToStore,
  shouldBeepNotification,
  unreadCount,
  unreadForScope,
  type NotificationScope,
  type NotificationStore,
} from "../src/lib/notifications";
import {
  PENDING_REJECTED_COPY,
  orderReasonText,
  rejectedOrderCopy,
} from "../src/lib/orderReasons";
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

const spotOne: NotificationScope = { userId: 1, account: "spot" };
const perpOne: NotificationScope = { userId: 1, account: "perp" };
const spotTwo: NotificationScope = { userId: 2, account: "spot" };

test("filled, partial, cancelled, rejected and expired reports become notifications", () => {
  const filled = notificationFromOrderReport(report(), "BTC/USDT");
  assert.equal(filled?.kind, "fill");
  assert.match(filled?.message ?? "", /Buy 1 BTC\/USDT at 45000/);
  assert.equal(filled?.clientOrderId, "client-1");
  const partial = notificationFromOrderReport(report({ X: "PARTIALLY_FILLED", l: "0.4" }));
  assert.equal(partial?.kind, "partial_fill");
  const canceled = notificationFromOrderReport(
    report({ x: "CANCELED", X: "CANCELED", r: "self_trade_prevented", l: "0" }),
  );
  assert.equal(canceled?.kind, "canceled");
  assert.match(canceled?.message ?? "", /Self-trade prevention/);
  const rejected = notificationFromOrderReport(
    report({ x: "REJECTED", X: "REJECTED", r: "fok_unfillable" }),
  );
  assert.equal(rejected?.kind, "rejected");
  assert.match(rejected?.message ?? "", /FOK order could not be filled completely/);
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
  assert.match(silentCancel?.message ?? "", /Order cancelled/);
  assert.doesNotMatch(silentCancel?.message ?? "", /band sweep|mark-band/i);
});

test("cancel and rejected reasons are humanized with typed copy", () => {
  assert.equal(cancelReasonText("self_trade_prevented"), "Self-trade prevention cancelled the order.");
  assert.equal(cancelReasonText("target_closed"), "The market is closed for new orders.");
  assert.equal(cancelReasonText("some_backend_reason"), "some backend reason.");
  assert.equal(cancelReasonText(""), "Order cancelled.");
  assert.match(cancelReasonText("post_only_would_cross"), /post-only order would have crossed/i);
  assert.match(cancelReasonText("fok_unfillable"), /FOK order could not be filled completely/i);
  assert.match(rejectedOrderCopy("FokUnfillable"), /FOK order could not be filled completely/i);
  assert.match(rejectedOrderCopy("post_only_would_cross"), /post-only/i);
  assert.match(orderReasonText("amend_would_cross"), /amended price would cross/i);
  assert.match(orderReasonText("insufficient_collateral"), /not enough collateral/i);
  assert.match(PENDING_REJECTED_COPY, /FOK liquidity or post-only crossing/i);
  assert.doesNotMatch(cancelReasonText(""), /band sweep/i);
});

test("display symbols and account labels normalize internal ids", () => {
  assert.equal(notificationSymbolForTarget({ id: "gbpusd", label: "GBP/USD" }, "gbpusd"), "GBP/USD");
  assert.equal(
    notificationSymbolForTarget({ id: "btcusdt-perp", label: "BTC/USDT Perp" }, "btcusdt-perp"),
    "BTC/USDT Perp",
  );
  assert.equal(
    notificationSymbolForTarget({ id: "qqq-1", options_symbol: "QQQ-261225-690-C" }, "qqq-1"),
    "QQQ-261225-690-C",
  );
  assert.equal(normalizeNotificationSymbol("gbpusd"), "GBPUSD");
  assert.equal(normalizeNotificationSymbol("btcusdt-perp"), "BTCUSDT PERP");
  assert.equal(notificationAccountForView("spot"), "spot");
  assert.equal(notificationAccountForView("perp"), "perp");
  assert.equal(notificationAccountForView("perpetuals"), "perp");
  assert.equal(notificationAccountForView("delivery"), "delivery");
  assert.equal(notificationAccountForView("options"), "options");
  assert.equal(notificationAccountForView("wallet"), "wallet");
  assert.equal(notificationAccountForView("unknown"), "spot");
  assert.equal(notificationAccountLabel("spot"), "Spot");
  assert.equal(notificationAccountLabel("perp"), "Perp");
  assert.equal(notificationAccountLabel("delivery"), "Delivery");
  assert.equal(notificationAccountLabel("options"), "Options");
  assert.equal(notificationAccountLabel("wallet"), "Wallet");
  assert.equal(notificationScopeKey(spotOne), "1:spot");
});

test("partial fills coalesce and upgrade into one fill notification per order", () => {
  let store: NotificationStore = {};
  const first = notificationFromOrderReport(
    report({ X: "PARTIALLY_FILLED", l: "0.4", z: "0.4" }),
    "BTC/USDT",
  );
  assert.ok(first);
  let result = pushNotificationToStore(store, first!, "n1", 100, 100, spotOne);
  assert.equal(result.effect, "added");
  store = result.store;
  assert.equal(unreadForScope(store, spotOne), 1);

  const second = notificationFromOrderReport(
    report({ X: "PARTIALLY_FILLED", l: "0.3", z: "0.7" }),
    "BTC/USDT",
  );
  result = pushNotificationToStore(store, second!, "n2", 101, 100, spotOne);
  assert.equal(result.effect, "updated");
  store = result.store;
  let rows = notificationsForScope(store, spotOne);
  assert.equal(rows.length, 1);
  assert.equal(rows[0].id, "n1");
  assert.match(rows[0].message, /0\.7/);
  assert.equal(unreadForScope(store, spotOne), 1);

  const filled = notificationFromOrderReport(
    report({ X: "FILLED", l: "0.3", z: "1" }),
    "BTC/USDT",
  );
  result = pushNotificationToStore(store, filled!, "n3", 102, 100, spotOne);
  assert.equal(result.effect, "updated");
  store = result.store;
  rows = notificationsForScope(store, spotOne);
  assert.equal(rows.length, 1);
  assert.equal(rows[0].id, "n1");
  assert.equal(rows[0].kind, "fill");
  assert.equal(rows[0].title, "Order filled");

  const duplicateFill = notificationFromOrderReport(
    report({ X: "FILLED", l: "0.3", z: "1" }),
    "BTC/USDT",
  );
  const previousStore = store;
  result = pushNotificationToStore(store, duplicateFill!, "n4", 103, 100, spotOne);
  assert.equal(result.effect, "duplicate");
  assert.equal(result.store, previousStore);
  assert.equal(notificationsForScope(result.store, spotOne).length, 1);
  assert.equal(unreadForScope(result.store, spotOne), 1);
});

test("amend bursts coalesce per client order id across sequence changes", () => {
  let store: NotificationStore = {};
  const first = notificationFromOrderReport(
    report({ x: "REPLACED", X: "NEW", i: 12, p: "45001", L: "0", c: "cid-1" }),
    "BTC/USDT",
  );
  assert.ok(first);
  let result = pushNotificationToStore(store, first!, "n1", 100, 100, perpOne);
  store = result.store;
  const second = notificationFromOrderReport(
    report({ x: "REPLACED", X: "NEW", i: 13, p: "45002", L: "0", c: "cid-1" }),
    "BTC/USDT",
  );
  result = pushNotificationToStore(store, second!, "n2", 101, 100, perpOne);
  assert.equal(result.effect, "updated");
  store = result.store;
  const rows = notificationsForScope(store, perpOne);
  assert.equal(rows.length, 1);
  assert.equal(rows[0].kind, "amended");
  assert.match(rows[0].message, /45002/);
  assert.equal(rows[0].account, "perp");
  assert.equal(rows[0].userId, 1);
});

test("transfer state changes update one row per transfer id", () => {
  let store: NotificationStore = {};
  const pending = notificationFromTransfer(
    {
      transfer_id: "tr-1",
      direction: "deposit",
      state: "pending",
      amount: "10",
      reason: "",
      account: "perp",
    },
    "USDT",
  );
  let result = pushNotificationToStore(store, pending, "n1", 100, 100, perpOne);
  store = result.store;
  const complete = notificationFromTransferResult(
    { transfer_id: "tr-1", state: "complete", amount: "10" },
    "USDT",
  );
  result = pushNotificationToStore(store, complete, "n2", 101, 100, perpOne);
  assert.equal(result.effect, "updated");
  store = result.store;
  const rows = notificationsForScope(store, perpOne);
  assert.equal(rows.length, 1);
  assert.equal(rows[0].title, "Transfer completed");
  assert.equal(rows[0].id, "n1");
  const failed = notificationFromTransferResult(
    { transfer_id: "tr-2", state: "failed", amount: "99", message: "insufficient_collateral" },
    "USDT",
  );
  result = pushNotificationToStore(store, failed, "n3", 102, 100, perpOne);
  assert.equal(result.effect, "added");
  assert.equal(notificationsForScope(result.store, perpOne).length, 2);
  assert.equal(unreadForScope(result.store, perpOne), 2);
});

test("transfer notifications label internal lowercase route legs", () => {
  const deposit = notificationFromTransfer(
    {
      transfer_id: "tr-route-1",
      direction: "deposit",
      state: "pending",
      amount: "1000",
      reason: "",
      account: "options",
    },
    "USD",
  );
  assert.equal(deposit.message, "1000 USD Spot → Options");
  const withdraw = notificationFromTransfer(
    {
      transfer_id: "tr-route-2",
      direction: "withdraw",
      state: "pending",
      amount: "25",
      reason: "",
      account: "options",
    },
    "USD",
  );
  assert.equal(withdraw.message, "25 USD Options → Spot");
  const complete = notificationFromTransferResult(
    {
      transfer_id: "tr-route-3",
      state: "complete",
      amount: "10",
      route: ["spot", "options"],
    },
    "USD",
  );
  assert.equal(complete.message, "10 USD Spot → Options");
  assert.equal(notificationRouteLabel("perp"), "Perp");
});

test("notification buckets are scoped by user and account and clear/retain independently", () => {
  let store: NotificationStore = {};
  const spotDraft = notificationFromOrderReport(report(), "GBP/USD");
  assert.ok(spotDraft);
  store = pushNotificationToStore(store, spotDraft!, "n1", 100, 100, spotOne).store;
  store = pushNotificationToStore(store, perpDraft(), "n2", 101, 100, perpOne).store;
  store = pushNotificationToStore(store, spotDraft!, "n3", 102, 100, spotTwo).store;

  assert.equal(notificationsForScope(store, spotOne).length, 1);
  assert.equal(notificationsForScope(store, perpOne).length, 1);
  assert.equal(notificationsForScope(store, spotTwo).length, 1);
  assert.equal(
    notificationsForScope(store, { userId: 3, account: "spot" }).length,
    0,
  );
  assert.equal(
    notificationsForScope(store, { userId: 1, account: "options" }).length,
    0,
  );

  store = markScopeRead(store, spotOne);
  assert.equal(unreadForScope(store, spotOne), 0);
  assert.equal(unreadForScope(store, perpOne), 1);
  assert.equal(unreadForScope(store, spotTwo), 1);

  store = clearScope(store, spotOne);
  assert.equal(notificationsForScope(store, spotOne).length, 0);
  assert.equal(notificationsForScope(store, perpOne).length, 1);
  assert.equal(notificationsForScope(store, spotTwo).length, 1);
  // Switching back to user 1's spot account stays empty after its clear.
  assert.equal(notificationsForScope(store, spotOne).length, 0);
});

function perpDraft() {
  const draft = notificationFromOrderReport(
    report({ s: "btcusdt-perp", S: "SELL", p: "45000", L: "45000" }),
    "BTC/USDT Perp",
  );
  assert.ok(draft);
  return draft!;
}

test("unread counts and appendNotification keep the existing helper contract", () => {
  let items = appendNotification(
    [],
    notificationFromTransfer({
      transfer_id: "tr-9",
      direction: "deposit",
      state: "pending",
      amount: "10",
      reason: "",
      account: "perp",
    }, "USDT"),
    "n1",
    100,
  );
  items = appendNotification(
    items,
    notificationFromTransferResult({ transfer_id: "tr-10", state: "failed", amount: "99" }, "USDT"),
    "n2",
    101,
  );
  assert.equal(items.length, 2);
  assert.equal(unreadCount(items), 2);
  items = items.map((item) => ({ ...item, read: true }));
  assert.equal(unreadCount(items), 0);
});

test("merged duplicates return the same array and beep policy suppresses coalesced updates", () => {
  const current = appendNotification(
    [],
    notificationFromOrderReport(report(), "BTC/USDT")!,
    "n1",
    100,
  );
  const result = mergeNotification(
    current,
    notificationFromOrderReport(report(), "BTC/USDT")!,
    "n2",
    101,
    100,
    spotOne,
  );
  assert.equal(result.effect, "duplicate");
  assert.equal(result.items, current);
  assert.equal(shouldBeepNotification({ kind: "fill", title: "", message: "" }, "added"), true);
  assert.equal(shouldBeepNotification({ kind: "fill", title: "", message: "" }, "updated"), true);
  assert.equal(
    shouldBeepNotification({ kind: "partial_fill", title: "", message: "" }, "updated"),
    false,
  );
  assert.equal(
    shouldBeepNotification({ kind: "amended", title: "", message: "" }, "updated"),
    false,
  );
  assert.equal(shouldBeepNotification({ kind: "system", title: "", message: "" }, "added"), false);
  assert.equal(shouldBeepNotification({ kind: "fill", title: "", message: "" }, "duplicate"), false);
});
