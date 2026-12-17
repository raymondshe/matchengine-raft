// Perp TP/SL helper tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { tpSlPrice } from "../src/lib/positionTpsl";
import type { DeskPerpPosition } from "../src/lib/types";

function position(size: string, entry: string, margin: string): DeskPerpPosition {
  return {
    position: {
      user: 1,
      instrument: 1,
      size,
      entry_price: entry,
      margin,
      realized_pnl: "0",
      funding_index: "0",
      liquidation_price: "0",
      state: "open",
      opened_seq: 1,
      updated_seq: 1,
    },
    mark: { index: entry, mark: entry, timestamp_ms: 1 },
  };
}

test("long TP/SL percent move prices are above/below entry", () => {
  const entry = position("1", "100", "10");
  assert.equal(tpSlPrice(entry, "take_profit", "move", 2, "0.01"), "102");
  assert.equal(tpSlPrice(entry, "stop_loss", "move", 2, "0.01"), "98");
});

test("short TP/SL and ROE helpers compute the right direction", () => {
  const entry = position("-2", "100", "20");
  assert.equal(tpSlPrice(entry, "take_profit", "move", 5, "0.01"), "95");
  assert.equal(tpSlPrice(entry, "stop_loss", "move", 5, "0.01"), "105");
  // 10% ROE on 20 margin = +2 PnL / 2 size = 1 price move.
  assert.equal(tpSlPrice(entry, "take_profit", "roe", 10, "0.01"), "99");
  assert.equal(tpSlPrice(entry, "stop_loss", "roe", 10, "0.01"), "101");
});
