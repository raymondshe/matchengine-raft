// Options formatting helper tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { ivLabel, leverageLabel } from "../src/lib/optionFormat";

test("intrinsic-fallback IV renders as n/a rather than 0.00%", () => {
  assert.equal(ivLabel("0"), "n/a");
  assert.equal(ivLabel("0.0001", "1"), "n/a");
  assert.equal(ivLabel("0.25"), "25.00%");
});

test("tiny effective leverage uses <0.01x and zero uses a dash", () => {
  assert.equal(leverageLabel("0.0024"), "<0.01x");
  assert.equal(leverageLabel("3.2"), "3.20x");
  assert.equal(leverageLabel("0"), "—");
});
