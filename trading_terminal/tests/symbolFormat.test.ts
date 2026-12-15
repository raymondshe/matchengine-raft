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
  formatSymbolPrice,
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

test("a symbol without advertised precision keeps the observed digits", () => {
  assert.equal(formatSymbolPrice("1.25176", {}), "1.25176");
  assert.equal(formatSymbolPrice("1.25", {}), "1.25");
  assert.equal(formatSymbolQuantity("3.9699999999999998", {}), "3.97");
  assert.equal(formatSymbolQuantity("1.234567890123456789", {}), "1.23456789");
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
