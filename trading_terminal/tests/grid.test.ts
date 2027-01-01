// Spot grid MVP validation and navigation tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { BarStore } from "../src/lib/bars";
import {
  EMPTY_GRID_FORM,
  GRID_MARKET_BAR_LIMIT,
  adjustGridRange,
  applyGridAlertList,
  applyGridUpdate,
  buildGridCreateBody,
  buildGridRiskUpdateBody,
  canRunGridAction,
  defaultsForTarget,
  formatGridPrice,
  formatGridPriceText,
  gridDrainStatus,
  gridBandPreview,
  gridIsLiveStatus,
  gridListFromSnapshot,
  gridLiveFrameAction,
  gridMarketSnapshotFromBars,
  gridMarketStatsFromDay,
  gridOrderIsTerminal,
  gridOrderStateLabel,
  gridRangePercent,
  gridRiskDraftFrom,
  gridRiskDraftMatches,
  gridRiskReference,
  gridRules,
  gridStatusLabel,
  gridStatusTone,
  gridValuesPreview,
  groupGridAlerts,
  newGridTransferId,
  nudgeGridRange,
  parseGridKlines,
  pnlTone,
  replaceGridInList,
  shortGridId,
  snapGridPrice,
  updateGridRisk,
  upsertGridAlert,
  validateGridForm,
  validateGridRiskDraft,
  type GridAlert,
  type GridFormValues,
  type GridPolicy,
  type GridRiskFormValues,
  type GridStreamSnapshot,
  type GridTarget,
  type GridView,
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

const POLICY: GridPolicy = {
  enabled: true,
  max_grids_per_user: 10,
  max_children_per_grid: 200,
  max_active_grids: 10_000,
  max_grids_per_symbol: 200,
  max_same_fingerprint: 32,
  max_trigger_bucket: 64,
  max_tp_sl_bucket: 64,
  price_bucket_ticks: 100,
  max_grid_children_per_user: 2_000,
  max_grid_children_per_symbol: 1_000,
  reserved_risk_slots: 8,
  entries_enabled: true,
};

function gridView(overrides: Partial<GridView> = {}): GridView {
  return {
    strategy_id: 1,
    user_id: 7,
    target: "gbpusd",
    ledger_target: 1,
    client_strategy_id: "g1",
    symbol: "GBPUSD",
    base_asset: "GBP",
    quote_asset: "USD",
    product: "spot",
    mode: "long",
    spacing: "arithmetic",
    lower_price: "1.29800",
    upper_price: "1.30200",
    grid_count: 8,
    quantity_per_grid: "7.69",
    leverage: 1,
    reference_price: "1.30000",
    status: "active",
    fence_target: "none",
    stop_reason: null,
    revision: 1,
    take_profit_price: null,
    stop_loss_price: null,
    start_trigger_price: null,
    start_trigger_direction: null,
    range_action: null,
    working_children: 8,
    filled_qty: "0",
    cancelled_qty: "0",
    dormant_levels: [],
    pending_action: null,
    last_decision_id: null,
    config_fingerprint: "fingerprint",
    funds: [],
    created_ts_ms: 1,
    updated_seq: 10,
    terminal_seq: null,
    ...overrides,
  };
}

function gridAlert(overrides: Partial<GridAlert> = {}): GridAlert {
  return {
    strategyId: 1,
    alertId: "1:10:pending_action",
    kind: "pending_action",
    severity: "warning",
    message: "pending action",
    revision: 1,
    seq: 10,
    ...overrides,
  };
}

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

test("grid snapshots and GRID_UPDATE frames drive the list and ledger sequence", () => {
  const first = gridView({ strategy_id: 1 });
  const second = gridView({ strategy_id: 2, status: "paused" });
  const snapshot: GridStreamSnapshot = {
    e: "GRID_SNAPSHOT",
    E: 1,
    target: "gbpusd",
    user_id: 7,
    gridSeq: 3,
    cursor: 3,
    ledgerSeq: 41,
    policy: POLICY,
    gridTarget: GBPUSD_TARGET,
    grids: [second, first],
    alerts: [gridAlert()],
  };
  const list = gridListFromSnapshot(snapshot);
  assert.equal(list.seq, 41);
  assert.deepEqual(list.policy, POLICY);
  assert.deepEqual(list.grids, [second, first]);
  assert.notEqual(list.grids, snapshot.grids);

  const replaced = applyGridUpdate(list, {
    strategyId: 1,
    grid: gridView({ strategy_id: 1, revision: 2, filled_qty: "3" }),
    ledgerSeq: 42,
  });
  assert.equal(replaced.seq, 42);
  assert.equal(replaced.grids.find((grid) => grid.strategy_id === 1)?.revision, 2);
  assert.equal(replaced.grids.length, 2);

  const added = applyGridUpdate(replaced, {
    strategyId: 3,
    grid: gridView({ strategy_id: 3, status: "armed" }),
    ledgerSeq: 43,
  });
  assert.deepEqual(
    added.grids.map((grid) => grid.strategy_id),
    [1, 2, 3],
  );
  assert.equal(added.grids[2].status, "armed");

  const removed = applyGridUpdate(added, {
    strategyId: 2,
    grid: null,
    ledgerSeq: 44,
  });
  assert.deepEqual(
    removed.grids.map((grid) => grid.strategy_id),
    [1, 3],
  );
  assert.equal(removed.seq, 44);

  const direct = replaceGridInList(list, gridView({ strategy_id: 2, revision: 5 }));
  assert.equal(direct.grids.length, 2);
  assert.equal(direct.grids.find((grid) => grid.strategy_id === 2)?.revision, 5);
  assert.equal(direct.seq, list.seq);
});

test("grid alerts group by strategy and update by stable alert id", () => {
  const first = gridAlert();
  const second = gridAlert({
    strategyId: 2,
    alertId: "2:5:drain",
    kind: "drain",
    severity: "warning",
  });
  const updated = gridAlert({ message: "pending action moved" });
  const grouped = groupGridAlerts([first, second, updated]);
  assert.equal(grouped[1].length, 1);
  assert.equal(grouped[1][0].message, "pending action moved");
  assert.equal(grouped[2].length, 1);

  const one = upsertGridAlert({}, first);
  const same = upsertGridAlert(one, updated);
  assert.equal(same[1].length, 1);
  assert.equal(same[1][0].message, "pending action moved");
  assert.equal(one[1][0].message, "pending action");

  const both = upsertGridAlert(same, second);
  assert.equal(both[1].length, 1);
  assert.equal(both[2].length, 1);

  const replaced = applyGridAlertList(both, 1, [first]);
  assert.equal(replaced[1].length, 1);
  assert.equal(replaced[1][0].message, "pending action");
  const cleared = applyGridAlertList(both, 1, []);
  assert.equal(1 in cleared, false);
  assert.equal(1 in both, true);
});

test("grid drain status reflects fence intent and terminal completion", () => {
  assert.deepEqual(
    gridDrainStatus(gridView({ status: "stopping", fence_target: "close", working_children: 2 })),
    { label: "Closing", detail: "draining 2 working children", active: true },
  );
  assert.deepEqual(
    gridDrainStatus(gridView({ status: "stopping", fence_target: "stop", working_children: 1 })),
    { label: "Stopping", detail: "draining 1 working child", active: true },
  );
  assert.deepEqual(
    gridDrainStatus(gridView({ status: "stopping", fence_target: "pause", working_children: 0 })),
    { label: "Pausing", detail: "draining 0 working children", active: true },
  );
  assert.deepEqual(
    gridDrainStatus(gridView({ status: "completed", working_children: 0 })),
    { label: "Closed", detail: "position is flat", active: false },
  );
  assert.equal(gridDrainStatus(gridView()), null);
  assert.equal(gridDrainStatus(gridView({ status: "failed" })), null);
});

test("risk validation enforces ticks, orientation, clears and explicit-null bodies", () => {
  const rules = gridRules(GBPUSD_TARGET)!;
  const grid = gridView({
    take_profit_price: "1.31000",
    stop_loss_price: "1.29000",
    range_action: "pause",
  });
  const draft = gridRiskDraftFrom(grid);
  assert.deepEqual(draft, {
    takeProfitPrice: "1.31000",
    stopLossPrice: "1.29000",
    rangeAction: "pause",
  });
  assert.equal(gridRiskDraftMatches(draft, grid), true);
  // The same exact decimal in a shorter form is not a pending edit.
  assert.equal(gridRiskDraftMatches({ ...draft, takeProfitPrice: "1.31" }, grid), true);
  assert.equal(gridRiskDraftMatches({ ...draft, stopLossPrice: "1.28000" }, grid), false);
  assert.equal(gridRiskDraftMatches({ ...draft, rangeAction: "" }, grid), false);
  assert.equal(
    gridRiskDraftFrom(gridView({ take_profit_price: null, stop_loss_price: null })).rangeAction,
    "",
  );

  assert.deepEqual(validateGridRiskDraft(draft, rules, "1.30000"), { ok: true, errors: {} });
  assert.ok(
    validateGridRiskDraft({ ...draft, takeProfitPrice: "1.310001" }, rules, "1.30000").errors
      .takeProfitPrice,
  );
  assert.ok(
    validateGridRiskDraft({ ...draft, takeProfitPrice: "not-a-price" }, rules, "1.30000").errors
      .takeProfitPrice,
  );
  assert.ok(
    validateGridRiskDraft({ ...draft, takeProfitPrice: "1.30000" }, rules, "1.30000").errors
      .takeProfitPrice,
  );
  assert.ok(
    validateGridRiskDraft({ ...draft, stopLossPrice: "1.30000" }, rules, "1.30000").errors
      .stopLossPrice,
  );
  assert.ok(
    validateGridRiskDraft(
      { ...draft, rangeAction: "trail" as unknown as GridRiskFormValues["rangeAction"] },
      rules,
      "1.30000",
    ).errors.rangeAction,
  );
  assert.deepEqual(
    validateGridRiskDraft(
      { takeProfitPrice: "", stopLossPrice: "", rangeAction: "" },
      rules,
      "1.30000",
    ),
    { ok: true, errors: {} },
  );

  const shortDraft: GridRiskFormValues = {
    takeProfitPrice: "1.29000",
    stopLossPrice: "1.31000",
    rangeAction: "close",
  };
  assert.equal(validateGridRiskDraft(shortDraft, rules, "1.30000", "short").ok, true);
  assert.ok(
    validateGridRiskDraft({ ...shortDraft, takeProfitPrice: "1.31000" }, rules, "1.30000", "short")
      .errors.takeProfitPrice,
  );
  assert.ok(
    validateGridRiskDraft({ ...shortDraft, stopLossPrice: "1.29000" }, rules, "1.30000", "short")
      .errors.stopLossPrice,
  );
  assert.equal(
    validateGridRiskDraft({ ...shortDraft, takeProfitPrice: "1.29" }, rules, null).ok,
    true,
  );

  assert.equal(
    gridRiskReference(gridView({ reference_price: null, start_trigger_price: "1.30500" })),
    "1.30500",
  );
  assert.equal(
    gridRiskReference(gridView({ reference_price: null, start_trigger_price: null })),
    null,
  );

  assert.deepEqual(buildGridRiskUpdateBody("gbpusd", 7, grid, draft), {
    target: "gbpusd",
    user_id: 7,
    expected_revision: 1,
    take_profit_price: "1.31000",
    stop_loss_price: "1.29000",
    range_action: "pause",
  });
  assert.deepEqual(
    buildGridRiskUpdateBody("gbpusd", 7, grid, {
      takeProfitPrice: " ",
      stopLossPrice: "",
      rangeAction: "",
    }),
    {
      target: "gbpusd",
      user_id: 7,
      expected_revision: 1,
      take_profit_price: null,
      stop_loss_price: null,
      range_action: null,
    },
  );
});

test("risk PATCH targets one grid with the demo-action header and expected revision", async () => {
  const calls: Array<{
    url: string;
    method?: string;
    headers: Record<string, string>;
    body: unknown;
  }> = [];
  const original = globalThis.fetch;
  const updated = gridView({
    strategy_id: 9,
    revision: 2,
    take_profit_price: null,
    stop_loss_price: "1.29000",
    range_action: null,
  });
  globalThis.fetch = (async (input, init) => {
    calls.push({
      url: String(input),
      method: init?.method,
      headers: (init?.headers ?? {}) as Record<string, string>,
      body: init?.body ? JSON.parse(String(init.body)) : null,
    });
    return new Response(JSON.stringify(updated), {
      status: 200,
      headers: { "content-type": "application/json" },
    });
  }) as typeof fetch;
  try {
    const body = {
      target: "gbpusd",
      user_id: 7,
      expected_revision: 1,
      take_profit_price: null,
      stop_loss_price: "1.29000",
      range_action: null,
    };
    assert.deepEqual(await updateGridRisk(9, body), updated);
    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, "/api/v1/grids/9");
    assert.equal(calls[0].method, "PATCH");
    assert.equal(calls[0].headers["Content-Type"], "application/json");
    assert.equal(calls[0].headers["X-Demo-Action"], "submit");
    assert.deepEqual(calls[0].body, body);
  } finally {
    globalThis.fetch = original;
  }
});

