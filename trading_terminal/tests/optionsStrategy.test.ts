// Pure options strategy/payoff and IV-surface tests.

import assert from "node:assert/strict";
import { test } from "node:test";

import type { OptionChainRow } from "../src/lib/options";
import {
  buildIvSurface,
  buildPresetLegs,
  strategyPayoffAtExpiry,
  summarizeStrategy,
} from "../src/lib/optionsStrategy";

function row(
  strike: number,
  right: "CALL" | "PUT",
  mark: string,
  overrides: Partial<OptionChainRow> = {},
): OptionChainRow {
  return {
    symbol: `QQQ-261225-${strike}-${right === "CALL" ? "C" : "P"}`,
    option_side: right,
    contract: strike * 10 + (right === "CALL" ? 1 : 2),
    expiryTs: 1_798_156_800_000,
    right: right === "CALL" ? "Call" : "Put",
    strike: String(strike),
    bid: mark,
    ask: mark,
    last: mark,
    mark,
    iv: "0.25",
    greeks: { delta: "0.5", gamma: "0.01", vega: "1", theta: "-0.1", rho: "0.1" },
    openInterest: "10",
    volume: "2",
    stressImPerContract: "0",
    stressMmPerContract: "0",
    tsMs: 1,
    ...overrides,
  };
}

const rows = [
  row(80, "PUT", "20"),
  row(90, "CALL", "8"),
  row(90, "PUT", "1"),
  row(100, "CALL", "5"),
  row(100, "PUT", "4"),
  row(110, "CALL", "2"),
  row(110, "PUT", "9"),
  row(120, "CALL", "1"),
  row(120, "PUT", "15"),
];

test("preset legs use the ATM strike and the next wing", () => {
  const bull = buildPresetLegs("bull_call_spread", rows, 1_798_156_800_000, 103);
  assert.equal(bull.length, 2);
  assert.deepEqual(
    bull.map((leg) => [leg.right, leg.strike, leg.side]),
    [
      ["call", 100, "Buy"],
      ["call", 110, "Sell"],
    ],
  );
  const condor = buildPresetLegs("iron_condor", rows, 1_798_156_800_000, 103);
  assert.equal(condor.length, 4);
  assert.deepEqual(
    condor.map((leg) => [leg.right, leg.strike, leg.side]),
    [
      ["put", 90, "Sell"],
      ["put", 80, "Buy"],
      ["call", 110, "Sell"],
      ["call", 120, "Buy"],
    ],
  );
});

test("straddle buys the ATM call and put", () => {
  const legs = buildPresetLegs("long_straddle", rows, 1_798_156_800_000, 100);
  assert.deepEqual(
    legs.map((leg) => [leg.right, leg.strike, leg.side]),
    [
      ["call", 100, "Buy"],
      ["put", 100, "Buy"],
    ],
  );
});

test("a long call has bounded loss and unbounded profit", () => {
  const legs = buildPresetLegs("long_call", rows, 1_798_156_800_000, 100);
  const summary = summarizeStrategy(legs);
  assert.equal(summary.netPremium, 500);
  assert.equal(summary.maxLoss, 500);
  assert.equal(summary.maxProfit, Number.POSITIVE_INFINITY);
  assert.deepEqual(summary.breakevens, [105]);
  assert.equal(strategyPayoffAtExpiry(legs, 120, 100), 1500);
});

test("a bull call spread has a bounded debit payoff", () => {
  const legs = buildPresetLegs("bull_call_spread", rows, 1_798_156_800_000, 103);
  const summary = summarizeStrategy(legs);
  assert.equal(summary.netPremium, 300);
  assert.equal(summary.maxLoss, 300);
  assert.equal(summary.maxProfit, 700);
  assert.deepEqual(summary.breakevens, [103]);
});

test("a short call reports unlimited loss and a credit", () => {
  const legs = buildPresetLegs("long_call", rows, 1_798_156_800_000, 100);
  legs[0] = { ...legs[0], side: "Sell" };
  const summary = summarizeStrategy(legs);
  assert.equal(summary.netPremium, -500);
  assert.equal(summary.maxProfit, 500);
  assert.equal(summary.maxLoss, Number.POSITIVE_INFINITY);
  assert.deepEqual(summary.breakevens, [105]);
});

test("the IV surface groups by expiry/right and omits zero marks", () => {
  const callRows = [
    row(100, "CALL", "5", { expiryTs: 20, iv: "0.3" }),
    row(90, "CALL", "8", { expiryTs: 20, iv: "0.35" }),
    row(100, "CALL", "5", { expiryTs: 10, iv: "0.2" }),
    row(100, "PUT", "4", { expiryTs: 20, iv: "0.4" }),
    row(110, "CALL", "2", { expiryTs: 20, iv: "0" }),
    row(120, "CALL", "1", { expiryTs: 20, iv: "0.000001" }),
  ];
  const surface = buildIvSurface(callRows, "all", "call");
  assert.deepEqual(surface.expiries, [10, 20]);
  assert.deepEqual(surface.strikes, [90, 100]);
  assert.equal(surface.series.length, 2);
  assert.equal(surface.minIv, 0.2);
  assert.equal(surface.maxIv, 0.35);
  assert.deepEqual(
    surface.series[1].points.map((point) => point.strike),
    [90, 100],
  );
  const puts = buildIvSurface(callRows, 20, "put");
  assert.equal(puts.series.length, 1);
  assert.deepEqual(puts.strikes, [100]);
});
