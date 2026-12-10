// Pure option-ticket tests. Run with `npm test` (esbuild + node:test).

import assert from "node:assert/strict";
import { test } from "node:test";

import { transferOptionCollateral } from "../src/lib/options";
import {
  optionCloseSeed,
  parseOptionDeepLink,
  snapToTick,
} from "../src/lib/optionTicket";

test("tick snapping rounds to the nearest ledger tick", () => {
  assert.equal(snapToTick("10.234", "0.01"), "10.23");
  assert.equal(snapToTick("10.235", "0.01"), "10.24");
  assert.equal(snapToTick("0.005", "0.01"), "0.01");
  assert.equal(snapToTick("5", "0.1"), "5");
  assert.equal(snapToTick("5.249", "0.05"), "5.25");
  assert.equal(snapToTick("10.239999999999999999", "0.01"), "10.24");
});

test("tick snapping leaves an unknown tick or value untouched", () => {
  assert.equal(snapToTick("10.234", undefined), "10.234");
  assert.equal(snapToTick("10.234", "0"), "10.234");
  assert.equal(snapToTick("not-a-price", "0.01"), "not-a-price");
});

test("option deep links parse underlying, expiry, contract and chart tab", () => {
  const link = parseOptionDeepLink(
    "?view=options&underlying=QQQ&expiry=1798761600000&contract=42&tab=chart",
  );
  assert.deepEqual(link, {
    underlying: "QQQ",
    expiry: 1798761600000,
    contract: 42,
    tab: "chart",
  });
  assert.equal(parseOptionDeepLink("?expiry=all").expiry, "all");
});

test("invalid deep-link values are ignored", () => {
  const link = parseOptionDeepLink("?underlying=&expiry=soon&contract=0&tab=chain");
  assert.equal(link.underlying, "");
  assert.equal(link.expiry, null);
  assert.equal(link.contract, null);
  assert.equal(link.tab, "chain");
  assert.deepEqual(parseOptionDeepLink(""), {
    underlying: null,
    expiry: null,
    contract: null,
    tab: null,
  });
});

test("Close seeds a reduce-only opposite-side ticket", () => {
  assert.deepEqual(optionCloseSeed(2.5, "10.24", "10.3", "10.27"), {
    side: "Sell",
    price: "10.24",
    volume: "2.5",
    reduceOnly: true,
  });
  assert.deepEqual(optionCloseSeed(-3, "", "10.3", "10.27"), {
    side: "Buy",
    price: "10.3",
    volume: "3",
    reduceOnly: true,
  });
  assert.deepEqual(optionCloseSeed(4, "", "", "10.27"), {
    side: "Sell",
    price: "10.27",
    volume: "4",
    reduceOnly: true,
  });
  assert.equal(optionCloseSeed(0, "10", "11", "10.5"), null);
  assert.equal(optionCloseSeed(Number.NaN, "10", "11", "10.5"), null);
});

test("Add margin posts a deposit or withdraw to the options wallet route", async () => {
  const calls: Array<{ url: string; body: unknown }> = [];
  const original = globalThis.fetch;
  globalThis.fetch = (async (input, init) => {
    calls.push({
      url: String(input),
      body: init?.body ? JSON.parse(String(init.body)) : null,
    });
    return new Response(
      JSON.stringify({
        schema_version: 1,
        target: "qqq-options",
        user_id: 7,
        transfer_id: "9001",
        client_transfer_id: "opt-dep-1",
        direction: "deposit",
        asset: 2,
        state: "Pending",
      }),
      { status: 200, headers: { "content-type": "application/json" } },
    );
  }) as typeof fetch;
  try {
    const result = await transferOptionCollateral({
      target: "qqq-options",
      userId: 7,
      direction: "deposit",
      amount: "1000",
      clientTransferId: "opt-dep-1",
    });
    assert.equal(result.state, "Pending");
    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, "/demo/api/wallet/transfer");
    assert.deepEqual(calls[0].body, {
      user_id: 7,
      target: "qqq-options",
      direction: "deposit",
      amount: "1000",
      client_transfer_id: "opt-dep-1",
    });
  } finally {
    globalThis.fetch = original;
  }
});
