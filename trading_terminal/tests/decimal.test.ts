// Exact tick/step checks used by the spot/perp ticket.

import assert from "node:assert/strict";
import { test } from "node:test";

import { decimalParts, isMultipleOfStep } from "../src/lib/decimal";

test("decimal parts keep every digit of an 18-scale value", () => {
  assert.deepEqual(decimalParts("1.2300"), { digits: 12300n, scale: 4 });
  assert.deepEqual(decimalParts("0.00001"), { digits: 1n, scale: 5 });
  assert.equal(decimalParts("1e-8"), null);
});

test("a quantity must be an exact multiple of the instrument step", () => {
  assert.equal(isMultipleOfStep("0.0001", "0.0001"), true);
  assert.equal(isMultipleOfStep("0.0002", "0.0001"), true);
  assert.equal(isMultipleOfStep("0.00015", "0.0001"), false);
  assert.equal(isMultipleOfStep("0.00001", "0.0001"), false);
  assert.equal(isMultipleOfStep("1", "0.1"), true);
  assert.equal(isMultipleOfStep("1.05", "0.05"), true);
});

test("an unknown step or malformed value is handled without floating point", () => {
  assert.equal(isMultipleOfStep("1.234567890123456789", undefined), true);
  assert.equal(isMultipleOfStep("1.234567890123456789", "0"), true);
  assert.equal(isMultipleOfStep("not-a-number", "0.01"), false);
});
