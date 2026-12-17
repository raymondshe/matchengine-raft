// Normalized desk private-stream patch tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  normalizeOrderReport,
  patchDeskAccountState,
  patchDeskConditionals,
  patchDeskPositions,
  patchDeskStateOrder,
} from "../src/lib/deskPatch";
import { subtractAmounts } from "../src/lib/format";
import type {
  DeskConditionalOrder,
  DeskOrderEntry,
  DeskOrderReport,
  DeskState,
} from "../src/lib/types";

function entry(sequence: number, price = "100", volume = "1"): DeskOrderEntry {
  return {
    order: {
      sequence,
      side: "Buy",
      price,
      volume,
      live: "Limit",
      tif: "GTC",
      post_only: false,
      display_volume: "0",
      hidden_volume: "0",
      stop_price: "0",
    },
    economics: null,
  };
}

function state(orders: DeskOrderEntry[]): DeskState {
  return {
    node: {
      id: 1,
      http_addr: "http://127.0.0.1:21001",
      healthy: true,
      ready: true,
      is_leader: true,
      leader_id: 1,
      leader_addr: "http://127.0.0.1:21001",
      raft_state: "Leader",
      term: 1,
    },
    symbol: {
      config: {
        symbol_id: 1,
        base_asset: { code: "BTC", class: "crypto", decimals: 8 },
        quote_asset: { code: "USDT", class: "stablecoin", decimals: 2 },
        price_decimals: 2,
        price_tick: "0.01",
        base_lot: "0.0001",
        fee_asset_policy: "received",
      },
      locked: true,
    },
    book: {
      sequence: 10,
      spread: null,
      last_trade_price: null,
      depth: { bids: [], asks: [] },
    },
    orders: { items: orders, total: orders.length },
    stops: { items: [] },
    freeze: null,
  };
}

function report(overrides: Partial<DeskOrderReport> = {}): DeskOrderReport {
  return {
    e: "executionReport",
    E: 1,
    s: "BTCUSDT",
    c: "client-1",
    S: "BUY",
    o: "LIMIT",
    f: "GTC",
    q: "1",
    p: "100",
    x: "TRADE",
    X: "PARTIALLY_FILLED",
    i: 1,
    l: "0",
    z: "0",
    L: "100",
    n: "0",
    N: "",
    t: 1,
    O: 1,
    Z: "0",
    Q: "0",
    m: false,
    R: false,
    ...overrides,
  };
}

test("normalized fill and cancel reports patch orders without a state snapshot", () => {
  const initial = state([entry(992, "47774.13", "0.0032")]);
  const partial = patchDeskStateOrder(
    initial,
    report({
      i: 992,
      p: "47774.13",
      l: "0.001",
      q: "0.0032",
      z: "0.001",
    }),
  );
  assert.equal(partial.orders.items.length, 1);
  assert.equal(partial.orders.items[0].order.volume, "0.0022");
  assert.equal(partial.orders.total, 1);

  const cancelled = patchDeskStateOrder(
    partial,
    report({ i: 992, x: "CANCELED", X: "CANCELED", l: "0" }),
  );
  assert.equal(cancelled.orders.items.length, 0);
  assert.equal(cancelled.orders.total, 0);
});

test("reprice amend replaces the old sequence and a new rest upserts", () => {
  const initial = state([entry(10, "100", "2")]);
  const amended = patchDeskStateOrder(
    initial,
    report({
      i: 11,
      prev: 10,
      p: "101",
      q: "2.5",
      remaining: "2.5",
      x: "AMENDMENT",
      X: "NEW",
      l: "0",
    }),
  );
  assert.equal(amended.orders.items.length, 1);
  assert.equal(amended.orders.items[0].order.sequence, 11);
  assert.equal(amended.orders.items[0].order.price, "101");
  assert.equal(amended.orders.items[0].order.volume, "2.5");
  assert.equal(amended.orders.total, 1);

  const rested = patchDeskStateOrder(
    amended,
    report({
      i: 12,
      p: "99",
      q: "3",
      x: "NEW",
      X: "NEW",
      l: "0",
    }),
  );
  assert.equal(rested.orders.items.length, 2);
  assert.equal(rested.orders.total, 2);
  assert.equal(rested.orders.items[0].order.sequence, 12);
  assert.equal(rested.orders.items[0].order.volume, "3");
});

test("a fully filled IOC that never rested does not add an order row", () => {
  const initial = state([]);
  const filled = patchDeskStateOrder(
    initial,
    report({ i: 77, x: "TRADE", X: "FILLED", l: "1", z: "1" }),
  );
  assert.equal(filled.orders.items.length, 0);
  assert.equal(filled.orders.total, 0);
});

test("a rejected amend or cancel report keeps the resting order", () => {
  const initial = state([entry(10, "100", "2")]);
  const rejected = patchDeskStateOrder(
    initial,
    report({ i: 10, x: "REJECTED", X: "REJECTED", l: "0" }),
  );
  assert.equal(rejected, initial);
  assert.equal(rejected.orders.items.length, 1);
  assert.equal(rejected.orders.items[0].order.sequence, 10);
});

