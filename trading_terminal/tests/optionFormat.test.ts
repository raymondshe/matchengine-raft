// Options formatting helper tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { greek, greekTitle, ivLabel, leverageLabel } from "../src/lib/optionFormat";

test("intrinsic-fallback IV renders as an em dash rather than 0.00%", () => {
  assert.equal(ivLabel("0"), "—");
  assert.equal(ivLabel("0.0001", "1"), "—");
  assert.equal(ivLabel("0.25"), "25.00%");
});

test("Greeks default to Binance-style per-share decimals with a per-contract toggle", () => {
  assert.equal(greek("44.99"), "0.4499");
  assert.equal(greek("44.99", { perContract: true }), "44.99");
  assert.equal(greek("44.99", { multiplier: 100, perContract: false }), "0.4499");
  assert.equal(greek("-5.41"), "-0.0541");
  assert.equal(greek("0.0123", { perContract: false }), "0.000123");
  assert.equal(greek("0.0123", { perContract: true }), "0.0123");
  assert.equal(greek(""), "—");
  assert.equal(
    greekTitle("Delta", "44.99", { multiplier: 100 }),
    "Delta 0.4499 per share · 44.99 per contract (×100)",
  );
});

test("tiny effective leverage uses <0.01x and zero uses a dash", () => {
  assert.equal(leverageLabel("0.0024"), "<0.01x");
  assert.equal(leverageLabel("3.2"), "3.20x");
  assert.equal(leverageLabel("0"), "—");
});
