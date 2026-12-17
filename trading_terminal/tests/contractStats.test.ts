// Perpetual contract-strip tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { resolvePerpOpenInterest } from "../src/lib/contractStats";

test("perp open interest prefers the live mark stream and falls back to state", () => {
  assert.equal(resolvePerpOpenInterest("12.5", "15"), "15");
  assert.equal(resolvePerpOpenInterest("12.5", "0"), "0");
  assert.equal(resolvePerpOpenInterest("12.5", null), "12.5");
  assert.equal(resolvePerpOpenInterest("12.5", ""), "12.5");
  assert.equal(resolvePerpOpenInterest(null, undefined), null);
  assert.equal(resolvePerpOpenInterest("n/a", "15"), "15");
});
