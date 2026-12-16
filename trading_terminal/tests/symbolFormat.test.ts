// Exact symbol-precision display tests. The order book must never expose a
// binary floating-point artifact such as 3.9699999999999998.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  addDecimalStrings,
  floorDecimalToStep,
  midDecimalStrings,
  roundDecimalToStep,
} from "../src/lib/decimal";
import {
  displayForOptionContract,
  displayForTarget,
  formatSymbolPrice,
  mergeDisplay,
  formatSymbolQuantity,
  formatSymbolQuote,
} from "../src/lib/symbolFormat";

const gbpUsd = {
  priceTick: "0.00001",
  priceDecimals: 5,
  quantityStep: "0.01",
  quantityDecimals: 2,
  quoteDecimals: 2,
};

test("order-book quantities are rendered at the symbol lot precision", () => {
  assert.equal(formatSymbolQuantity("3.9699999999999998", gbpUsd), "3.97");
  assert.equal(formatSymbolQuantity("1.00", gbpUsd), "1");
  assert.equal(formatSymbolQuantity("-3.9699999999999998", gbpUsd), "-3.97");
  assert.equal(formatSymbolQuantity("1.234", gbpUsd), "1.23");
});

test("prices use fixed tick precision and exact bucket rounding", () => {
  assert.equal(formatSymbolPrice("1.25", gbpUsd), "1.25000");
  assert.equal(formatSymbolPrice("1.25176", gbpUsd), "1.25176");
  assert.equal(formatSymbolPrice("1.251764", gbpUsd), "1.25176");
  assert.equal(formatSymbolPrice("1.251765", gbpUsd), "1.25177");
  assert.equal(formatSymbolQuote("12.345", gbpUsd), "12.35");
});

test("a symbol without advertised precision keeps readable observed digits", () => {
  assert.equal(formatSymbolPrice("1.25176", {}), "1.25176");
  assert.equal(formatSymbolPrice("1.25", {}), "1.25");
  // A scaled 18-decimal wire mark is capped when no symbol config is present.
  assert.equal(formatSymbolPrice("44636.521133546947385823", {}), "44,636.52113355");
  assert.equal(formatSymbolQuantity("3.9699999999999998", {}), "3.97");
  assert.equal(formatSymbolQuantity("1.234567890123456789", {}), "1.23456789");
});

test("billboard target precision renders BTC mark and index at two decimals", () => {
  const btcDisplay = displayForTarget({
    price_decimals: 2,
    price_tick: "0.01",
    quantity_decimals: 4,
    quantity_step: "0.0001",
    quote_decimals: 6,
  });
  assert.equal(formatSymbolPrice("44636.521133546947385823", btcDisplay), "44,636.52");
  assert.equal(formatSymbolPrice("44635.58891304", btcDisplay), "44,635.59");
  assert.equal(formatSymbolQuantity("0.012345", btcDisplay), "0.0123");
  assert.equal(formatSymbolQuote("1234.5678", btcDisplay), "1,234.5678");
});

test("display precision merges desk config, billboard target and /info in order", () => {
  const display = mergeDisplay(
    { priceDecimals: 2 },
    { priceDecimals: 2, priceTick: "0.01", quantityDecimals: 4, quantityStep: "0.0001" },
    { priceTick: "0.00001", quantityStep: "0.01", quoteDecimals: 6 },
  );
  assert.equal(display.priceTick, "0.01");
  assert.equal(display.priceDecimals, 2);
  assert.equal(display.quantityDecimals, 4);
  assert.equal(display.quantityStep, "0.0001");
  assert.equal(display.quoteDecimals, 6);
  assert.equal(formatSymbolPrice("44636.521133546947385823", display), "44,636.52");
});

test("option chain, ticket and tables use the contract tick and quantity step", () => {
  const display = displayForOptionContract({ priceTick: "0.0001", qtyStep: "1" });
  assert.equal(formatSymbolPrice("1.25", display), "1.2500");
  assert.equal(formatSymbolPrice("1.23456", display), "1.2346");
  assert.equal(formatSymbolQuantity("2", display), "2");
  assert.equal(formatSymbolQuote("12.345", display), "12.35");
});

test("exact decimal sums, midpoints and buckets preserve every digit", () => {
  assert.equal(addDecimalStrings("2.79", "1.18"), "3.97");
  assert.equal(addDecimalStrings("0.1", "0.2"), "0.3");
  assert.equal(addDecimalStrings("1.2300", "-0.23"), "1");
  assert.equal(midDecimalStrings("1.25176", "1.25376"), "1.25276");
  assert.equal(midDecimalStrings("1.25272", "1.25473"), "1.253725");
  assert.equal(floorDecimalToStep("1.25176", "0.0001"), "1.2517");
  assert.equal(roundDecimalToStep("1.25176", "0.0001"), "1.2518");
  assert.equal(roundDecimalToStep("3.9699999999999998", "0.01"), "3.97");
});
