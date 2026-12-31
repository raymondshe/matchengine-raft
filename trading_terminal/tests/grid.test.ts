// Spot grid MVP validation and navigation tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  EMPTY_GRID_FORM,
  adjustGridRange,
  buildGridCreateBody,
  canRunGridAction,
  defaultsForTarget,
  formatGridPrice,
  formatGridPriceText,
  gridBandPreview,
  gridIsLiveStatus,
  gridLiveFrameAction,
  gridOrderIsTerminal,
  gridOrderStateLabel,
  gridRangePercent,
  gridRules,
  gridStatusLabel,
  gridStatusTone,
  gridValuesPreview,
  newGridTransferId,
  nudgeGridRange,
  parseGridKlines,
  pnlTone,
  shortGridId,
  snapGridPrice,
  validateGridForm,
  type GridFormValues,
  type GridTarget,
} from "../src/lib/grid";
import { BOT_PRODUCTS, botProductLabel } from "../src/components/bots/BotWidgets";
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

test("ladder preview builds arithmetic levels, interval, notional and indicative profit", () => {
  const preview = gridBandPreview(form());
  assert.ok(preview);
  assert.equal(preview.levels.length, 8);
  assert.ok(preview.levels.every((level, index) => index === 0 || level > preview.levels[index - 1]));
  assert.ok(preview.interval > 0.0004 && preview.interval < 0.0005);
  assert.equal(preview.perGridNotional, "9.997");
  assert.ok(preview.profitPerGridQuote !== null && preview.profitPerGridQuote > 0);
  assert.ok(preview.stepPercent !== null && preview.stepPercent > 0);
  assert.equal(gridBandPreview(form({ gridCount: "0" })), null);
  assert.equal(gridBandPreview(form({ lowerPrice: "1.30200", upperPrice: "1.29800" })), null);
  assert.equal(
    gridValuesPreview("50.00", "52.00", 4, "51.00", "2")?.levels.length,
    4,
  );
  assert.equal(gridValuesPreview("50.00", "50.00", 4), null);
});

test("range markers clamp and format preview prices with exact decimals", () => {
  assert.equal(gridRangePercent(130, 100, 200), 30);
  assert.equal(gridRangePercent(50, 100, 200), 0);
  assert.equal(gridRangePercent(250, 100, 200), 100);
  assert.equal(gridRangePercent(150, 200, 100), 50);
  assert.equal(formatGridPrice(1.3, 5), "1.30000");
  assert.equal(formatGridPrice(12345.6789, 2), "12,345.68");
  assert.equal(formatGridPrice(Number.NaN, 2), "—");
});

test("market kline parser drops zero-fill rows and computes 24h stats", () => {
  const empty = parseGridKlines(null);
  assert.equal(empty.bars.length, 0);
  assert.equal(empty.stats.lastPrice, null);
  const snapshot = parseGridKlines([
    [1000, "0", "0", "0", "0", "0", 0, "0"],
    [60000, "1.30000", "1.30100", "1.29900", "1.30050", "10", 1, "130.05", 1, "0", "0", "1"],
    [120000, "1.30050", "1.30200", "1.30000", "1.30150", "5", 1, "65.075", 1, "0", "0", "0"],
    ["bad"],
  ]);
  assert.equal(snapshot.bars.length, 2);
  assert.deepEqual(
    snapshot.bars.map((bar) => [bar.time, bar.open, bar.close, bar.closed]),
    [
      [60, 1.3, 1.3005, true],
      [120, 1.3005, 1.3015, false],
    ],
  );
  assert.equal(snapshot.stats.lastPrice, 1.3015);
  assert.equal(snapshot.stats.high, 1.302);
  assert.equal(snapshot.stats.low, 1.299);
  assert.equal(snapshot.stats.changePct, ((1.3015 - 1.3) / 1.3) * 100);
  assert.ok(snapshot.stats.volumeBase !== null && Math.abs(snapshot.stats.volumeBase - 15) < 1e-9);
  assert.ok(snapshot.stats.volumeQuote !== null && Math.abs(snapshot.stats.volumeQuote - 195.125) < 1e-9);
});