test("exact decimal subtraction preserves 18-scale quantities", () => {
  assert.equal(subtractAmounts("0.0032", "0.001"), "0.0022");
  assert.equal(subtractAmounts("1.234567890123456789", "0.000000000000000001"), "1.234567890123456788");
  assert.equal(subtractAmounts("0.001", "0.002"), "0");
});


test("ACCOUNT_UPDATE keeps the existing position mark instead of nulling it", () => {
  const mark = { index: "100", mark: "101", timestamp_ms: 1 };
  const current = [
    {
      position: {
        user: 7,
        instrument: 1,
        size: "1",
        entry_price: "100",
        margin: "10",
        realized_pnl: "0",
        funding_index: "0",
        liquidation_price: "90",
        state: "open",
        opened_seq: 1,
        updated_seq: 1,
      },
      mark,
    },
  ];
  const patched = patchDeskPositions(
    current,
    [{ s: "BTCUSDT-PERP", pa: "2", ep: "100", iw: "20", i: 1 }],
    null,
    1,
    7,
  );
  assert.equal(patched?.[0].mark?.mark, "101");
  assert.equal(patched?.[0].position.size, "2");
});


test("perp ORDER_TRADE_UPDATE nested body is flattened for patching and notifications", () => {
  const nested = normalizeOrderReport({
    e: "ORDER_TRADE_UPDATE",
    E: 99,
    s: "BTCUSDT",
    o: {
      s: "BTCUSDT",
      c: "client-9",
      S: "BUY",
      o: "LIMIT",
      f: "GTC",
      q: "0.1",
      p: "45000",
      x: "CANCELED",
      X: "CANCELED",
      r: "target_closed",
      i: 77,
      l: "0",
      z: "0",
      L: "0",
      n: "0",
      N: "USDT",
      t: 1,
      T: 99,
      O: 90,
      Z: "0",
      Q: "0",
      m: false,
      R: false,
    },
  });
  assert.equal(nested.e, "ORDER_TRADE_UPDATE");
  assert.equal(nested.i, 77);
  assert.equal(nested.x, "CANCELED");
  assert.equal(nested.r, "target_closed");
  const initial = state([entry(77, "45000", "0.1")]);
  const patched = patchDeskStateOrder(initial, nested);
  assert.equal(patched.orders.items.length, 0);
});


test("pushed ACCOUNT_UPDATE patches perp account, positions and risk fields", () => {
  const mark = { index: "100", mark: "102", timestamp_ms: 5 };
  const initial = state([]);
  initial.perp = {
    instrument: 1,
    account: { available: "100", held: "10" },
    positions: [],
    mark,
    risk: null,
    account_risk: null,
  };
  const next = patchDeskAccountState(
    initial,
    initial.perp.positions ?? null,
    {
      e: "ACCOUNT_UPDATE",
      E: 5,
      a: {
        P: [{ s: "BTCUSDT-PERP", pa: "2", ep: "100", iw: "20", i: 1 }],
      },
      acct: { available: "90", held: "30" },
      mark: { index: "100", mark: "101", timestamp_ms: 6 },
      instrument_risk: {
        instrument: 1,
        open_interest: "2",
        positions: 1,
        seq: 9,
      },
      account_risk: {
        user: 7,
        instrument: 1,
        size: "2",
        entry_price: "100",
        margin: "20",
        mark: "101",
        equity: "112",
        unrealized_pnl: "2",
        maintenance_margin: "5",
        health: "22.4",
        liquidation_price: "90",
        adl_rank: "0.5",
      },
    },
    7,
  );
  assert.equal(next.state.perp?.account?.available, "90");
  assert.equal(next.state.perp?.account?.held, "30");
  assert.equal(next.positions?.[0].position.size, "2");
  assert.equal(next.state.perp?.mark?.mark, "101");
  assert.equal(next.state.perp?.risk?.open_interest, "2");
  assert.equal(next.state.perp?.account_risk?.equity, "112");
});

test("triggered conditional is marked from the generated order client key", () => {
  const pending: DeskConditionalOrder = {
    id: "c-1",
    client_key: "ck-1",
    user: 7,
    instrument: 1,
    side: "buy",
    price: "100",
    volume: "1",
    leverage: 1,
    reduce_only: true,
    trigger_kind: "take_profit",
    trigger_price: "105",
    trigger_source: "mark",
    state: "pending",
    decision_id: null,
    created_seq: 1,
    updated_seq: 1,
  };
  const patched = patchDeskConditionals([pending], {
    c: "ck-1",
    x: "NEW",
  });
  assert.equal(patched[0].state, "triggered");
  assert.equal(
    patchDeskConditionals(patched, { c: "other", x: "NEW" }),
    patched,
  );
});
