// Per-user history parsing, filtering and CSV tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  filterOrders,
  filterTrades,
  ordersCsv,
  parseOrderRows,
  parseTradeRows,
  tradesCsv,
} from "../src/lib/deskHistory";

test("spot and perp trade rows preserve role, fee, realized PnL and timestamps", () => {
  const spot = parseTradeRows("spot", [
    {
      id: 100,
      tradeId: 100,
      orderId: 7,
      clientOrderId: "cid-1",
      price: "1.25",
      qty: "2",
      quoteQty: "2.5",
      commission: "0.01",
      commissionAsset: "USD",
      time: 1700000000000,
      isBuyer: true,
      isMaker: false,
    },
  ]);
  assert.equal(spot[0].role, "Taker");
  assert.equal(spot[0].side, "BUY");
  assert.equal(spot[0].feeAsset, "USD");

  const perp = parseTradeRows("perpetual", [
    {
      tradeId: 200,
      orderId: 9,
      clientOrderId: "cid-2",
      side: "SELL",
      maker: true,
      price: "45000",
      qty: "0.1",
      quoteQty: "4500",
      realizedPnl: "12.5",
      commission: "0.01",
      commissionAsset: "USDT",
      time: 1700000001000,
      symbol: "BTCUSDT-PERP",
    },
  ]);
  assert.equal(perp[0].role, "Maker");
  assert.equal(perp[0].realizedPnl, "12.5");
  assert.equal(perp[0].side, "SELL");
});

test("trade rows sort by time descending across mixed trade ids", () => {
  const rows = parseTradeRows("spot", [
    { tradeId: 20, orderId: 1, time: 100, isBuyer: true, isMaker: false },
    { tradeId: 5, orderId: 2, time: 300, isBuyer: true, isMaker: false },
    { tradeId: 7, orderId: 4, time: 200, isBuyer: false, isMaker: true },
    { tradeId: 20, orderId: 3, time: 100, isBuyer: true, isMaker: false },
  ]);
  assert.deepEqual(
    rows.map((row) => [row.time, row.tradeId, row.orderId]),
    [
      [300, "5", "2"],
      [200, "7", "4"],
      [100, "20", "3"],
      [100, "20", "1"],
    ],
  );
});

test("filters and CSV export escape commas and quotes", () => {
  const trades = parseTradeRows("perpetual", [
    { tradeId: 1, orderId: 1, side: "BUY", maker: false, price: "100", qty: "1", time: 10, symbol: "BTCUSDT" },
    { tradeId: 2, orderId: 2, side: "SELL", maker: true, price: "101", qty: "1", time: 20, symbol: "BTCUSDT" },
  ]);
  assert.equal(filterTrades(trades, { side: "BUY" }).length, 1);
  assert.equal(filterTrades(trades, { role: "Maker" })[0].tradeId, "2");
  assert.equal(filterTrades(trades, { fromMs: 15 }).length, 1);
  const csv = tradesCsv(trades);
  assert.match(csv, /^time,symbol,tradeId/);
  assert.match(csv, /,Maker,/);

  const orders = parseOrderRows([
    { orderId: 1, clientOrderId: "a,b", symbol: "BTCUSDT", side: "BUY", type: "LIMIT", status: "NEW", price: "100", origQty: "1", executedQty: "0", time: 10 },
    { orderId: 2, clientOrderId: "c\"d", symbol: "BTCUSDT", side: "SELL", type: "LIMIT", status: "FILLED", price: "101", origQty: "1", executedQty: "1", time: 20 },
  ]);
  assert.equal(filterOrders(orders, { status: "filled" }).length, 1);
  assert.equal(filterOrders(orders, { side: "BUY" })[0].orderId, "1");
  assert.match(ordersCsv(orders), /"a,b"/);
  assert.match(ordersCsv(orders), /"c""d"/);
});
