// Perp price-band validation tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { perpPriceBandError } from "../src/lib/orderValidation";

test("perp price band rejects out-of-band prices with formatted edges", () => {
  const error = perpPriceBandError("40000", "45822.69", 500, "0.01");
  assert.ok(error);
  assert.match(error ?? "", /5% band/);
  assert.match(error ?? "", /43,531\.56/);
  assert.match(error ?? "", /48,113\.82/);
  assert.equal(perpPriceBandError("45000", "45822.69", 500, "0.01"), null);
  assert.match(perpPriceBandError("45000.005", "45822.69", 500, "0.01") ?? "", /price tick/);
});
