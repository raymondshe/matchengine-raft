import assert from "node:assert/strict";
import { test } from "node:test";

import { chartPriceFormat } from "../src/lib/chartPrice";

test("chart price format follows the order-book tick precision", () => {
  assert.deepEqual(chartPriceFormat("0.00001"), {
    type: "price",
    precision: 5,
    minMove: 0.00001,
  });
  assert.deepEqual(chartPriceFormat("0.0000100"), {
    type: "price",
    precision: 5,
    minMove: 0.00001,
  });
  assert.deepEqual(chartPriceFormat("0.01"), {
    type: "price",
    precision: 2,
    minMove: 0.01,
  });
  assert.deepEqual(chartPriceFormat("0.05"), {
    type: "price",
    precision: 2,
    minMove: 0.05,
  });
  assert.deepEqual(chartPriceFormat("1"), {
    type: "price",
    precision: 0,
    minMove: 1,
  });
});

test("chart price format falls back to price decimals and then two digits", () => {
  assert.deepEqual(chartPriceFormat(undefined, 5), {
    type: "price",
    precision: 5,
    minMove: 0.00001,
  });
  assert.deepEqual(chartPriceFormat("not-a-tick", 4), {
    type: "price",
    precision: 4,
    minMove: 0.0001,
  });
  assert.deepEqual(chartPriceFormat(null, null), {
    type: "price",
    precision: 2,
    minMove: 0.01,
  });
  assert.deepEqual(chartPriceFormat("0", -1), {
    type: "price",
    precision: 2,
    minMove: 0.01,
  });
});

test("chart price format keeps high-precision fixed-point ticks bounded", () => {
  const format = chartPriceFormat("0.000000000000000001");
  assert.equal(format.precision, 18);
  assert.equal(format.minMove, 1e-18);
  assert.equal(chartPriceFormat("0.0001", 18).precision, 4);
});
