// User-scoped desk snapshot and terminal transport regression tests.

import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import {
  projectionsFromOpenOrders,
  splitDeskOrderProjections,
  stateFromProjections,
} from "../src/lib/deskSnapshot";
import { deliveryTargetFromContract, mergeDeliveryContracts } from "../src/lib/catalog";
import type { DeskOrderProjection, SymbolConfig } from "../src/lib/types";

const config: SymbolConfig = {
  symbol_id: 1,
  base_asset: { code: "BTC", class: "crypto", decimals: 8 },
  quote_asset: { code: "USDT", class: "stablecoin", decimals: 6 },
  price_decimals: 2,
  price_tick: "0.01",
  base_lot: "0.0001",
  fee_asset_policy: "quote",
};

function projection(
  sequence: number,
  parked = false,
): DeskOrderProjection {
  return {
    order: {
      sequence,
      side: "Buy",
      price: "100",
      volume: "1",
      live: "Limit",
      tif: "GTC",
      post_only: false,
      display_volume: "0",
      hidden_volume: "0",
      stop_price: parked ? "90" : "0",
    },
    economics: null,
    parked,
  };
}

test("openOrders desk rows split resting orders and parked stops", () => {
  const rows = projectionsFromOpenOrders([
    { desk: projection(2) },
    { desk: projection(1, true) },
    { desk: null },
  ]);
  const split = splitDeskOrderProjections(rows);
  assert.deepEqual(split.orders.map((entry) => entry.order.sequence), [2]);
  assert.deepEqual(split.stops.map((entry) => entry.order.sequence), [1]);
});

test("stream snapshot builds the user-scoped desk state without internals", () => {
  const built = stateFromProjections({
    product: "perpetual",
    config,
    lastTradePrice: "101",
    orders: [projection(9), projection(8, true)],
    perp: {
      instrument: 1,
      account: { available: "10", held: "2" },
      positions: [],
      conditionals: [],
      transfers: [],
      seq: 42,
    },
    stateVersion: { log_index: 7, ordinal: 0 },
  });
  assert.equal(built.state.orders.items.length, 1);
  assert.equal(built.state.stops.items.length, 1);
  assert.equal(built.state.ledgerSeq, 42);
  assert.deepEqual(built.state.stateVersion, { log_index: 7, ordinal: 0 });
  assert.equal(built.state.book.last_trade_price, "101");
  assert.equal("node" in built.state, false);
  assert.equal("backends" in built.state, false);
  assert.equal("freeze" in built.state, false);
});

test("delivery contracts supply the public target catalog and symbol metadata", () => {
  const target = deliveryTargetFromContract({
    symbol: "BTCUSD-270326",
    id: "btcusd-270326",
    targetId: "btcusd-270326",
    label: "BTC/USD Next Quarter",
    contractId: 2,
    phase: "trading",
    tradingStatus: "TRADING",
    expiryTs: 1806048000000,
    lastTradeTs: 1806048000000,
    settlementTs: 1806048005000,
    cutoffTime: 1806047400000,
    contractType: "nextQuarter",
    displayAlias: "BTCUSD_NEXT_QUARTER",
    multiplier: "100",
    priceTick: "0.1",
    qtyStep: "1",
    priceDecimals: 1,
    quantityDecimals: 0,
    quoteDecimals: 2,
    baseAsset: "BTC",
    quoteAsset: "USD",
    baseAssetPrecision: 8,
    quoteAssetPrecision: 2,
    baseAssetClass: "crypto",
    quoteAssetClass: "fiat",
    feeAssetPolicy: "quote",
    symbolId: 102,
  });
  assert.ok(target);
  const merged = mergeDeliveryContracts(
    { targets: [], info: { symbols: [], fast_only: false, streams: [] } },
    [
      {
        symbol: "BTCUSD-270326",
        targetId: "btcusd-270326",
        contractId: 2,
        phase: "trading",
        tradingStatus: "TRADING",
        expiryTs: 1806048000000,
        priceTick: "0.1",
        qtyStep: "1",
        priceDecimals: 1,
        quantityDecimals: 0,
        quoteDecimals: 2,
        baseAsset: "BTC",
        quoteAsset: "USD",
        baseAssetPrecision: 8,
        quoteAssetPrecision: 2,
        baseAssetClass: "crypto",
        quoteAssetClass: "fiat",
        feeAssetPolicy: "quote",
      },
    ],
  );
  const symbol = merged.info.symbols[0];
  assert.equal(symbol.base_asset, "BTC");
  assert.equal(symbol.quote_asset, "USD");
  assert.equal(symbol.feeAssetPolicy, "quote");
  assert.equal(symbol.baseAssetDecimals, 8);
  assert.equal(symbol.quoteAssetDecimals, 2);
  assert.equal(symbol.priceTick, "0.1");
});

