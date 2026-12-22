// Option contract search tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import type { OptionChainRow } from "../src/lib/options";
import {
  optionSearchLabel,
  resolveOptionSearch,
  searchOptionRows,
} from "../src/lib/optionsSearch";

const EXPIRY_A = Date.UTC(2026, 11, 25);
const EXPIRY_B = Date.UTC(2027, 0, 29);

function row(
  contract: number,
  expiryTs: number,
  strike: string,
  side: "CALL" | "PUT",
): OptionChainRow {
  const suffix = side === "CALL" ? "C" : "P";
  return {
    symbol: `QQQ-${expiryTs === EXPIRY_A ? "261225" : "270129"}-${strike}-${suffix}`,
    option_side: side,
    contract,
    expiryTs,
    right: side === "CALL" ? "Call" : "Put",
    strike,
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

const rows = [
  row(1, EXPIRY_A, "600", "CALL"),
  row(2, EXPIRY_A, "600", "PUT"),
  row(3, EXPIRY_A, "610", "CALL"),
  row(4, EXPIRY_B, "600", "CALL"),
  row(5, EXPIRY_B, "620", "PUT"),
];

test("search matches symbols, strikes, sides, dates and contract ids", () => {
  assert.deepEqual(
    searchOptionRows(rows, "QQQ-261225-610-C", "all").map((entry) => entry.contract),
    [3],
  );
  assert.deepEqual(
    searchOptionRows(rows, "261225 call 600", "all").map((entry) => entry.contract),
    [1],
  );
  assert.deepEqual(
    searchOptionRows(rows, "600 put", "all").map((entry) => entry.contract),
    [2],
  );
  assert.deepEqual(
    searchOptionRows(rows, "2027-01-29", "all").map((entry) => entry.contract),
    [4, 5],
  );
  assert.deepEqual(
    searchOptionRows(rows, "4", "all").map((entry) => entry.contract),
    [4],
  );
  assert.deepEqual(searchOptionRows(rows, "   ", "all"), []);
});

test("search is scoped to the active expiry when one is selected", () => {
  assert.deepEqual(
    searchOptionRows(rows, "600 call", EXPIRY_A).map((entry) => entry.contract),
    [1],
  );
  assert.deepEqual(
    searchOptionRows(rows, "600 call", EXPIRY_B).map((entry) => entry.contract),
    [4],
  );
  assert.deepEqual(searchOptionRows(rows, "620", EXPIRY_A), []);
});

test("resolve picks exact symbol/id/label matches before ranked tokens", () => {
  assert.equal(resolveOptionSearch(rows, "QQQ-261225-600-P", "all")?.contract, 2);
  assert.equal(resolveOptionSearch(rows, "5", "all")?.contract, 5);
  assert.equal(resolveOptionSearch(rows, optionSearchLabel(rows[4]), "all")?.contract, 5);
  assert.equal(resolveOptionSearch(rows, "610", "all")?.contract, 3);
  assert.equal(resolveOptionSearch(rows, "does-not-exist", "all"), null);
  assert.equal(resolveOptionSearch(rows, "", "all"), null);
});

test("search labels carry symbol, side, strike and expiry date", () => {
  assert.equal(optionSearchLabel(rows[0]), "QQQ-261225-600-C · Call 600 · 2026-12-25");
  assert.equal(optionSearchLabel(rows[4]), "QQQ-270129-620-P · Put 620 · 2027-01-29");
});
