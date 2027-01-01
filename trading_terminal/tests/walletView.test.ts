// Wallet display helper tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  deliveryPositionUnrealizedPnl,
  isZeroBalance,
  positionUnrealizedPnl,
  visibleBalances,
  walletProductTitle,
} from "../src/lib/walletView";

test("zero balance detection handles exact decimal zero forms", () => {
  assert.equal(isZeroBalance({ free: "0", locked: "0" }), true);
  assert.equal(isZeroBalance({ free: "0.000000", locked: "0.00" }), true);
  assert.equal(isZeroBalance({ free: "-0", locked: "0" }), true);
  assert.equal(isZeroBalance({ free: "0.000001", locked: "0" }), false);
  assert.equal(isZeroBalance({ free: "0", locked: "1.5" }), false);
  assert.equal(isZeroBalance({ free: "", locked: "0" }), false);
  assert.equal(isZeroBalance({ free: "abc", locked: "0" }), false);
});

test("visibleBalances filters zero rows only when requested", () => {
  const balances = [
    { asset: "USDT", free: "100", locked: "0" },
    { asset: "BTC", free: "0", locked: "0" },
    { asset: "ETH", free: "0.000000", locked: "1" },
    { asset: "USD", free: "0.000001", locked: "0" },
  ];
  assert.equal(visibleBalances(balances, false).length, 4);
  assert.deepEqual(
    visibleBalances(balances, true).map((balance) => balance.asset),
    ["USDT", "ETH", "USD"],
  );
  assert.deepEqual(visibleBalances(balances, false), balances);
  assert.notEqual(visibleBalances(balances, false), balances);
});

test("wallet products use distinct titles on the General wallet page", () => {
  assert.equal(walletProductTitle("spot"), "Spot wallet");
  assert.equal(walletProductTitle("perpetual"), "Perpetual wallet");
  assert.equal(walletProductTitle("delivery"), "Delivery wallet");
  assert.equal(walletProductTitle("options"), "Options wallet");
});

test("positionUnrealizedPnl is null without a live mark or open size", () => {
  const base = {
    position: {
      user: 1,
      instrument: 1,
      size: "2",
      entry_price: "100",
      margin: "10",
      realized_pnl: "0",
      funding_index: "0",
      liquidation_price: "90",
      state: "open",
      opened_seq: 1,
      updated_seq: 2,
    },
    mark: { index: "101", mark: "105", timestamp_ms: 1 },
  };
  assert.equal(positionUnrealizedPnl(base), 10);
  assert.equal(positionUnrealizedPnl({ ...base, mark: null }), null);
  assert.equal(positionUnrealizedPnl({ ...base, position: { ...base.position, size: "0" } }), null);
});

test("delivery unrealized PnL uses inverse base-coin math", () => {
  const long = {
    position: {
      user: 1,
      instrument: 1,
      size: "10",
      entry_price: "10104",
      margin: "0.01",
      realized_pnl: "0",
      funding_index: "0",
      liquidation_price: "1",
      state: "open",
      opened_seq: 1,
      updated_seq: 2,
    },
    mark: { index: "10000", mark: "10000", timestamp_ms: 1 },
  };
  const pnl = deliveryPositionUnrealizedPnl(long, "100");
  assert.ok(pnl !== null);
  assert.ok(Math.abs(pnl - 1000 * (1 / 10104 - 1 / 10000)) < 1e-12);
  assert.ok(pnl < 0);
  assert.ok((deliveryPositionUnrealizedPnl(long, 100) ?? 0) < 0);
  const shortPnl = deliveryPositionUnrealizedPnl(
    { ...long, position: { ...long.position, size: "-10" } },
    "100",
  );
  assert.ok(shortPnl !== null && shortPnl > 0);
  assert.equal(deliveryPositionUnrealizedPnl(long, null), null);
  assert.equal(deliveryPositionUnrealizedPnl({ ...long, mark: null }, "100"), null);
  assert.equal(
    deliveryPositionUnrealizedPnl({ ...long, position: { ...long.position, size: "0" } }, "100"),
    null,
  );
  assert.equal(deliveryPositionUnrealizedPnl(long, "0"), null);
});
