// Binance exchangeInfo discovery tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  catalogFromExchangeInfo,
  deliveryPair,
  deliverySymbolFromTarget,
  infoFromTargets,
  mergeDeliveryTargets,
  optionsTarget,
  perpTarget,
  spotTarget,
} from "../src/lib/catalog";
import type { DeskTarget } from "../src/lib/types";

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
    symbolId: null,
    baseAssetClass: null,
    baseAssetDecimals: null,
    quoteAssetClass: null,
    quoteAssetDecimals: null,
    feeAssetPolicy: null,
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

test("spot market hours are carried from exchangeInfo into targets and feed symbols", () => {
  const marketHours = {
    timezone: "America/New_York",
    weekdays: ["Mon", "Tue", "Wed", "Thu", "Fri"],
    openTime: "09:30",
    closeTime: "16:00",
    holidays: ["2026-12-25"],
    earlyCloses: [{ date: "2026-11-27", closeTime: "13:00" }],
    status: "closed" as const,
    sessionPhase: "before_open",
    nextOpenTs: 1798557000000,
    nextCloseTs: 1798580400000,
  };
  const target = spotTarget({
    symbol: "SPYIUSD",
    targetId: "spyiusd",
    label: "SPYI/USD",
    phase: "closed",
    tradingStatus: "CLOSED",
    marketHours,
  });
  assert.deepEqual(target.marketHours, marketHours);
  assert.equal(target.phase, "closed");
  assert.equal(target.tradingStatus, "CLOSED");
  const catalog = catalogFromExchangeInfo(
    [
      {
        symbol: "SPYIUSD",
        targetId: "spyiusd",
        label: "SPYI/USD",
        phase: "closed",
        tradingStatus: "CLOSED",
        marketHours,
      },
    ],
    [],
    [],
  );
  assert.deepEqual(catalog?.targets[0]?.marketHours, marketHours);
  assert.deepEqual(catalog?.info.symbols[0]?.marketHours, marketHours);
  assert.equal(catalog?.info.symbols[0]?.tradingStatus, "CLOSED");
});

test("options exchangeInfo keeps the contract, feed and lifecycle terms", () => {
  const target = optionsTarget({
    symbol: "QQQ-261225-600-C",
    targetId: "QQQ-261225-600-C",
    side: "CALL",
    strikePrice: "600",
    expiryDate: 1798156800000,
    contractId: 7,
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

test("delivery targets map inverse contract terms into the feed catalog", () => {
  const target: DeskTarget = {
    id: "btcusd-quarter",
    label: "BTC/USD Delivery",
    product: "delivery",
    market_data_symbol: "btcusd-quarter",
    phase: "trading",
    tradingStatus: "TRADING",
    price_decimals: 2,
    price_tick: "0.01",
    quantity_decimals: 0,
    quantity_step: "1",
    quote_decimals: 2,
    delivery_ledger: true,
    delivery_contract: 11,
    delivery_target: 3,
    delivery_expiry_ts: 1798156800000,
    delivery_last_trade_ts: 1798153200000,
    delivery_settlement_ts: 1798156860000,
    delivery_contract_type: "CURRENT_QUARTER",
    delivery_display_alias: "BTCUSD_QUARTER",
    delivery_multiplier: "100",
  };
  assert.deepEqual(deliveryPair(target), { base: "BTC", quote: "USD" });
  const info = deliverySymbolFromTarget(target);
  assert.equal(info.symbol, "btcusd-quarter");
  assert.equal(info.targetId, "btcusd-quarter");
  assert.equal(info.product, "delivery");
  assert.equal(info.apiSymbol, "BTCUSD_QUARTER");
  assert.equal(info.contractId, 11);
  assert.equal(info.base_asset, "BTC");
  assert.equal(info.quote_asset, "USD");
  assert.equal(info.priceTick, "0.01");
  assert.equal(info.quantityStep, "1");
  assert.equal(info.expiryDate, 1798156800000);
  assert.equal(info.lastTradeTs, 1798153200000);
  assert.equal(info.settlementTs, 1798156860000);
  assert.equal(info.multiplier, "100");
  assert.equal(info.contractType, "CURRENT_QUARTER");
  assert.equal(info.displayAlias, "BTCUSD_QUARTER");
  assert.equal(info.tradingStatus, "TRADING");
});

test("delivery pair falls back to the first id/alias token", () => {
  assert.deepEqual(
    deliveryPair({ id: "ethusd-next", label: undefined, delivery_display_alias: "ETHUSD_QUARTER" }),
    { base: "ETH", quote: "USD" },
  );
  assert.deepEqual(
    deliveryPair({ id: "btc-usd-q", label: "BTC/USD", delivery_display_alias: null }),
    { base: "BTC", quote: "USD" },
  );
});

test("the merged catalog appends delivery targets/symbols from backends", () => {
  const base = catalogFromExchangeInfo(
    [{ symbol: "GBPUSD", targetId: "gbpusd", label: "GBP/USD" }],
    [{ symbol: "BTCUSDT-PERP", targetId: "btcusdt-perp" }],
    [],
  );
  assert.ok(base);
  const delivery: DeskTarget = {
    id: "ethusd-delivery",
    label: "ETH/USD Delivery",
    product: "delivery",
    phase: "trading",
    delivery_contract: 7,
    delivery_expiry_ts: 1798156800000,
    delivery_multiplier: "10",
  };
  const merged = mergeDeliveryTargets(base, [
    { id: "gbpusd", product: "spot" },
    delivery,
  ]);
  assert.deepEqual(
    merged.targets.map((target) => target.id),
    ["gbpusd", "btcusdt-perp", "ethusd-delivery"],
  );
  assert.equal(merged.info.symbols.some((entry) => entry.symbol === "ethusd-delivery"), true);
  assert.equal(merged.info.symbols.some((entry) => entry.symbol === "gbpusd"), true);
  // Fallback catalog alone still maps delivery terms.
  const fallback = infoFromTargets([delivery]).symbols[0];
  assert.equal(fallback.base_asset, "ETH");
  assert.equal(fallback.quote_asset, "USD");
  assert.equal(fallback.expiryDate, 1798156800000);
});
