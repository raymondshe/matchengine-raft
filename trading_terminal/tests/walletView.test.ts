// Wallet display helper tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { isZeroBalance, visibleBalances } from "../src/lib/walletView";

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
