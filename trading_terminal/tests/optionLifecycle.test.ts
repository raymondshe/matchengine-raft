// Options lifecycle helper tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { defaultOptionExpiry } from "../src/lib/optionLifecycle";

test("default option expiry prefers the nearest trading expiry and keeps all expiries available", () => {
  const expiries = [1_000, 2_000, 3_000, 4_000];
  assert.equal(defaultOptionExpiry(expiries, [4_000], 500), 4_000);
  assert.equal(defaultOptionExpiry(expiries, [3_000, 4_000], 500), 3_000);
});

test("default option expiry falls back to the nearest future expiry when none are trading", () => {
  const expiries = [1_000, 2_000, 3_000];
  assert.equal(defaultOptionExpiry(expiries, [], 1_500), 2_000);
  assert.equal(defaultOptionExpiry([], [], 1_500), null);
});