test("grid market snapshot follows live 5m bars folded through BarStore", () => {
  const store = new BarStore();
  const base = Math.floor(1_798_780_000_000 / 300_000) * 300_000;
  store.applyHistoryBars("5m", [
    {
      time: Math.floor(base / 1_000),
      open: 1.3,
      high: 1.31,
      low: 1.29,
      close: 1.3,
      volume: 10,
      closed: false,
    },
  ]);
  store.addTrade(base + 10_000, 1.32, 2);
  store.addTrade(base + 20_000, 1.28, 3);
  const first = gridMarketSnapshotFromBars(store.series("5m"), {
    lastPrice: 1.3,
    changePct: 0,
    high: 1.31,
    low: 1.29,
    volumeBase: 10,
    volumeQuote: 13,
  });
  assert.equal(first.bars.length, 1);
  assert.equal(first.bars[0].close, 1.28);
  assert.equal(first.bars[0].high, 1.32);
  assert.equal(first.bars[0].low, 1.28);
  assert.equal(first.bars[0].volume, 15);
  assert.equal(first.stats.lastPrice, 1.28);
  assert.equal(first.stats.high, 1.32);
  assert.equal(first.stats.low, 1.28);
  assert.equal(first.stats.volumeBase, 15);
  assert.equal(first.stats.volumeQuote, 13);
  assert.ok(first.stats.changePct !== null && first.stats.changePct < 0);

  // A new 5m window appends live without waiting for the REST reconciliation.
  store.addTrade(base + 300_000, 1.27, 4);
  const second = gridMarketSnapshotFromBars(store.series("5m"), first.stats);
  assert.equal(second.bars.length, 2);
  assert.equal(second.bars[1].time, Math.floor((base + 300_000) / 1_000));
  assert.equal(second.stats.lastPrice, 1.27);

  // The chart keeps the same 500-window bound as the spot terminal's /md/klines.
  const many = Array.from({ length: GRID_MARKET_BAR_LIMIT + 5 }, (_, index) => ({
    time: 1_000 + index * 300,
    open: 1 + index,
    high: 1 + index,
    low: 1 + index,
    close: 1 + index,
    volume: 1,
    closed: true,
  }));
  const capped = gridMarketSnapshotFromBars(many);
  assert.equal(capped.bars.length, GRID_MARKET_BAR_LIMIT);
  assert.equal(capped.bars[0].time, many[5].time);
  assert.equal(gridMarketSnapshotFromBars([]).bars.length, 0);
});

