// Option favorite-strike persistence tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  OPTIONS_FAVORITE_STRIKES_KEY,
  canonicalStrike,
  isFavoriteStrike,
  parseOptionFavorites,
  readOptionFavorites,
  toggleFavoriteStrike,
  writeOptionFavorites,
  type OptionFavorites,
} from "../src/lib/optionsFavorites";
import type { StorageLike } from "../src/lib/persistence";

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

test("strike canonicalization accepts plain positive decimals only", () => {
  assert.equal(canonicalStrike("600.00"), "600");
  assert.equal(canonicalStrike(" 610.5 "), "610.5");
  assert.equal(canonicalStrike("0"), null);
  assert.equal(canonicalStrike("-600"), null);
  assert.equal(canonicalStrike("abc"), null);
  assert.equal(canonicalStrike(""), null);
});

test("favorites toggle, sort and scope by underlying", () => {
  let favorites: OptionFavorites = {};
  assert.equal(isFavoriteStrike(favorites, "QQQ", "600"), false);
  favorites = toggleFavoriteStrike(favorites, "QQQ", "610.00");
  favorites = toggleFavoriteStrike(favorites, "QQQ", "600");
  favorites = toggleFavoriteStrike(favorites, "spy", "500");
  assert.deepEqual(favorites, { QQQ: ["600", "610"], SPY: ["500"] });
  assert.equal(isFavoriteStrike(favorites, "qqq", "610"), true);
  assert.equal(isFavoriteStrike(favorites, "QQQ", "620"), false);
  favorites = toggleFavoriteStrike(favorites, "QQQ", "610");
  assert.deepEqual(favorites, { QQQ: ["600"], SPY: ["500"] });
  favorites = toggleFavoriteStrike(favorites, "QQQ", "600");
  assert.deepEqual(favorites, { SPY: ["500"] });
  assert.equal(toggleFavoriteStrike(favorites, "QQQ", "bad"), favorites);
});

test("malformed stored favorites fall back safely", () => {
  assert.deepEqual(parseOptionFavorites(null), {});
  assert.deepEqual(parseOptionFavorites("not json"), {});
  assert.deepEqual(parseOptionFavorites("[]"), {});
  assert.deepEqual(parseOptionFavorites('{"qqq": "600"}'), {});
  assert.deepEqual(
    parseOptionFavorites('{"qqq": ["610.00", "bad", "600", "610"], "": ["1"]}'),
    { QQQ: ["600", "610"] },
  );
});

test("favorites round-trip through storage and survive blocked storage", () => {
  const store = memoryStorage();
  const favorites = toggleFavoriteStrike({}, "QQQ", "600");
  writeOptionFavorites(favorites, store);
  assert.equal(
    store.data.get(OPTIONS_FAVORITE_STRIKES_KEY),
    '{"QQQ":["600"]}',
  );
  assert.deepEqual(readOptionFavorites(store), favorites);
  assert.deepEqual(readOptionFavorites(null), {});
  const blocked: StorageLike = {
    getItem: () => {
      throw new Error("blocked");
    },
    setItem: () => {
      throw new Error("blocked");
    },
  };
  assert.deepEqual(readOptionFavorites(blocked), {});
  writeOptionFavorites(favorites, blocked);
});
