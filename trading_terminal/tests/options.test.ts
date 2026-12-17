// Pure option-ticket tests. Run with `npm test` (esbuild + node:test).

import assert from "node:assert/strict";
import { test } from "node:test";

import type { OptionChainRow } from "../src/lib/options";
import { listedOptionTarget, riskPhaseAllowed } from "../src/lib/optionLifecycle";
import { sideIv } from "../src/lib/optionFormat";
import { transferOptionCollateral } from "../src/lib/options";
import {
  deepLinkedOptionRow,
  optionCloseSeed,
  optionSelectionBlocked,
  parseOptionDeepLink,
  snapToTick,
} from "../src/lib/optionTicket";

test("expired and settling option contracts stay out of the live chain", () => {
  const now = 1_797_291_000_000; // after the 2026-12-14 21:00 UTC expiry
  const target = (phase: string | undefined, options_expiry_ts: number) => ({
    id: "QQQ-261214-590-C",
    product: "options",
    options_expiry_ts,
    phase,
  });
  assert.equal(listedOptionTarget(target("settling", 1_797_282_000_000), now), false);
  assert.equal(listedOptionTarget(target("delisted", 1_797_282_000_000), now), false);
  assert.equal(listedOptionTarget(target("expired", 1_797_368_400_000), now), false);
  assert.equal(listedOptionTarget(target("expiry_halt", 1_797_368_400_000), now), false);
  assert.equal(listedOptionTarget(target("trading", 1_797_368_400_000), now), true);
  assert.equal(listedOptionTarget(target("close_only", 1_797_368_400_000), now), true);
  assert.equal(listedOptionTarget(target("settling", 1_797_368_400_000), now), false);
  assert.equal(listedOptionTarget(target(undefined, 1_797_282_000_000), now), false);
  // Older catalogs without option terms still reach the bounded chain read.
  assert.equal(listedOptionTarget(target("trading", 0), now), true);
  assert.equal(listedOptionTarget(target("settling", 0), now), false);
});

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

function chainRow(contract: number, expiryTs: number): OptionChainRow {
  return {
    symbol: `QQQ-261225-640-C`,
    option_side: "CALL",
    contract,
    expiryTs,
    right: "Call",
    strike: "640",
    bid: "0",
    ask: "0",
    last: "0",
    mark: "0",
    iv: "0",
    greeks: { delta: "0", gamma: "0", vega: "0", theta: "0", rho: "0" },
    openInterest: "0",
    volume: "0",
    stressImPerContract: "0",
    stressMmPerContract: "0",
    tsMs: 0,
  };
}

test("a deep-linked contract cannot override an explicit expiry", () => {
  const dec16 = 1_797_454_800_000;
  const dec25 = 1_798_156_800_000;
  const rows = [chainRow(685209108, dec16), chainRow(9, dec25)];

  // The report's reproduced URL requests 12-25 but names a 12-16 contract;
  // the mismatched contract must be ignored rather than switching expiry.
  assert.equal(deepLinkedOptionRow(rows, 685209108, dec25), null);
  // The canonical 12-25 deep link selects the 640C contract on that expiry.
  assert.equal(deepLinkedOptionRow(rows, 9, dec25)?.expiryTs, dec25);
  // Without an explicit expiry the deep link still selects its own expiry.
  assert.equal(deepLinkedOptionRow(rows, 9, null)?.expiryTs, dec25);
  assert.equal(deepLinkedOptionRow(rows, 685209108, "all")?.expiryTs, dec16);
  assert.equal(deepLinkedOptionRow(rows, null, dec25), null);
});

test("an explicit selection of a missing contract stays blocked instead of retargeting", () => {
  const rows = [chainRow(9, 1_798_156_800_000)];
  // A rotated/expired contract is not in the live rows: keep it blocked.
  assert.equal(optionSelectionBlocked(rows, 685_209_127, false), true);
  // The same contract still exists (e.g. under another expiry filter): allow
  // the expiry-switch fallback to pick the nearest row.
  assert.equal(optionSelectionBlocked(rows, 9, false), false);
  // A visible selected row is never considered blocked.
  assert.equal(optionSelectionBlocked(rows, 685_209_127, true), false);
  // No selection: normal first-paint/default selection.
  assert.equal(optionSelectionBlocked(rows, null, false), false);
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
    assert.equal(calls[0].url, "/api/v1/wallet/transfer");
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

test("risk phase gate matches the BFF feed_pending allowance", () => {
  for (const phase of ["", "trading", "LISTED", " ready ", "feed_pending"]) {
    assert.equal(riskPhaseAllowed(phase), true, phase);
  }
  for (const phase of [
    "close_only",
    "expired",
    "expiry_halt",
    "settling",
    "settled",
    "delisted",
    "failed",
    "announced",
    "initializing",
  ]) {
    assert.equal(riskPhaseAllowed(phase), false, phase);
  }
});

test("side IV is hidden without a live side price or solved side IV", () => {
  assert.equal(sideIv("0", "0.69"), null);
  assert.equal(sideIv("", "0.25"), null);
  assert.equal(sideIv("31.08", null), null);
  assert.equal(sideIv("31.08", "0"), null);
  assert.equal(sideIv("31.08", "0.69"), "0.69");
  assert.equal(sideIv(29.06, 0.25), "0.25");
});
