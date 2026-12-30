// Spot grid MVP validation and navigation tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  EMPTY_GRID_FORM,
  buildGridCreateBody,
  canRunGridAction,
  defaultsForTarget,
  gridRules,
  gridStatusLabel,
  gridStatusTone,
  validateGridForm,
  type GridFormValues,
  type GridTarget,
} from "../src/lib/grid";
import { parseStoredView } from "../src/lib/persistence";
import { resolveInitialView } from "../src/lib/session";

const GBPUSD_TARGET: GridTarget = {
  target: "gbpusd",
  symbol: "GBPUSD",
  display_symbol: "GBP/USD",
  base_asset: "GBP",
  quote_asset: "USD",
  base_asset_id: 1,
  quote_asset_id: 2,
  price_tick: "0.00001",
  price_decimals: 5,
  quantity_step: "0.01",
  quantity_decimals: 2,
  phase: "trading",
  suggested_lower: "1.29800",
  suggested_upper: "1.30200",
  suggested_reference: "1.30000",
  suggested_quantity: "7.69",
};

const SPYI_TARGET: GridTarget = {
  target: "spyiusd",
  symbol: "SPYIUSD",
  display_symbol: "SPYI/USD",
  base_asset: "SPYI",
  quote_asset: "USD",
  base_asset_id: 3,
  quote_asset_id: 2,
  price_tick: "0.01",
  price_decimals: 2,
  quantity_step: "1",
  quantity_decimals: 0,
  phase: "closed",
  suggested_lower: "50.80",
  suggested_upper: "51.30",
  suggested_reference: "51.05",
  suggested_quantity: "1",
};

function form(overrides: Partial<GridFormValues> = {}): GridFormValues {
  return { ...defaultsForTarget(GBPUSD_TARGET), ...overrides };
}

test("suggested GBP/USD and SPYI/USD defaults are valid for their own tick/lot rules", () => {
  const gbpRules = gridRules(GBPUSD_TARGET);
  const spyRules = gridRules(SPYI_TARGET);
  assert.ok(gbpRules && spyRules);
  assert.equal(validateGridForm(defaultsForTarget(GBPUSD_TARGET), gbpRules).ok, true);
  assert.equal(validateGridForm(defaultsForTarget(SPYI_TARGET), spyRules).ok, true);
  assert.equal(defaultsForTarget(null).lowerPrice, "");
});

test("validation enforces each target's tick and lot step", () => {
  const gbpRules = gridRules(GBPUSD_TARGET)!;
  const spyRules = gridRules(SPYI_TARGET)!;
  // 1.300123 is not on the GBP/USD 0.00001 tick grid.
  assert.ok(validateGridForm(form({ referencePrice: "1.300123" }), gbpRules).errors.referencePrice);
  // 0.015 is not a multiple of the GBP/USD 0.01 lot step.
  assert.ok(validateGridForm(form({ quantityPerGrid: "0.015" }), gbpRules).errors.quantityPerGrid);
  // SPYI/USD requires a 0.01 price tick and whole-unit lots.
  const spyForm = (overrides: Partial<GridFormValues> = {}) => ({
    ...defaultsForTarget(SPYI_TARGET),
    ...overrides,
  });
  assert.ok(validateGridForm(spyForm({ referencePrice: "51.055" }), spyRules).errors.referencePrice);
  assert.ok(validateGridForm(spyForm({ quantityPerGrid: "1.5" }), spyRules).errors.quantityPerGrid);
  assert.equal(validateGridForm(spyForm({ referencePrice: "51.05", quantityPerGrid: "2" }), spyRules).ok, true);
});

test("grid form rejects inverted band, bad reference, narrow bands and bad TP/SL", () => {
  const rules = gridRules(GBPUSD_TARGET)!;
  assert.equal(validateGridForm(form({ lowerPrice: "1.30200", upperPrice: "1.29800" }), rules).ok, false);
  assert.ok(validateGridForm(form({ referencePrice: "1.29800" }), rules).errors.referencePrice);
  assert.ok(validateGridForm(form({ referencePrice: "1.30200" }), rules).errors.referencePrice);
  assert.ok(validateGridForm(form({ quantityPerGrid: "0" }), rules).errors.quantityPerGrid);
  assert.ok(validateGridForm(form({ gridCount: "0" }), rules).errors.gridCount);
  assert.ok(validateGridForm(form({ gridCount: "201" }), rules).errors.gridCount);
  // 0.00004 band cannot hold 4 interior levels at a 0.00001 tick.
  assert.ok(
    validateGridForm(
      form({ lowerPrice: "1.30000", upperPrice: "1.30004", referencePrice: "1.30002", gridCount: "4" }),
      rules,
    ).errors.gridCount,
  );
  assert.equal(validateGridForm(form({ takeProfitPrice: "1.30100", stopLossPrice: "1.29900" }), rules).ok, true);
  assert.ok(validateGridForm(form({ takeProfitPrice: "1.29900" }), rules).errors.takeProfitPrice);
  assert.ok(validateGridForm(form({ stopLossPrice: "1.30100" }), rules).errors.stopLossPrice);
});

test("create body keeps exact decimal strings and omits empty optional TP/SL", () => {
  const body = buildGridCreateBody("gbpusd", 1000, form());
  assert.deepEqual(body, {
    target: "gbpusd",
    user_id: 1000,
    lower_price: "1.29800",
    upper_price: "1.30200",
    grid_count: 8,
    quantity_per_grid: "7.69",
    reference_price: "1.30000",
    range_action: "pause",
  });
  const spyBody = buildGridCreateBody(
    "spyiusd",
    1000,
    { ...defaultsForTarget(SPYI_TARGET), takeProfitPrice: "52.00", stopLossPrice: "50.00", rangeAction: "close" },
  );
  assert.equal(spyBody.target, "spyiusd");
  assert.equal(spyBody.take_profit_price, "52.00");
  assert.equal(spyBody.stop_loss_price, "50.00");
  assert.equal(spyBody.range_action, "close");
  assert.equal(EMPTY_GRID_FORM.gridCount, "8");
});

test("grid labels, tones and lifecycle action gates", () => {
  assert.equal(gridStatusLabel("active"), "Active");
  assert.equal(gridStatusLabel("stopping"), "Stopping");
  assert.equal(gridStatusLabel("weird"), "weird");
  assert.equal(gridStatusTone("active"), "good");
  assert.equal(gridStatusTone("paused"), "warn");
  assert.equal(gridStatusTone("stopped"), "muted");
  assert.equal(gridStatusTone("failed"), "bad");
  assert.equal(canRunGridAction("active", "pause"), true);
  assert.equal(canRunGridAction("active", "resume"), false);
  assert.equal(canRunGridAction("paused", "resume"), true);
  assert.equal(canRunGridAction("stopped", "stop"), false);
  assert.equal(canRunGridAction("active", "close"), true);
});

test("grid view resolves from URL and persisted storage aliases", () => {
  assert.equal(parseStoredView("grid"), "grid");
  assert.equal(parseStoredView("grids"), "grid");
  assert.equal(parseStoredView("forex"), "grid");
  assert.equal(resolveInitialView("?view=grid", "/", null), "grid");
  assert.equal(resolveInitialView("?view=grids", "/", null), "grid");
  assert.equal(resolveInitialView("", "/", "grid"), "grid");
});
