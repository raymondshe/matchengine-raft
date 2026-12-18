// Binance exchangeInfo discovery tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  catalogFromExchangeInfo,
  optionsTarget,
  perpTarget,
  spotTarget,
} from "../src/lib/catalog";

test("spot and perp symbols use the BFF target id and feed name", () => {
  assert.deepEqual(spotTarget({ symbol: "GBPUSD", targetId: "gbpusd", label: "GBP/USD" }), {
    id: "gbpusd",
    label: "GBP/USD",
    product: "spot",
    phase: "trading",
    chain_revision: 0,
    group: "",
    market_data: true,
    market_data_symbol: "gbpusd",
    price_decimals: null,
    price_tick: null,
    quantity_decimals: null,
    quantity_step: null,
    quote_decimals: null,
  });
  const perp = perpTarget({
    symbol: "BTCUSDT-PERP",
    targetId: "btcusdt-perp",
    phase: "trading",
    marketDataSymbol: "btcusdt-perp",
    priceDecimals: 2,
    priceTick: "0.01",
    quantityDecimals: 4,
    quantityStep: "0.0001",
    quoteDecimals: 6,
  });
  assert.equal(perp.id, "btcusdt-perp");
  assert.equal(perp.product, "perpetual");
  assert.equal(perp.phase, "trading");
  assert.equal(perp.price_decimals, 2);
  assert.equal(perp.price_tick, "0.01");
  assert.equal(perp.quantity_decimals, 4);
  assert.equal(perp.quantity_step, "0.0001");
  assert.equal(perp.quote_decimals, 6);
});

test("spot fallback derives the lowercase target from the Binance symbol", () => {
  const target = spotTarget({ symbol: "EURUSD" });
  assert.equal(target.id, "eurusd");
  assert.equal(target.market_data_symbol, "eurusd");
});

test("options exchangeInfo keeps the contract, feed and lifecycle terms", () => {
  const target = optionsTarget({
    symbol: "QQQ-261225-600-C",
    targetId: "QQQ-261225-600-C",
    side: "CALL",
    strikePrice: "600",
    expiryDate: 1798156800000,
    contractId: 7,
    optionsTarget: 7,
    pricer: true,
    underlyingCode: "QQQ",
    phase: "trading",
    chainRevision: 4,
    group: "QQQ-261225",
    marketDataSymbol: "qqq-600c",
  });
  assert.ok(target);
  assert.equal(target?.options_contract, 7);
  assert.equal(target?.options_symbol, "QQQ-261225-600-C");
  assert.equal(target?.options_right, "call");
  assert.equal(target?.options_expiry_ts, 1798156800000);
  assert.equal(target?.options_strike, "600");
  assert.equal(target?.options_pricer, true);
  assert.equal(target?.market_data_symbol, "qqq-600c");
  assert.equal(target?.chain_revision, 4);
  assert.equal(target?.group, "QQQ-261225");
});

test("options exchangeInfo preserves tradingStatus and lifecycle timestamps", () => {
  const target = optionsTarget({
    symbol: "QQQ-261217-585-C",
    targetId: "qqq-261217-585-c",
    side: "CALL",
    strikePrice: "585",
    expiryDate: 1797627600000,
    lastTradeTs: 1797627600000,
    settlementTs: 1797627660000,
    cutoffTime: 1797627300000,
    contractId: 685217280,
    optionsTarget: 685217280,
    pricer: true,
    underlyingCode: "QQQ",
    phase: "ready",
    status: "PENDING",
    tradingStatus: "HALTED",
    chainRevision: 47,
    group: "QQQ-261217",
    marketDataSymbol: "qqq-261217-585-c",
  });
  assert.ok(target);
  assert.equal(target?.tradingStatus, "HALTED");
  assert.equal(target?.status, "PENDING");
  assert.equal(target?.lastTradeTs, 1797627600000);
  assert.equal(target?.settlementTs, 1797627660000);
  assert.equal(target?.cutoffTime, 1797627300000);
  assert.equal(target?.phase, "ready");
});

test("an option without contract terms is not a tradeable target", () => {
  assert.equal(
    optionsTarget({
      symbol: "QQQ-261225-600-C",
      side: "CALL",
      strikePrice: "600",
      expiryDate: 1798156800000,
      marketDataSymbol: "qqq-600c",
    }),
    null,
  );
});

test("the merged catalog lists spot, perp and options in product order", () => {
  const catalog = catalogFromExchangeInfo(
    [{ symbol: "GBPUSD", targetId: "gbpusd" }],
    [{ symbol: "BTCUSDT-PERP", targetId: "btcusdt-perp" }],
    [
      {
        symbol: "QQQ-261225-600-C",
        side: "CALL",
        strikePrice: "600",
        expiryDate: 1798156800000,
        contractId: 7,
        marketDataSymbol: "qqq-600c",
      },
    ],
  );
  assert.ok(catalog);
  assert.deepEqual(
    catalog?.targets.map((target) => target.id),
    ["gbpusd", "btcusdt-perp", "QQQ-261225-600-C"],
  );
});

test("the merged catalog rejects an option without the feed mapping", () => {
  const catalog = catalogFromExchangeInfo(
    [{ symbol: "GBPUSD", targetId: "gbpusd" }],
    [],
    [
      {
        symbol: "QQQ-261225-600-C",
        side: "CALL",
        strikePrice: "600",
        expiryDate: 1798156800000,
        contractId: 7,
      },
    ],
  );
  assert.equal(catalog, null);
});


test("exchangeInfo symbol metadata becomes the feed catalog without /md/info", () => {
  const catalog = catalogFromExchangeInfo(
    [
      {
        symbol: "GBPUSD",
        targetId: "gbpusd",
        label: "GBP/USD",
        marketDataSymbol: "gbpusd",
        baseAsset: "GBP",
        quoteAsset: "USD",
        priceDecimals: 5,
        priceTick: "0.00001",
      },
    ],
    [],
    [],
  );
  assert.ok(catalog);
  const info = catalog?.info.symbols.find((entry) => entry.symbol === "gbpusd");
  assert.equal(info?.apiSymbol, "GBPUSD");
  assert.equal(info?.base_asset, "GBP");
  assert.equal(info?.quote_asset, "USD");
  assert.equal(info?.price_decimals, 5);
  assert.equal(info?.price_tick, "0.00001");
  assert.equal(catalog?.info.streams.length, 0);
});