test("live grid filter includes active, armed, paused and stopping states", () => {
  assert.equal(gridIsLiveStatus("active"), true);
  assert.equal(gridIsLiveStatus("armed"), true);
  assert.equal(gridIsLiveStatus("paused"), true);
  assert.equal(gridIsLiveStatus("stopping"), true);
  assert.equal(gridIsLiveStatus("completed"), false);
  assert.equal(gridIsLiveStatus("failed"), false);
  assert.equal(gridIsLiveStatus("stopped"), false);
});


test("chart range controls snap drags to tick, clamp collisions and nudge by keyboard", () => {
  assert.deepEqual(snapGridPrice(1.300014, "0.00001", 5), { value: 1.30001, text: "1.30001" });
  assert.deepEqual(snapGridPrice(1.300016, "0.00001", 5), { value: 1.30002, text: "1.30002" });
  assert.equal(snapGridPrice(0, "0.00001", 5), null);
  assert.equal(snapGridPrice(1, "0", 5), null);
  const lowered = adjustGridRange(1.298, 1.302, "lower", 1.299014, "0.00001", 5);
  assert.deepEqual(lowered, { lower: "1.29901", upper: "1.30200" });
  const clampedLower = adjustGridRange(1.298, 1.302, "lower", 1.4, "0.00001", 5);
  assert.deepEqual(clampedLower, { lower: "1.30199", upper: "1.30200" });
  const clampedUpper = adjustGridRange(1.298, 1.302, "upper", 1.1, "0.00001", 5);
  assert.deepEqual(clampedUpper, { lower: "1.29800", upper: "1.29801" });
  assert.deepEqual(
    nudgeGridRange(1.298, 1.302, "upper", 2, "0.00001", 5),
    { lower: "1.29800", upper: "1.30202" },
  );
  assert.equal(adjustGridRange(1.302, 1.298, "lower", 1.3, "0.00001", 5), null);
  assert.equal(nudgeGridRange(1.298, 1.302, "lower", 0.5, "0.00001", 5), null);
});

test("live frame filter refresh triggers and order labels cover detail views", () => {
  assert.equal(gridLiveFrameAction({ e: "executionReport" }), "refresh");
  assert.equal(gridLiveFrameAction({ e: "ORDER_TRADE_UPDATE" }), "refresh");
  assert.equal(gridLiveFrameAction({ e: "ACCOUNT_UPDATE" }), "refresh");
  assert.equal(gridLiveFrameAction({ type: "assets" }), "refresh");
  assert.equal(gridLiveFrameAction({ type: "resync" }), "refresh");
  assert.equal(gridLiveFrameAction({ e: "SNAPSHOT" }), "ignore");
  assert.equal(gridLiveFrameAction({ type: "events" }), "ignore");
  assert.equal(gridLiveFrameAction("not-json"), "ignore");
  assert.equal(gridOrderStateLabel("partially_filled"), "Partially filled");
  assert.equal(gridOrderStateLabel("weird"), "weird");
  assert.equal(gridOrderIsTerminal("filled"), true);
  assert.equal(gridOrderIsTerminal("open"), false);
  assert.equal(pnlTone("1.5"), "buy");
  assert.equal(pnlTone("-0.2"), "sell");
  assert.equal(pnlTone("0"), "");
  assert.equal(shortGridId("1234567890abcdef", 4), "…cdef");
  assert.equal(shortGridId("abc", 4), "abc");
  assert.equal(formatGridPriceText("1.3", 5), "1.30000");
  assert.equal(formatGridPriceText("-2.50", 2), "-2.50");
  assert.equal(formatGridPriceText("bad", 2), "bad");
  const id = newGridTransferId(7);
  assert.ok(id.startsWith("grid-7-"));
});

test("shared bot widgets advertise all three product terminals", () => {
  assert.deepEqual([...BOT_PRODUCTS], ["spot", "perpetual", "delivery"]);
  assert.equal(botProductLabel("spot"), "Spot");
  assert.equal(botProductLabel("perpetual"), "Perpetual");
  assert.equal(botProductLabel("delivery"), "Delivery");
});