test("terminal source uses user-scoped websocket/order APIs, never state or backends", () => {
  const cwd = process.cwd();
  const root = existsSync(join(cwd, "src/hooks/useDesk.ts"))
    ? cwd
    : join(cwd, "trading_terminal");
  const sweep = [
    "src/hooks/useDesk.ts",
    "src/hooks/useWallet.ts",
    "src/hooks/usePrivateFeed.ts",
    "src/lib/desk.ts",
    "src/lib/catalog.ts",
    "src/lib/stateFreshness.ts",
  ]
    .map((path) => readFileSync(join(root, path), "utf8"))
    .join("\n");
  assert.equal(/\/api\/v1\/state|scheduleOrderRefresh/.test(sweep), false);
  assert.equal(/getState\(|\/api\/v1\/backends/.test(sweep), false);
  const desk = readFileSync(join(root, "src/hooks/useDesk.ts"), "utf8");
  assert.match(desk, /onSnapshot:\s*applyStreamSnapshot/);
  assert.match(desk, /desk\.getOpenOrders/);
  assert.equal(/setInterval\(/.test(desk), false);
});
test("trimmed private-event resync refreshes PostgreSQL-backed history instead of waiting", () => {
  const cwd = process.cwd();
  const root = existsSync(join(cwd, "src/hooks/usePrivateFeed.ts"))
    ? cwd
    : join(cwd, "trading_terminal");
  const read = (path: string) => readFileSync(join(root, path), "utf8");
  const feed = read("src/hooks/usePrivateFeed.ts");
  assert.equal(/Event history trimmed|setWarning\([^\n]*waiting for new events/.test(feed), false);
  assert.match(feed, /setHistoryVersion\(\(value\) => value \+ 1\)/);
  assert.match(read("src/hooks/useDesk.ts"), /privateFeed\.historyVersion/);
  const panel = read("src/components/DeskHistoryPanel.tsx");
  assert.match(panel, /\[scope, tab, load, historyVersion\]/);
  assert.match(panel, /PostgreSQL history/);
  const orders = read("src/components/OrdersPanel.tsx");
  assert.match(orders, /historyVersion=\{desk\.historyVersion\}/);
  assert.equal(/lastOrderReport|setTimeout\(/.test(orders), false);
});
test("history tables size to all ten columns and scroll inside the orders panel", () => {
  const cwd = process.cwd();
  const root = existsSync(join(cwd, "src/hooks/useDesk.ts"))
    ? cwd
    : join(cwd, "trading_terminal");
  const css = readFileSync(join(root, "src/styles.css"), "utf8");
  assert.match(
    css,
    /\.orders-panel \.data-table\.history-table\s*\{\s*table-layout:\s*auto;\s*width:\s*max-content;\s*min-width:\s*100%;\s*\}/,
  );
  assert.match(css, /\.orders-panel \.history-table th:nth-child\(n\)\s*\{\s*width:\s*auto;\s*\}/);
  const desk = readFileSync(join(root, "src/components/DeskHistoryPanel.tsx"), "utf8");
  assert.match(desk, /<th className="num">Quote<\/th>/);
  assert.match(desk, /<th className="num">Fee<\/th>/);
  assert.match(desk, /<th className="num">Realized PnL<\/th>/);
  assert.match(desk, /<th>Order<\/th>/);
});