test("grid header day stats stay 24h while the chart interval changes", () => {
  const fallback = {
    lastPrice: 1.31,
    changePct: 99,
    high: 1.5,
    low: 1.2,
    volumeBase: 10,
    volumeQuote: 13,
  };
  assert.equal(gridMarketStatsFromDay(fallback, null), fallback);
  assert.equal(
    gridMarketStatsFromDay(fallback, { open: 0, high: null, low: null }),
    fallback,
  );
  const noLivePrice = { ...fallback, lastPrice: null };
  assert.equal(
    gridMarketStatsFromDay(noLivePrice, { open: 1.3, high: null, low: null }),
    noLivePrice,
  );
  const liveLow = gridMarketStatsFromDay(fallback, {
    open: 1.3,
    high: 1.32,
    low: 1.295,
  });
  assert.equal(liveLow.changePct, ((1.31 - 1.3) / 1.3) * 100);
  assert.equal(liveLow.high, 1.32);
  assert.equal(liveLow.low, 1.295);
  assert.equal(liveLow.volumeBase, 10);
  const liveHigh = gridMarketStatsFromDay(
    { ...fallback, lastPrice: 1.335 },
    { open: 1.3, high: 1.32, low: 1.305 },
  );
  assert.equal(liveHigh.high, 1.335);
  assert.equal(liveHigh.low, 1.305);
  const missingDayRange = gridMarketStatsFromDay(fallback, {
    open: 1.3,
    high: null,
    low: null,
  });
  assert.equal(missingDayRange.high, 1.5);
  assert.equal(missingDayRange.low, 1.2);
});

test("shared bot widgets advertise all three product terminals", () => {
  assert.deepEqual([...BOT_PRODUCTS], ["spot", "perpetual", "delivery"]);
  assert.equal(botProductLabel("spot"), "Spot");
  assert.equal(botProductLabel("perpetual"), "Perpetual");
  assert.equal(botProductLabel("delivery"), "Delivery");
});
