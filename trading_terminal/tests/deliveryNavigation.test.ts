// Delivery workspace default-selection regression tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  infoFromTargets,
  isActiveDeliveryTarget,
  orderDeliverySymbols,
  preferredDeliverySymbol,
  preferredDeliveryTarget,
  seedMarketSymbol,
  targetForFeedSymbol,
} from "../src/lib/catalog";
import type { DeskBackends, DeskTarget } from "../src/lib/types";

// 2026-12-25 01:00 UTC: after the current-quarter cutoff/expiry and months
// before the next-quarter contract's milestones.
const NOW = 1798189200000;

function deliveryTarget(id: string, overrides: Partial<DeskTarget> = {}): DeskTarget {
  return {
    id,
    label: `${id} Delivery`,
    product: "delivery",
    phase: "trading",
    tradingStatus: "TRADING",
    market_data_symbol: id,
    delivery_contract: 1,
    cutoffTime: 1806047400000,
    delivery_expiry_ts: 1806048000000,
    delivery_last_trade_ts: 1806047400000,
    delivery_settlement_ts: 1806048005000,
    ...overrides,
  };
}

function mixedBackends(): DeskBackends {
  return {
    targets: [
      {
        id: "gbpusd",
        label: "GBP/USD",
        product: "spot",
        phase: "trading",
        market_data_symbol: "gbpusd",
      },
      deliveryTarget("btcusd-261225", {
        label: "BTC/USD Current Quarter",
        tradingStatus: "EXPIRED",
        delivery_contract: 1,
        delivery_display_alias: "BTCUSD_QUARTER",
        cutoffTime: 1798185000000,
        delivery_expiry_ts: 1798185600000,
        delivery_last_trade_ts: 1798185600000,
        delivery_settlement_ts: 1798185605000,
      }),
      deliveryTarget("btcusd-270326", {
        label: "BTC/USD Next Quarter",
        delivery_contract: 2,
        delivery_display_alias: "BTCUSD_NEXT_QUARTER",
      }),
      deliveryTarget("ethusd-261225", {
        label: "ETH/USD Current Quarter",
        tradingStatus: "EXPIRED",
        delivery_contract: 3,
        delivery_display_alias: "ETHUSD_QUARTER",
        cutoffTime: 1798185000000,
        delivery_expiry_ts: 1798185600000,
        delivery_last_trade_ts: 1798185600000,
        delivery_settlement_ts: 1798185605000,
      }),
      deliveryTarget("ethusd-270326", {
        label: "ETH/USD Next Quarter",
        delivery_contract: 4,
        delivery_display_alias: "ETHUSD_NEXT_QUARTER",
      }),
    ],
  };
}

test("opening ?view=delivery selects the active contract over expired catalog entries", () => {
  const backends = mixedBackends();
  const info = infoFromTargets(backends.targets);

  assert.equal(
    seedMarketSymbol(backends, info, null, "?view=delivery", NOW),
    "btcusd-270326",
  );
  // A persisted expired contract from a prior broken build must not win either.
  assert.equal(
    seedMarketSymbol(backends, info, "btcusd-261225", "?view=delivery", NOW),
    "btcusd-270326",
  );
  assert.equal(
    seedMarketSymbol(backends, info, "btcusd-270326", "?view=delivery", NOW),
    "btcusd-270326",
  );
});

test("delivery navigation prefers active targets and orders them first in the picker", () => {
  const backends = mixedBackends();
  const targets = backends.targets;
  const info = infoFromTargets(targets);
  const targetOf = (symbol: string) => targetForFeedSymbol(targets, symbol);

  assert.equal(preferredDeliveryTarget(targets, NOW)?.id, "btcusd-270326");
  assert.equal(
    preferredDeliverySymbol(info.symbols, targetOf, NOW)?.symbol,
    "btcusd-270326",
  );
  assert.deepEqual(
    orderDeliverySymbols(info.symbols, targetOf, NOW).map((entry) => entry.symbol),
    ["btcusd-270326", "ethusd-270326", "btcusd-261225", "ethusd-261225"],
  );
});

test("delivery selection falls back to catalog order when none are active", () => {
  const backends: DeskBackends = {
    targets: mixedBackends().targets.filter((target) =>
      ["btcusd-261225", "ethusd-261225"].includes(target.id),
    ),
  };
  const info = infoFromTargets(backends.targets);

  assert.equal(
    seedMarketSymbol(backends, info, null, "?view=delivery", NOW),
    "btcusd-261225",
  );
  assert.equal(preferredDeliveryTarget(backends.targets, NOW)?.id, "btcusd-261225");
});

test("delivery activity requires TRADING status and a future cutoff/expiry", () => {
  assert.equal(isActiveDeliveryTarget(deliveryTarget("active"), NOW), true);
  assert.equal(
    isActiveDeliveryTarget(
      deliveryTarget("expired-status", { tradingStatus: "EXPIRED" }),
      NOW,
    ),
    false,
  );
  assert.equal(
    isActiveDeliveryTarget(
      deliveryTarget("past-cutoff", { cutoffTime: NOW }),
      NOW,
    ),
    false,
  );
  assert.equal(
    isActiveDeliveryTarget(
      deliveryTarget("past-expiry", { delivery_expiry_ts: NOW - 1 }),
      NOW,
    ),
    false,
  );
  assert.equal(
    isActiveDeliveryTarget(
      deliveryTarget("closed-phase", { phase: "close_only" }),
      NOW,
    ),
    false,
  );
});
