// Client-side spot freeze estimate tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  derivativeMetaFromEconomics,
  estimateDeliveryEconomics,
  estimateDerivativeEconomics,
  estimatePerpEconomics,
  estimateSpotFreeze,
  findDerivativeMeta,
} from "../src/lib/deskFreeze";
import type { DeskOrderEntry, SymbolConfig } from "../src/lib/types";

function order(
  side: "Buy" | "Sell",
  price: string,
  volume: string,
  overrides: Partial<DeskOrderEntry["order"]> = {},
): DeskOrderEntry["order"] {
  return {
    sequence: 1,
    side,
    price,
    volume,
    live: "Limit",
    tif: "GTC",
    post_only: false,
    display_volume: "0",
    hidden_volume: "0",
    stop_price: "0",
    volume_unit: "base",
    maker_fee_rate: "0",
    taker_fee_rate: "0",
    ...overrides,
  };
}

function config(
  policy: "received" | "quote" | "base",
  overrides: Partial<SymbolConfig> = {},
): SymbolConfig {
  return {
    symbol_id: 1,
    base_asset: { code: "GBP", class: "fiat", decimals: 2 },
    quote_asset: { code: "USD", class: "fiat", decimals: 2 },
    price_decimals: 5,
    price_tick: "0.00001",
    base_lot: "0.01",
    fee_asset_policy: policy,
    ...overrides,
  };
}

test("received spot freeze rounds quote buys up and base sells to asset precision", () => {
  const gbp = config("received");
  const buy = estimateSpotFreeze(order("Buy", "1.24778", "1.91"), gbp);
  assert.ok(buy);
  assert.equal(buy.asset, "USD");
  assert.equal(buy.amount, "2.39");
  assert.equal(buy.basis, "quote_notional");
  assert.equal(buy.role, "maker");
  assert.equal(buy.reference_price, "1.24778");

  const sell = estimateSpotFreeze(order("Sell", "1.25268", "2.93"), gbp);
  assert.ok(sell);
  assert.equal(sell.asset, "GBP");
  assert.equal(sell.amount, "2.93");
  assert.equal(sell.basis, "base_principal");
});

test("received spot freeze includes iceberg hidden reserve and taker-only roles", () => {
  const gbp = config("received");
  const iceberg = estimateSpotFreeze(
    order("Sell", "100", "10", { hidden_volume: "5" }),
    gbp,
  );
  assert.equal(iceberg?.amount, "15");
  const taker = estimateSpotFreeze(
    order("Buy", "100", "1", { tif: "IOC", taker_fee_rate: "0.002" }),
    gbp,
  );
  assert.equal(taker?.role, "taker");
  assert.equal(taker?.amount, "100");
  assert.equal(taker?.fee_rate, "0.002");
});

test("quote and base fee policies mirror the BFF freeze rules", () => {
  const quote = config("quote", {
    base_asset: { code: "BTC", class: "crypto", decimals: 8 },
    quote_asset: { code: "USDT", class: "stablecoin", decimals: 2 },
    base_lot: "0.0001",
  });
  const quoteBuy = estimateSpotFreeze(
    order("Buy", "100", "10", { hidden_volume: "5", maker_fee_rate: "0.001" }),
    quote,
  );
  assert.equal(quoteBuy?.amount, "1501.5");
  assert.equal(quoteBuy?.basis, "quote_notional_plus_fee");
  // Without fee metadata a new private quote-policy row waits for a REST snapshot.
  assert.equal(
    estimateSpotFreeze(order("Buy", "100", "10", { maker_fee_rate: undefined }), quote),
    null,
  );
  const quoteSell = estimateSpotFreeze(order("Sell", "100", "10"), quote);
  assert.equal(quoteSell?.amount, "10");
  assert.equal(quoteSell?.asset, "BTC");
  const rebate = estimateSpotFreeze(
    order("Buy", "100", "1", { maker_fee_rate: "-0.0001" }),
    quote,
  );
  assert.equal(rebate?.amount, "100");
  assert.equal(rebate?.fee_rate, "0");

  const base = config("base", {
    base_asset: { code: "BTC", class: "crypto", decimals: 8 },
    quote_asset: { code: "USDT", class: "stablecoin", decimals: 2 },
    base_lot: "0.0001",
  });
  const baseBuy = estimateSpotFreeze(
    order("Buy", "100", "10", { maker_fee_rate: "0.001" }),
    base,
  );
  assert.equal(baseBuy?.amount, "1001");
  assert.equal(baseBuy?.basis, "quote_collateral_plus_fee");
  assert.equal(
    estimateSpotFreeze(order("Buy", "100", "10", { maker_fee_rate: undefined }), base),
    null,
  );
});

