// BBO merge tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  DepthBook,
  bookBadgeLabel,
  bookEmptyMessage,
  isBookTickerFrame,
  mergeBbo,
  type BookView,
} from "../src/lib/book";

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

test("e-less Binance bookTicker payloads are recognized", () => {
  // Live market-data bookTicker frames carry no `e` field.
  assert.equal(
    isBookTickerFrame({ A: "0.01", B: "1.1", a: "1.26015", b: "1.25814", s: "gbpusd", u: 138186 }),
    true,
  );
  assert.equal(isBookTickerFrame({ e: "bookTicker", b: "1", B: "1", a: "2", A: "1" }), true);
  assert.equal(isBookTickerFrame({ e: "depthUpdate", b: [], a: [], U: 1, u: 2 }), false);
  assert.equal(isBookTickerFrame({ e: "trade", b: "1", B: "1", a: "2", A: "1" }), false);
  assert.equal(isBookTickerFrame({ s: "gbpusd" }), false);
});

test("book badge and empty copy separate waiting depth from an empty book", () => {
  const empty: BookView = {
    bids: [],
    asks: [],
    lastUpdateId: null,
    stale: false,
    source: null,
  };
  assert.equal(bookBadgeLabel(empty, EMPTY), "no data");
  assert.match(bookEmptyMessage(empty, EMPTY), /Waiting for depth/);
  const bbo = mergeBbo(EMPTY, { b: "1.258", B: "2", a: "1.26", A: "3" });
  assert.equal(bookBadgeLabel(empty, bbo), "bbo only");
  assert.match(bookEmptyMessage(empty, bbo), /Waiting for the depth snapshot/);
  const snapshotEmpty: BookView = { ...empty, lastUpdateId: 12, source: "snapshot" };
  assert.equal(bookBadgeLabel(snapshotEmpty, bbo), "empty");
  assert.match(bookEmptyMessage(snapshotEmpty, bbo), /Book is empty/);
  const stale: BookView = { ...snapshotEmpty, stale: true };
  assert.equal(bookBadgeLabel(stale, bbo), "stale");
  assert.match(bookEmptyMessage(stale, bbo), /Depth is stale/);
});

test("the depth view supports twenty levels per side (best price first)", () => {
  const book = new DepthBook();
  const bids = Array.from({ length: 25 }, (_, index) => [String(100 - index), "1"]);
  const asks = Array.from({ length: 25 }, (_, index) => [String(101 + index), "2"]);
  book.applySnapshot({
    e: "depthSnapshot",
    lastUpdateId: 1,
    bids,
    asks,
  } as never);
  const view = book.view(20);
  assert.equal(view.bids.length, 20);
  assert.equal(view.asks.length, 20);
  assert.deepEqual(view.bids[0], ["100", "1"]);
  assert.deepEqual(view.bids[19], ["81", "1"]);
  assert.deepEqual(view.asks[0], ["101", "2"]);
  assert.deepEqual(view.asks[19], ["120", "2"]);
});
