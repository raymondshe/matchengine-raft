// Session preference persistence tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  OPTIONS_WINDOW_KEY,
  TERMINAL_CHART_INDICATORS_KEY,
  parseStoredChoice,
  parseStoredString,
  parseStoredUserId,
  parseStoredView,
  readStorage,
  readStoredChartIndicators,
  readStoredSymbol,
  readStoredUserId,
  readStoredView,
  TERMINAL_SYMBOL_KEY,
  TERMINAL_USER_KEY,
  TERMINAL_VIEW_KEY,
  WALLET_HIDE_ZERO_KEY,
  writeStorage,
  writeStoredChartIndicators,
  writeStoredSymbol,
  writeStoredUserId,
  writeStoredView,
  type StorageLike,
} from "../src/lib/persistence";

function memoryStorage(initial: Record<string, string> = {}): StorageLike & {
  data: Map<string, string>;
} {
  const data = new Map(Object.entries(initial));
  return {
    data,
    getItem: (key) => data.get(key) ?? null,
    setItem: (key, value) => {
      data.set(key, value);
    },
  };
}

const blockedStorage: StorageLike = {
  getItem: () => {
    throw new Error("blocked");
  },
  setItem: () => {
    throw new Error("blocked");
  },
};

test("user id parses valid integers and falls back on malformed values", () => {
  assert.equal(parseStoredUserId("4"), 4);
  assert.equal(parseStoredUserId(" 12 "), 12);
  assert.equal(parseStoredUserId("3.9"), 3);
  assert.equal(parseStoredUserId("0"), 0);
  assert.equal(parseStoredUserId("-1"), 1);
  assert.equal(parseStoredUserId("abc"), 1);
  assert.equal(parseStoredUserId(null), 1);
  assert.equal(parseStoredUserId("", 7), 7);
});

test("user id, symbol, view and filters round-trip through storage", () => {
  const store = memoryStorage();
  writeStoredUserId(4, store);
  assert.equal(readStoredUserId(store), 4);
  assert.equal(store.data.get(TERMINAL_USER_KEY), "4");

  writeStoredSymbol("btcusdt-perp", store);
  assert.equal(readStoredSymbol(store), "btcusdt-perp");
  assert.equal(store.data.get(TERMINAL_SYMBOL_KEY), "btcusdt-perp");

  writeStoredView("perp", store);
  assert.equal(readStoredView(store), "perp");
  assert.equal(store.data.get(TERMINAL_VIEW_KEY), "perp");
  assert.equal(parseStoredView("perpetuals"), "perp");
  assert.equal(parseStoredView("delivery"), "delivery");
  assert.equal(parseStoredView("deliveries"), "delivery");
  assert.equal(parseStoredView("bogus"), null);

  writeStorage(OPTIONS_WINDOW_KEY, "0", store);
  assert.equal(readStorage(OPTIONS_WINDOW_KEY, store), "0");
  assert.equal(parseStoredChoice("quote", ["base", "quote"] as const, "base"), "quote");
  assert.equal(parseStoredChoice("bogus", ["base", "quote"] as const, "base"), "base");
  assert.equal(parseStoredString("  "), null);

  writeStoredChartIndicators(["vwap", "ma", "bogus" as never], store);
  assert.equal(store.data.get(TERMINAL_CHART_INDICATORS_KEY), "ma,vwap");
  assert.deepEqual(readStoredChartIndicators(store), ["ma", "vwap"]);
  writeStoredChartIndicators([], store);
  assert.equal(store.data.get(TERMINAL_CHART_INDICATORS_KEY), "");
  assert.deepEqual(readStoredChartIndicators(store), []);
  writeStorage(WALLET_HIDE_ZERO_KEY, "1", store);
  assert.equal(readStorage(WALLET_HIDE_ZERO_KEY, store), "1");
});

test("blocked storage never throws and reports empty defaults", () => {
  assert.equal(readStorage(TERMINAL_USER_KEY, blockedStorage), null);
  writeStorage(TERMINAL_USER_KEY, "4", blockedStorage);
  writeStoredUserId(4, blockedStorage);
  assert.equal(readStoredUserId(blockedStorage), 1);
  assert.equal(readStoredSymbol(blockedStorage), null);
  assert.equal(readStoredView(blockedStorage), null);
  assert.deepEqual(readStoredChartIndicators(blockedStorage), []);
  writeStoredChartIndicators(["ma"], blockedStorage);
});

test("missing browser storage defaults only when no store is supplied", () => {
  // Node has no `window`; the default storage path must be safe.
  assert.equal(readStorage(TERMINAL_USER_KEY), null);
  writeStorage(TERMINAL_USER_KEY, "9");
  assert.equal(parseStoredUserId(null), 1);
});