test("perp estimates mirror the ledger enrichment and round margin plus fee up", () => {
  const perp = config("quote", {
    base_asset: { code: "BTC", class: "crypto", decimals: 8 },
    quote_asset: { code: "USDT", class: "stablecoin", decimals: 6 },
    base_lot: "0.0001",
  });
  const normal = estimatePerpEconomics(
    order("Buy", "47244.77", "0.0027", { maker_fee_rate: "0", taker_fee_rate: "0" }),
    perp,
    1,
    false,
  );
  assert.ok(normal);
  assert.equal(normal.product, "perpetual");
  assert.equal(normal.freeze.asset, "USDT");
  assert.equal(normal.freeze.amount, "127.560879");
  assert.equal(normal.freeze.basis, "perpetual_margin_plus_fee");
  assert.equal(normal.freeze.role, "maker");
  assert.equal(normal.perpetual?.leverage, 1);
  assert.equal(normal.perpetual?.position, "long");
  assert.equal(normal.perpetual?.notional, "127.560879");
  assert.equal(normal.perpetual?.initial_margin, "127.560879");
  assert.equal(normal.perpetual?.fee.amount, "0");

  const reduceOnly = estimatePerpEconomics(
    order("Sell", "50000", "1", { maker_fee_rate: "0.001", taker_fee_rate: "0.002" }),
    perp,
    10,
    true,
  );
  assert.ok(reduceOnly);
  assert.equal(reduceOnly.freeze.amount, "50");
  assert.equal(reduceOnly.freeze.fee_rate, "0.001");
  assert.equal(reduceOnly.perpetual?.initial_margin, "0");
  assert.equal(reduceOnly.perpetual?.position, "short");

  const rounded = estimatePerpEconomics(
    order("Sell", "100", "1", { maker_fee_rate: "0.001", taker_fee_rate: "0.001" }),
    perp,
    3,
    false,
  );
  assert.equal(rounded?.freeze.amount, "33.433334");
  // Leverage outside the demo bounds leaves the cell unestimated.
  assert.equal(estimatePerpEconomics(order("Buy", "100", "1"), perp, 101, false), null);
});

test("inverse delivery estimates mirror the ledger and round base margin/fee to 1e-8", () => {
  const delivery = config("quote", {
    base_asset: { code: "BTC", class: "crypto", decimals: 8 },
    quote_asset: { code: "USD", class: "fiat", decimals: 2 },
    base_lot: "1",
  });
  const live = estimateDeliveryEconomics(
    order("Sell", "47276.5", "3", { maker_fee_rate: "0", taker_fee_rate: "0" }),
    delivery,
    "100",
    5,
    false,
    "0.0005",
  );
  assert.ok(live);
  assert.equal(live.product, "delivery");
  assert.equal(live.freeze.asset, "BTC");
  assert.equal(live.freeze.amount, "0.00127231");
  assert.equal(live.freeze.basis, "delivery_margin_plus_fee");
  assert.equal(live.freeze.role, "maker");
  assert.equal(live.delivery?.multiplier, "100");
  assert.equal(live.delivery?.position, "short");
  assert.equal(live.delivery?.notional_base, "0.006345647414677482");
  assert.equal(live.delivery?.initial_margin, "0.00126913");
  assert.equal(live.delivery?.fee.amount, "0.00000318");

  const reduceOnly = estimateDeliveryEconomics(
    order("Buy", "50000", "1"),
    delivery,
    "100",
    10,
    true,
    "0.0005",
  );
  assert.equal(reduceOnly?.freeze.amount, "0.000001");
  assert.equal(reduceOnly?.delivery?.initial_margin, "0");
  assert.equal(reduceOnly?.delivery?.position, "long");
});

test("derivative metadata is recovered from sibling economics for patch fallback", () => {
  const perp = config("quote", {
    base_asset: { code: "BTC", class: "crypto", decimals: 8 },
    quote_asset: { code: "USDT", class: "stablecoin", decimals: 6 },
    base_lot: "0.0001",
  });
  const perpOrder = order("Sell", "100", "2", {
    maker_fee_rate: "0.001",
    taker_fee_rate: "0.002",
  });
  const perpEconomics = estimatePerpEconomics(perpOrder, perp, 3, true);
  const perpMeta = derivativeMetaFromEconomics(perpEconomics, perpOrder);
  assert.deepEqual(perpMeta, {
    product: "perpetual",
    leverage: 3,
    reduceOnly: true,
    makerFeeRate: "0.001",
    takerFeeRate: "0.002",
  });
  const promoted = estimateDerivativeEconomics(
    order("Buy", "110", "2", { maker_fee_rate: undefined, taker_fee_rate: undefined }),
    perp,
    perpMeta,
    { reduceOnly: false },
  );
  assert.equal(promoted?.perpetual?.leverage, 3);
  assert.equal(promoted?.freeze.amount, "73.553334");

  const delivery = config("quote", {
    base_asset: { code: "BTC", class: "crypto", decimals: 8 },
    quote_asset: { code: "USD", class: "fiat", decimals: 2 },
    base_lot: "1",
  });
  const deliveryOrder = order("Sell", "47276.5", "3");
  const deliveryEconomics = estimateDeliveryEconomics(
    deliveryOrder,
    delivery,
    "100",
    5,
    false,
    "0.0005",
  );
  const sibling = {
    order: deliveryOrder,
    economics: deliveryEconomics,
  } as DeskOrderEntry;
  const found = findDerivativeMeta([sibling], "delivery");
  assert.equal(found?.multiplier, "100");
  assert.equal(found?.feeRate, "0.0005");
  assert.equal(found?.leverage, 5);
  assert.equal(found?.reduceOnly, false);
});

test("a market fallback price prices a stop child and missing terms return null", () => {
  const gbp = config("received");
  const marketStop = estimateSpotFreeze(
    order("Buy", "0", "1", { live: "Market", stop_price: "100" }),
    gbp,
  );
  assert.equal(marketStop?.amount, "100");
  assert.equal(marketStop?.role, "taker");
  assert.equal(
    estimateSpotFreeze(order("Buy", "0", "1", { live: "Market" }), gbp, "99.5")?.amount,
    "99.5",
  );
  assert.equal(estimateSpotFreeze(order("Buy", "100", "0"), gbp), null);
});
