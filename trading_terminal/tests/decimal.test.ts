// Exact tick/step checks used by the spot/perp ticket.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  compareDecimalStrings,
  decimalParts,
  floorDecimal,
  isMultipleOfStep,
  midSnappedToTick,
  multiplyDecimalStrings,
} from "../src/lib/decimal";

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


test("exact decimal comparison and floor avoid binary float noise", () => {
  assert.equal(compareDecimalStrings("1.250845", "1.250845"), 0);
  assert.equal(compareDecimalStrings("999168.5808261", "999168.5808261"), 0);
  assert.equal(compareDecimalStrings("1.250845", "1.250846"), -1);
  assert.equal(compareDecimalStrings("-1", "0.1"), -1);
  assert.equal(floorDecimal("16463.914509000000000029", 2), "16463.91");
  assert.equal(floorDecimal("999168.5808261", 2), "999168.58");
  assert.equal(floorDecimal("1.2300", 4), "1.23");
});

test("spot Mid quick-price snaps to a 5-decimal tick for even and odd spreads", () => {
  assert.equal(midSnappedToTick("1.25084", "1.25085", "0.00001"), "1.25085");
  assert.equal(midSnappedToTick("1.25084", "1.25086", "0.00001"), "1.25085");
  assert.equal(midSnappedToTick("1.25080", "1.25083", "0.00001"), "1.25082");
  assert.equal(isMultipleOfStep(midSnappedToTick("1.25080", "1.25083", "0.00001"), "0.00001"), true);
});


test("exact decimal notional multiplication preserves full precision", () => {
  assert.equal(multiplyDecimalStrings("1.25084", "2"), "2.50168");
  assert.equal(multiplyDecimalStrings("45000.5", "0.0001"), "4.50005");
  assert.equal(multiplyDecimalStrings("-1.5", "2"), "-3");
});
