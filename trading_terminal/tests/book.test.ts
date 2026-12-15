// BBO merge tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { mergeBbo } from "../src/lib/book";

const EMPTY = { bid: null, bidSize: null, ask: null, askSize: null };

test("a bookTicker frame updates both live sides", () => {
  const next = mergeBbo(EMPTY, { b: "31.08", B: "2", a: "31.5", A: "3" });
  assert.deepEqual(next, { bid: "31.08", bidSize: "2", ask: "31.5", askSize: "3" });
});

test("zero sides clear the cached quote instead of keeping stale levels", () => {
  const quoted = { bid: "29.06", bidSize: "1", ask: "31.08", askSize: "1" };
  assert.deepEqual(mergeBbo(quoted, { b: "0", B: "0", a: "0", A: "0" }), EMPTY);
  assert.deepEqual(mergeBbo(quoted, { b: "0", B: "0", a: "31.2", A: "4" }), {
    bid: null,
    bidSize: null,
    ask: "31.2",
    askSize: "4",
  });
  assert.deepEqual(mergeBbo(quoted, { b: "29.1", B: "5", a: "0", A: "0" }), {
    bid: "29.1",
    bidSize: "5",
    ask: null,
    askSize: null,
  });
});
