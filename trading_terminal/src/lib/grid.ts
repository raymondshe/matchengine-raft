// Spot grid MVP client and pure validation helpers.
//
// Grids run on existing spot targets (for example GBP/USD and SPYI/USD). The
// BFF returns each target's actual base/quote assets, price tick and lot step
// from the replicated symbol config; validation below uses those rules with
// exact BigInt decimal checks rather than `Number`.

import {
  compareDecimalStrings,
  decimalParts,
  isMultipleOfStep,
  multiplyDecimalStrings,
} from "./decimal";
import type { Bar } from "./bars";

export interface GridFunds {
  asset: string;
  available: string;
  held: string;
  reserved: string;
  takeable: string;
}

export interface GridView {
  strategy_id: number;
  user_id: number;
  target: string;
  ledger_target: number;
  client_strategy_id: string;
  symbol: string;
  base_asset: string;
  quote_asset: string;
  product: string;
  mode: string;
  spacing: string;
  lower_price: string;
  upper_price: string;
  grid_count: number;
  quantity_per_grid: string;
  leverage: number;
  reference_price: string | null;
  status: string;
  fence_target: string;
  stop_reason: string | null;
  revision: number;
  take_profit_price: string | null;
  stop_loss_price: string | null;
  start_trigger_price: string | null;
  start_trigger_direction: string | null;
  range_action: string | null;
  working_children: number;
  filled_qty: string;
  cancelled_qty: string;
  dormant_levels: number[];
  pending_action: GridPendingAction | null;
  last_decision_id: number | null;
  config_fingerprint: string;
  funds: GridFunds[];
  created_ts_ms: number;
  updated_seq: number;
  terminal_seq: number | null;
}

export interface GridPendingAction {
  kind: string;
  reason: string;
  revision: number;
  level: number | null;
  side: string | null;
  qty: string;
  price: string;
  fill_seq: number;
}

export interface GridPolicy {
  enabled: boolean;
  max_grids_per_user: number;
  max_children_per_grid: number;
  max_active_grids: number;
  max_grids_per_symbol: number;
  max_same_fingerprint: number;
  max_trigger_bucket: number;
  max_tp_sl_bucket: number;
  price_bucket_ticks: number;
  max_grid_children_per_user: number;
  max_grid_children_per_symbol: number;
  reserved_risk_slots: number;
  entries_enabled: boolean;
}

export interface GridLevel {
  index: number;
  price: string;
  side: string | null;
  state: string;
  dormant: boolean;
  working_children: number;
  order_count: number;
  last_order_id: string | null;
}

export interface GridDetail extends GridView {
  levels: GridLevel[];
}

export interface GridOrder {
  order_id: string;
  strategy_id: number;
  level: number;
  slice: number;
  side: string;
  price: string;
  volume: string;
  filled_volume: string;
  open_volume: string;
  state: string;
  cancel_pending: boolean;
  submit: string;
  cancel: string | null;
  amend: string | null;
  engine_id: number | null;
  engine_sequence: number | null;
  client_order_id: string | null;
  created_seq: number;
  updated_seq: number;
  managed: boolean;
}

export interface GridOrderPage {
  strategy_id: number;
  orders: GridOrder[];
  has_more: boolean;
  next_before_seq: number | null;
  next_before_order_id: string | null;
}

export interface GridFill {
  trade_id: string;
  order_id: string;
  order_sequence: number;
  client_order_id: string | null;
  level: number;
  slice: number;
  side: string;
  maker: boolean;
  price: string;
  volume: string;
  notional: string;
  fee: string;
  fee_asset: string;
  realized_pnl: string;
  time_ms: number;
}

export interface GridFillPage {
  strategy_id: number;
  fills: GridFill[];
  has_more: boolean;
  next_before_trade_id: number | null;
  available: boolean;
}

export interface GridPnl {
  strategy_id: number;
  mark_price: string | null;
  realized_pnl: string;
  unrealized_pnl: string;
  total_pnl: string;
  gross_pnl: string;
  fees_paid: string;
  funding_pnl: string;
  matched_cycles: number;
  fill_count: number;
  inventory_qty: string;
  average_entry_price: string | null;
  transfer_count: number;
}

export interface GridTransfer {
  transfer_id: string;
  strategy_id: number;
  direction: string;
  asset: string;
  amount: string;
  seq: number;
}

export interface GridTransferPage {
  strategy_id: number;
  transfers: GridTransfer[];
  has_more: boolean;
  next_before_seq: number | null;
}

export interface GridTarget {
  target: string;
  symbol: string;
  display_symbol: string;
  base_asset: string;
  quote_asset: string;
  base_asset_id: number;
  quote_asset_id: number;
  price_tick: string;
  price_decimals: number;
  quantity_step: string;
  quantity_decimals: number;
  phase: string;
  suggested_lower: string | null;
  suggested_upper: string | null;
  suggested_reference: string | null;
  suggested_quantity: string | null;
}

export interface GridListResponse {
  policy: GridPolicy;
  target: GridTarget | null;
  grids: GridView[];
  seq: number;
}

/** Additive private-stream alert projected by the BFF grid hub. */
export interface GridAlert {
  strategyId: number;
  alertId: string;
  kind: string;
  severity: string;
  message: string;
  revision: number;
  seq: number;
  data?: Record<string, unknown>;
}

export type GridAlertsByStrategy = Record<number, GridAlert[]>;

export interface GridStreamSnapshot {
  e: "GRID_SNAPSHOT";
  E: number;
  target: string;
  user_id: number;
  gridSeq: number;
  cursor: number;
  ledgerSeq: number;
  policy: GridPolicy;
  gridTarget: GridTarget | null;
  grids: GridView[];
  alerts?: GridAlert[];
}

export interface GridStreamUpdate {
  e: "GRID_UPDATE";
  E: number;
  target: string;
  user_id: number;
  gridSeq: number;
  cursor: number;
  ledgerSeq: number;
  strategyId: number;
  revision: number;
  seq: number;
  kind: string;
  changes: string[];
  grid: GridView | null;
  alerts?: GridAlert[];
}

export interface GridStreamAlert extends GridAlert {
  e: "GRID_ALERT";
  E: number;
  target: string;
  user_id: number;
  gridSeq: number;
  cursor: number;
  ledgerSeq: number;
}

export interface GridFormValues {
  lowerPrice: string;
  upperPrice: string;
  gridCount: string;
  quantityPerGrid: string;
  referencePrice: string;
  takeProfitPrice: string;
  stopLossPrice: string;
  rangeAction: "pause" | "close";
}

export interface GridRules {
  priceTick: string;
  priceDecimals: number;
  quantityStep: string;
  quantityDecimals: number;
}

export interface GridRiskFormValues {
  takeProfitPrice: string;
  stopLossPrice: string;
  rangeAction: "" | "pause" | "close";
}

export interface GridRiskUpdateBody {
  target: string;
  user_id: number;
  expected_revision: number;
  take_profit_price: string | null;
  stop_loss_price: string | null;
  range_action: "pause" | "close" | null;
}

export interface GridDrainStatus {
  label: string;
  detail: string;
  active: boolean;
}

export const EMPTY_GRID_FORM: GridFormValues = {
  lowerPrice: "",
  upperPrice: "",
  gridCount: "8",
  quantityPerGrid: "",
  referencePrice: "",
  takeProfitPrice: "",
  stopLossPrice: "",
  rangeAction: "pause",
};

export const GRID_MAX_GRID_COUNT = 200;

export type GridAction = "pause" | "resume" | "stop" | "close";
export type GridFundsDirection = "add" | "take";

export interface GridBandPreview {
  lower: number;
  upper: number;
  reference: number | null;
  levels: number[];
  interval: number;
  stepPercent: number | null;
  perGridNotional: string | null;
  profitPerGridQuote: number | null;
}

export interface GridMarketStats {
  lastPrice: number | null;
  changePct: number | null;
  high: number | null;
  low: number | null;
  volumeBase: number | null;
  volumeQuote: number | null;
}

export interface GridMarketSnapshot {
  bars: Bar[];
  stats: GridMarketStats;
}

/** Matches the spot chart's `/md/klines?limit=500` history window. */
export const GRID_MARKET_BAR_LIMIT = 500;

export const EMPTY_GRID_MARKET: GridMarketSnapshot = {
  bars: [],
  stats: { lastPrice: null, changePct: null, high: null, low: null, volumeBase: null, volumeQuote: null },
};

/** Builds the grid chart snapshot from the selected interval's bar series. */
export function gridMarketSnapshotFromBars(
  bars: Bar[],
  previousStats: GridMarketStats | null = null,
): GridMarketSnapshot {
  if (bars.length === 0) return EMPTY_GRID_MARKET;
  const recent =
    bars.length > GRID_MARKET_BAR_LIMIT ? bars.slice(-GRID_MARKET_BAR_LIMIT) : bars;
  let high = Number.NEGATIVE_INFINITY;
  let low = Number.POSITIVE_INFINITY;
  let volumeBase = 0;
  let hasVolumeBase = false;
  for (const bar of recent) {
    if (!Number.isFinite(bar.high) || !Number.isFinite(bar.low)) continue;
    if (bar.high > high) high = bar.high;
    if (bar.low < low) low = bar.low;
    if (Number.isFinite(bar.volume) && bar.volume > 0) {
      volumeBase += bar.volume;
      hasVolumeBase = true;
    }
  }
  const first = recent[0];
  const last = recent[recent.length - 1];
  if (
    !first ||
    !last ||
    !Number.isFinite(first.open) ||
    !Number.isFinite(last.close) ||
    first.open <= 0
  ) {
    return EMPTY_GRID_MARKET;
  }
  return {
    bars: recent,
    stats: {
      lastPrice: last.close,
      changePct: ((last.close - first.open) / first.open) * 100,
      high: Number.isFinite(high) ? high : null,
      low: Number.isFinite(low) ? low : null,
      volumeBase: hasVolumeBase ? volumeBase : null,
      volumeQuote: previousStats?.volumeQuote ?? null,
    },
  };
}

/**
 * Keeps the grid header's 24h change/high/low independent of the selected
 * chart interval. The 5m day-stat rows provide open/high/low; the live bar
 * close updates the change and extends the high/low immediately.
 */
export function gridMarketStatsFromDay(
  fallback: GridMarketStats,
  day: { open: number | null; high: number | null; low: number | null } | null,
): GridMarketStats {
  if (
    !day ||
    day.open === null ||
    !Number.isFinite(day.open) ||
    day.open <= 0 ||
    fallback.lastPrice === null ||
    !Number.isFinite(fallback.lastPrice)
  ) {
    return fallback;
  }
  const lastPrice = fallback.lastPrice;
  let high = day.high ?? fallback.high;
  let low = day.low ?? fallback.low;
  if (high !== null && Number.isFinite(high)) high = Math.max(high, lastPrice);
  else high = lastPrice;
  if (low !== null && Number.isFinite(low)) low = Math.min(low, lastPrice);
  else low = lastPrice;
  return {
    ...fallback,
    lastPrice,
    changePct: ((lastPrice - day.open) / day.open) * 100,
    high,
    low,
  };
}

function finitePositive(value: string): number | null {
  const parsed = Number(value.trim());
  return Number.isFinite(parsed) && parsed > 0 ? parsed : null;
}

/**
 * Indicative arithmetic ladder preview for the create form and the chart
 * overlay. All validation remains authoritative on the server / exact rules;
 * this only drives display spacing and the visual band.
 */
export function gridValuesPreview(
  lowerPrice: string,
  upperPrice: string,
  gridCount: number,
  referencePrice: string | null = null,
  quantityPerGrid = "",
): GridBandPreview | null {
  const lower = finitePositive(lowerPrice);
  const upper = finitePositive(upperPrice);
  if (lower === null || upper === null || upper <= lower) return null;
  if (!Number.isInteger(gridCount) || gridCount < 1 || gridCount > GRID_MAX_GRID_COUNT) return null;
  const reference = referencePrice ? finitePositive(referencePrice) : null;
  const interval = (upper - lower) / (gridCount + 1);
  const levels: number[] = [];
  for (let i = 1; i <= gridCount; i += 1) {
    levels.push(lower + ((upper - lower) * i) / (gridCount + 1));
  }
  const quantityText = quantityPerGrid.trim();
  const referenceText = referencePrice?.trim() ?? "";
  const perGridNotional =
    quantityText && referenceText && decimalParts(quantityText) && decimalParts(referenceText)
      ? multiplyDecimalStrings(quantityText, referenceText)
      : null;
  const quantity = finitePositive(quantityText) ?? null;
  let profitPerGridQuote: number | null = null;
  if (reference !== null && quantity !== null) {
    // Indicative estimate using the ledger's 2 bps spot fee buffer.
    profitPerGridQuote = interval * quantity - reference * quantity * 0.0002;
  }
  return {
    lower,
    upper,
    reference,
    levels,
    interval,
    stepPercent: reference !== null ? (interval / reference) * 100 : null,
    perGridNotional,
    profitPerGridQuote,
  };
}

/** Preview for the current create form values. */
export function gridBandPreview(form: GridFormValues): GridBandPreview | null {
  const count = Number(form.gridCount.trim());
  return gridValuesPreview(
    form.lowerPrice,
    form.upperPrice,
    count,
    form.referencePrice,
    form.quantityPerGrid,
  );
}

/** Horizontal position (0-100%) of a price inside a band for the range marker. */
export function gridRangePercent(value: number, lower: number, upper: number): number {
  if (![value, lower, upper].every(Number.isFinite) || upper <= lower) return 50;
  const pct = ((value - lower) / (upper - lower)) * 100;
  return Math.min(100, Math.max(0, pct));
}

/** Fixed-decimal preview price with thousands separators. */
export function formatGridPrice(value: number, decimals: number): string {
  if (!Number.isFinite(value)) return "—";
  const digits = Math.max(0, Math.min(18, Math.trunc(decimals)));
  const fixed = value.toFixed(digits);
  const negative = fixed.startsWith("-");
  const body = negative ? fixed.slice(1) : fixed;
  const [whole, ...rest] = body.split(".");
  const grouped = whole.replace(/\B(?=(\d{3})+(?!\d))/g, ",");
  return `${negative ? "-" : ""}${grouped}${rest.length ? `.${rest.join(".")}` : ""}`;
}

/** Pad an exact decimal string to fixed price decimals without Number. */
export function formatGridPriceText(value: string, decimals: number): string {
  const digits = clampDecimals(decimals);
  const text = String(value ?? "").trim();
  if (!/^-?\d+(?:\.\d+)?$/.test(text)) return text || "—";
  const negative = text.startsWith("-");
  const [whole, fraction = ""] = (negative ? text.slice(1) : text).split(".");
  const padded = fraction.length >= digits ? fraction : fraction.padEnd(digits, "0");
  return `${negative ? "-" : ""}${whole}${digits > 0 ? `.${padded}` : ""}`;
}

/** Parse market-data `/md/klines` rows into chart bars and 24h stats. */
export function parseGridKlines(rows: unknown): GridMarketSnapshot {
  if (!Array.isArray(rows) || rows.length === 0) return EMPTY_GRID_MARKET;
  const bars: Bar[] = [];
  let open: number | null = null;
  let close: number | null = null;
  let high = Number.NEGATIVE_INFINITY;
  let low = Number.POSITIVE_INFINITY;
  let volumeBase = 0;
  let volumeQuote = 0;
  let hasVolumeBase = false;
  let hasVolumeQuote = false;
  for (const row of rows) {
    if (!Array.isArray(row) || row.length < 6) continue;
    const openMs = Number(row[0]);
    const values = [row[1], row[2], row[3], row[4]].map(Number);
    if (
      !Number.isFinite(openMs) ||
      openMs <= 0 ||
      !values.every((value) => Number.isFinite(value) && value > 0)
    ) {
      continue;
    }
    const [rowOpen, rowHigh, rowLow, rowClose] = values as [number, number, number, number];
    const volume = Number(row[5]);
    const quoteVolume = row.length > 7 ? Number(row[7]) : Number.NaN;
    bars.push({
      time: Math.floor(openMs / 1_000),
      open: rowOpen,
      high: rowHigh,
      low: rowLow,
      close: rowClose,
      volume: Number.isFinite(volume) && volume > 0 ? volume : 0,
      closed: String(row[11] ?? "") === "1",
    });
    open ??= rowOpen;
    close = rowClose;
    high = Math.max(high, rowHigh);
    low = Math.min(low, rowLow);
    if (Number.isFinite(volume) && volume > 0) {
      volumeBase += volume;
      hasVolumeBase = true;
    }
    if (Number.isFinite(quoteVolume) && quoteVolume > 0) {
      volumeQuote += quoteVolume;
      hasVolumeQuote = true;
    }
  }
  if (bars.length === 0 || open === null || close === null) return EMPTY_GRID_MARKET;
  bars.sort((left, right) => left.time - right.time);
  return {
    bars,
    stats: {
      lastPrice: close,
      changePct: open > 0 ? ((close - open) / open) * 100 : null,
      high: Number.isFinite(high) ? high : null,
      low: Number.isFinite(low) ? low : null,
      volumeBase: hasVolumeBase ? volumeBase : null,
      volumeQuote: hasVolumeQuote ? volumeQuote : null,
    },
  };
}

/** Whether a grid belongs in the live list (has working or resumable state). */
export function gridIsLiveStatus(status: string): boolean {
  return status === "active" || status === "armed" || status === "paused" || status === "stopping";
}

/** Authoritative drain/close progress for a grid batch. */
export function gridDrainStatus(
  grid: Pick<GridView, "status" | "fence_target" | "working_children">,
): GridDrainStatus | null {
  if (grid.status === "stopping") {
    const label =
      grid.fence_target === "close"
        ? "Closing"
        : grid.fence_target === "stop"
          ? "Stopping"
          : "Pausing";
    const children = grid.working_children;
    return {
      label,
      detail: `draining ${children} working ${children === 1 ? "child" : "children"}`,
      active: true,
    };
  }
  if (grid.status === "completed") {
    return { label: "Closed", detail: "position is flat", active: false };
  }
  return null;
}

export function groupGridAlerts(alerts: readonly GridAlert[]): GridAlertsByStrategy {
  const grouped: GridAlertsByStrategy = {};
  for (const alert of alerts) {
    const list = grouped[alert.strategyId] ?? [];
    const index = list.findIndex((row) => row.alertId === alert.alertId);
    if (index >= 0) list[index] = alert;
    else list.push(alert);
    grouped[alert.strategyId] = list;
  }
  return grouped;
}

export function applyGridAlertList(
  current: GridAlertsByStrategy,
  strategyId: number,
  alerts: readonly GridAlert[],
): GridAlertsByStrategy {
  const next = { ...current };
  if (alerts.length === 0) delete next[strategyId];
  else next[strategyId] = [...alerts];
  return next;
}

export function upsertGridAlert(
  current: GridAlertsByStrategy,
  alert: GridAlert,
): GridAlertsByStrategy {
  const list = current[alert.strategyId] ?? [];
  const index = list.findIndex((row) => row.alertId === alert.alertId);
  const next = [...list];
  if (index >= 0) next[index] = alert;
  else next.push(alert);
  return { ...current, [alert.strategyId]: next };
}

export function gridListFromSnapshot(snapshot: GridStreamSnapshot): GridListResponse {
  return {
    policy: snapshot.policy,
    target: snapshot.gridTarget,
    grids: [...snapshot.grids],
    seq: snapshot.ledgerSeq,
  };
}

export function replaceGridInList(
  current: GridListResponse,
  grid: GridView,
): GridListResponse {
  const grids = current.grids.filter((row) => row.strategy_id !== grid.strategy_id);
  grids.push(grid);
  grids.sort((left, right) => left.strategy_id - right.strategy_id);
  return { ...current, grids };
}

export function applyGridUpdate(
  current: GridListResponse,
  update: Pick<GridStreamUpdate, "grid" | "ledgerSeq" | "strategyId">,
): GridListResponse {
  const next = update.grid
    ? replaceGridInList(current, update.grid)
    : {
        ...current,
        grids: current.grids.filter(
          (row) => row.strategy_id !== update.strategyId,
        ),
      };
  return { ...next, seq: update.ledgerSeq };
}

export interface GridCreateBody {
  target: string;
  user_id: number;
  lower_price: string;
  upper_price: string;
  grid_count: number;
  quantity_per_grid: string;
  reference_price: string;
  take_profit_price?: string;
  stop_loss_price?: string;
  range_action: "pause" | "close";
}

export interface GridValidation {
  ok: boolean;
  errors: Partial<Record<keyof GridFormValues, string>>;
}

/** Rules implied by a target's symbol config, or null before metadata loads. */
export function gridRules(target: GridTarget | null | undefined): GridRules | null {
  if (!target) return null;
  return {
    priceTick: target.price_tick,
    priceDecimals: target.price_decimals,
    quantityStep: target.quantity_step,
    quantityDecimals: target.quantity_decimals,
  };
}

/** Builds create-form defaults from the BFF's target metadata suggestions. */
export function defaultsForTarget(target: GridTarget | null | undefined): GridFormValues {
  if (!target) return { ...EMPTY_GRID_FORM };
  return {
    ...EMPTY_GRID_FORM,
    lowerPrice: target.suggested_lower ?? "",
    upperPrice: target.suggested_upper ?? "",
    referencePrice: target.suggested_reference ?? "",
    quantityPerGrid: target.suggested_quantity ?? "",
  };
}

function priceOk(value: string, rules: GridRules): boolean {
  const text = value.trim();
  if (!/^\d+(\.\d+)?$/.test(text)) return false;
  const parsed = decimalParts(text);
  if (!parsed || parsed.scale > rules.priceDecimals) return false;
  return isMultipleOfStep(text, rules.priceTick);
}

function quantityOk(value: string, rules: GridRules): boolean {
  const text = value.trim();
  if (!/^\d+(\.\d+)?$/.test(text)) return false;
  const parsed = decimalParts(text);
  if (!parsed || parsed.scale > rules.quantityDecimals) return false;
  return isMultipleOfStep(text, rules.quantityStep);
}

/** Exact client-side validation against the target's tick and lot rules. */
export function validateGridForm(form: GridFormValues, rules: GridRules): GridValidation {
  const errors: Partial<Record<keyof GridFormValues, string>> = {};
  if (!priceOk(form.lowerPrice, rules)) {
    errors.lowerPrice = `lower price must align to the ${rules.priceTick} tick`;
  }
  if (!priceOk(form.upperPrice, rules)) {
    errors.upperPrice = `upper price must align to the ${rules.priceTick} tick`;
  }
  if (!errors.lowerPrice && !errors.upperPrice) {
    if (compareDecimalStrings(form.lowerPrice, form.upperPrice) >= 0) {
      errors.upperPrice = "upper price must be above lower price";
    }
  }
  if (!priceOk(form.referencePrice, rules)) {
    errors.referencePrice = `reference must align to the ${rules.priceTick} tick`;
  } else if (!errors.lowerPrice && !errors.upperPrice) {
    if (compareDecimalStrings(form.referencePrice, form.lowerPrice) <= 0) {
      errors.referencePrice = "reference must be inside the band (above lower)";
    } else if (compareDecimalStrings(form.referencePrice, form.upperPrice) >= 0) {
      errors.referencePrice = "reference must be inside the band (below upper)";
    }
  }
  if (!/^\d+$/.test(form.gridCount.trim())) {
    errors.gridCount = "grid count must be a whole number";
  } else {
    const count = Number(form.gridCount);
    if (count < 1 || count > GRID_MAX_GRID_COUNT) {
      errors.gridCount = `grid count must be between 1 and ${GRID_MAX_GRID_COUNT}`;
    } else if (!errors.lowerPrice && !errors.upperPrice) {
      const steps = tickSpan(form.lowerPrice, form.upperPrice, rules);
      if (steps < BigInt(count + 1)) {
        errors.gridCount = `band is too narrow for ${count} levels at the ${rules.priceTick} tick`;
      }
    }
  }
  if (!quantityOk(form.quantityPerGrid, rules)) {
    errors.quantityPerGrid = `quantity must be a multiple of ${rules.quantityStep}`;
  } else if (compareDecimalStrings(form.quantityPerGrid, rules.quantityStep) < 0) {
    errors.quantityPerGrid = `quantity must be at least ${rules.quantityStep}`;
  }
  if (form.takeProfitPrice.trim()) {
    if (!priceOk(form.takeProfitPrice, rules)) {
      errors.takeProfitPrice = `take profit must align to the ${rules.priceTick} tick`;
    } else if (!errors.referencePrice && compareDecimalStrings(form.takeProfitPrice, form.referencePrice) <= 0) {
      errors.takeProfitPrice = "take profit must be above the reference price for a long grid";
    }
  }
  if (form.stopLossPrice.trim()) {
    if (!priceOk(form.stopLossPrice, rules)) {
      errors.stopLossPrice = `stop loss must align to the ${rules.priceTick} tick`;
    } else if (!errors.referencePrice && compareDecimalStrings(form.stopLossPrice, form.referencePrice) >= 0) {
      errors.stopLossPrice = "stop loss must be below the reference price for a long grid";
    }
  }
  return { ok: Object.keys(errors).length === 0, errors };
}

/** Number of whole price ticks between lower and upper. */
function tickSpan(lower: string, upper: string, rules: GridRules): bigint {
  const lowerParts = decimalParts(lower.trim());
  const upperParts = decimalParts(upper.trim());
  const tickParts = decimalParts(rules.priceTick);
  if (!lowerParts || !upperParts || !tickParts || tickParts.digits <= 0n) return 0n;
  const scale = Math.max(lowerParts.scale, upperParts.scale, tickParts.scale);
  const toScale = (parts: { digits: bigint; scale: number }) =>
    parts.digits * 10n ** BigInt(scale - parts.scale);
  const span = toScale(upperParts) - toScale(lowerParts);
  if (span <= 0n) return 0n;
  return span / toScale(tickParts);
}

/** Builds the JSON body accepted by `POST /api/v1/grids`. */
export function buildGridCreateBody(
  target: string,
  userId: number,
  form: GridFormValues,
): GridCreateBody {
  const body: GridCreateBody = {
    target,
    user_id: userId,
    lower_price: form.lowerPrice.trim(),
    upper_price: form.upperPrice.trim(),
    grid_count: Number(form.gridCount),
    quantity_per_grid: form.quantityPerGrid.trim(),
    reference_price: form.referencePrice.trim(),
    range_action: form.rangeAction,
  };
  if (form.takeProfitPrice.trim()) body.take_profit_price = form.takeProfitPrice.trim();
  if (form.stopLossPrice.trim()) body.stop_loss_price = form.stopLossPrice.trim();
  return body;
}

/** The editable risk fields for one live strategy. */
export function gridRiskDraftFrom(grid: GridView): GridRiskFormValues {
  return {
    takeProfitPrice: grid.take_profit_price ?? "",
    stopLossPrice: grid.stop_loss_price ?? "",
    rangeAction:
      grid.range_action === "close"
        ? "close"
        : grid.range_action === "pause"
          ? "pause"
          : "",
  };
}

function sameOptionalDecimal(left: string, right: string | null): boolean {
  const a = left.trim();
  const b = (right ?? "").trim();
  if (!a || !b) return !a && !b;
  return compareDecimalStrings(a, b) === 0;
}

/** Whether the edit form still matches the authoritative grid. */
export function gridRiskDraftMatches(
  draft: GridRiskFormValues,
  grid: GridView,
): boolean {
  return (
    sameOptionalDecimal(draft.takeProfitPrice, grid.take_profit_price) &&
    sameOptionalDecimal(draft.stopLossPrice, grid.stop_loss_price) &&
    (draft.rangeAction || null) === (grid.range_action ?? null)
  );
}

export interface GridRiskValidation {
  ok: boolean;
  errors: Partial<Record<"takeProfitPrice" | "stopLossPrice" | "rangeAction", string>>;
}

/** Exact client-side validation for editable TP/SL fields. */
export function validateGridRiskDraft(
  draft: GridRiskFormValues,
  rules: GridRules,
  referencePrice: string | null,
  mode: "long" | "short" | "neutral" = "long",
): GridRiskValidation {
  const errors: GridRiskValidation["errors"] = {};
  const reference = referencePrice?.trim() || null;
  const short = mode === "short";
  const takeProfit = draft.takeProfitPrice.trim();
  if (takeProfit) {
    if (!priceOk(takeProfit, rules)) {
      errors.takeProfitPrice = `take profit must align to the ${rules.priceTick} tick`;
    } else if (
      reference &&
      (short
        ? compareDecimalStrings(takeProfit, reference) >= 0
        : compareDecimalStrings(takeProfit, reference) <= 0)
    ) {
      errors.takeProfitPrice = short
        ? "take profit must be below the reference price for a short grid"
        : "take profit must be above the reference price for a long grid";
    }
  }
  const stopLoss = draft.stopLossPrice.trim();
  if (stopLoss) {
    if (!priceOk(stopLoss, rules)) {
      errors.stopLossPrice = `stop loss must align to the ${rules.priceTick} tick`;
    } else if (
      reference &&
      (short
        ? compareDecimalStrings(stopLoss, reference) <= 0
        : compareDecimalStrings(stopLoss, reference) >= 0)
    ) {
      errors.stopLossPrice = short
        ? "stop loss must be above the reference price for a short grid"
        : "stop loss must be below the reference price for a long grid";
    }
  }
  if (draft.rangeAction && draft.rangeAction !== "pause" && draft.rangeAction !== "close") {
    errors.rangeAction = "range action must be pause, close or disabled";
  }
  return { ok: Object.keys(errors).length === 0, errors };
}

export function gridRiskReference(grid: GridView): string | null {
  return grid.reference_price ?? grid.start_trigger_price ?? null;
}

/** JSON body for `PATCH /api/v1/grids/{id}`; blank fields explicitly clear. */
export function buildGridRiskUpdateBody(
  target: string,
  userId: number,
  grid: GridView,
  draft: GridRiskFormValues,
): GridRiskUpdateBody {
  return {
    target,
    user_id: userId,
    expected_revision: grid.revision,
    take_profit_price: draft.takeProfitPrice.trim() || null,
    stop_loss_price: draft.stopLossPrice.trim() || null,
    range_action: draft.rangeAction || null,
  };
}

export function gridStatusLabel(status: string): string {
  switch (status) {
    case "armed":
      return "Armed";
    case "active":
      return "Active";
    case "paused":
      return "Paused";
    case "stopping":
      return "Stopping";
    case "stopped":
      return "Stopped";
    case "completed":
      return "Completed";
    case "liquidated":
      return "Liquidated";
    case "expired":
      return "Expired";
    case "failed":
      return "Failed";
    default:
      return status || "Unknown";
  }
}

export function gridStatusTone(status: string): "good" | "warn" | "bad" | "muted" {
  switch (status) {
    case "active":
      return "good";
    case "armed":
    case "paused":
    case "stopping":
      return "warn";
    case "stopped":
    case "completed":
      return "muted";
    default:
      return "bad";
  }
}

/** Whether a lifecycle action is enabled for the current grid status. */
export function canRunGridAction(status: string, action: GridAction): boolean {
  switch (action) {
    case "pause":
    case "close":
      return status === "active" || status === "paused";
    case "stop":
      return status === "active" || status === "armed" || status === "paused";
    case "resume":
      return status === "paused";
  }
}


/** Stable label for a managed child order state. */
export function gridOrderStateLabel(state: string): string {
  switch (state) {
    case "pending_submit":
      return "Pending submit";
    case "open":
      return "Open";
    case "partially_filled":
      return "Partially filled";
    case "filled":
      return "Filled";
    case "cancelled":
      return "Cancelled";
    case "rejected":
      return "Rejected";
    case "expired":
      return "Expired";
    case "unknown":
      return "Unknown";
    default:
      return state || "Unknown";
  }
}

export function gridOrderIsTerminal(state: string): boolean {
  return state === "filled" || state === "cancelled" || state === "rejected" || state === "expired";
}

function clampDecimals(decimals: number): number {
  if (!Number.isFinite(decimals)) return 2;
  return Math.max(0, Math.min(18, Math.trunc(decimals)));
}

function fixedInput(value: number, decimals: number): string {
  return value.toFixed(clampDecimals(decimals));
}

/** Snaps a numeric price to the target's exact tick for chart drag controls. */
export function snapGridPrice(
  rawPrice: number,
  tick: string,
  decimals: number,
): { value: number; text: string } | null {
  const tickSize = Number(tick);
  if (!Number.isFinite(rawPrice) || !Number.isFinite(tickSize) || tickSize <= 0) return null;
  const snapped = Math.round(rawPrice / tickSize) * tickSize;
  const text = fixedInput(snapped, decimals);
  const value = Number(text);
  if (!Number.isFinite(value) || value <= 0) return null;
  return { value, text };
}

/**
 * Snaps one dragged chart bound while keeping the band valid and tick-aligned.
 * Returns exact fixed-decimal input strings for the ticket.
 */
export function adjustGridRange(
  lower: number,
  upper: number,
  edge: "lower" | "upper",
  rawPrice: number,
  tick: string,
  decimals: number,
): { lower: string; upper: string } | null {
  const tickSize = Number(tick);
  if (!Number.isFinite(lower) || !Number.isFinite(upper) || upper <= lower) return null;
  if (!Number.isFinite(tickSize) || tickSize <= 0) return null;
  const snapped = snapGridPrice(rawPrice, tick, decimals);
  if (!snapped) return null;
  let nextLower = lower;
  let nextUpper = upper;
  if (edge === "lower") {
    const maxLower = snapGridPrice(upper - tickSize, tick, decimals);
    if (!maxLower || maxLower.value <= 0) return null;
    nextLower = Math.min(snapped.value, maxLower.value);
  } else {
    const minUpper = snapGridPrice(lower + tickSize, tick, decimals);
    if (!minUpper) return null;
    nextUpper = Math.max(snapped.value, minUpper.value);
  }
  if (nextLower <= 0 || nextUpper <= nextLower) return null;
  return {
    lower: fixedInput(nextLower, decimals),
    upper: fixedInput(nextUpper, decimals),
  };
}

/** Keyboard tick nudge for the chart range handles. */
export function nudgeGridRange(
  lower: number,
  upper: number,
  edge: "lower" | "upper",
  ticks: number,
  tick: string,
  decimals: number,
): { lower: string; upper: string } | null {
  const tickSize = Number(tick);
  if (!Number.isFinite(tickSize) || tickSize <= 0 || !Number.isInteger(ticks)) return null;
  const base = edge === "lower" ? lower : upper;
  return adjustGridRange(lower, upper, edge, base + ticks * tickSize, tick, decimals);
}

/**
 * Legacy detector for generic private desk frames that invalidate grid state.
 * The Grid workspace now consumes the dedicated GRID_* projection.
 */
export function gridLiveFrameAction(frame: unknown): "refresh" | "ignore" {
  if (!frame || typeof frame !== "object") return "ignore";
  const value = frame as Record<string, unknown>;
  const event = typeof value.e === "string" ? value.e : "";
  if (event === "executionReport" || event === "ORDER_TRADE_UPDATE" || event === "ACCOUNT_UPDATE") {
    return "refresh";
  }
  const type = typeof value.type === "string" ? value.type : "";
  if (type === "assets" || type === "resync") return "refresh";
  return "ignore";
}

/** Client transfer id reused across retries of one add/take request. */
export function newGridTransferId(strategyId: number): string {
  const random =
    typeof globalThis.crypto !== "undefined" && "randomUUID" in globalThis.crypto
      ? globalThis.crypto.randomUUID().replaceAll("-", "").slice(0, 12)
      : Math.random().toString(36).slice(2, 14);
  return `grid-${strategyId}-${Date.now()}-${random}`;
}

export function shortGridId(id: string, visible = 8): string {
  const text = String(id ?? "");
  if (text.length <= visible * 2) return text;
  return `…${text.slice(-visible)}`;
}

/** Signed decimal class for PnL/price cells without treating zero as colored. */
export function pnlTone(value: string): "" | "buy" | "sell" {
  const parsed = Number(value);
  if (!Number.isFinite(parsed) || parsed === 0) return "";
  return parsed > 0 ? "buy" : "sell";
}

const TIMEOUT_MS = 8000;

async function requestJSON<T>(url: string, options: RequestInit = {}): Promise<T> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), TIMEOUT_MS);
  try {
    const response = await fetch(url, {
      ...options,
      signal: controller.signal,
      headers: { "Content-Type": "application/json", ...(options.headers ?? {}) },
    });
    const body = (await response.json().catch(() => null)) as
      | (T & { error?: { message?: string }; message?: string })
      | null;
    if (!response.ok) {
      const message = body?.error?.message ?? body?.message ?? `${response.status} ${response.statusText}`;
      throw new GridApiError(message, response.status);
    }
    return body as T;
  } finally {
    clearTimeout(timer);
  }
}

export class GridApiError extends Error {
  status: number;
  constructor(message: string, status: number) {
    super(message);
    this.status = status;
  }
}

function postGridJSON<T>(url: string, body: unknown): Promise<T> {
  return requestJSON<T>(url, {
    method: "POST",
    headers: { "X-Demo-Action": "submit" },
    body: JSON.stringify(body),
  });
}

export function getGrids(target: string, userId: number): Promise<GridListResponse> {
  const params = new URLSearchParams({ user_id: String(userId) });
  if (target) params.set("target", target);
  return requestJSON<GridListResponse>(`/api/v1/grids?${params.toString()}`);
}

export function createGrid(body: GridCreateBody): Promise<GridView> {
  return postGridJSON<GridView>("/api/v1/grids", body);
}

export function runGridAction(
  target: string,
  userId: number,
  strategyId: number,
  action: GridAction,
): Promise<GridView> {
  return postGridJSON<GridView>(`/api/v1/grids/${strategyId}/${action}`, {
    target,
    user_id: userId,
  });
}

export function updateGridRisk(
  strategyId: number,
  body: GridRiskUpdateBody,
): Promise<GridView> {
  return requestJSON<GridView>(`/api/v1/grids/${strategyId}`, {
    method: "PATCH",
    headers: { "X-Demo-Action": "submit" },
    body: JSON.stringify(body),
  });
}

export function transferGridFunds(
  target: string,
  userId: number,
  strategyId: number,
  direction: GridFundsDirection,
  asset: string,
  amount: string,
  clientTransferId?: string,
): Promise<GridView> {
  return postGridJSON<GridView>(`/api/v1/grids/${strategyId}/funds/${direction}`, {
    target,
    user_id: userId,
    asset,
    amount: amount.trim(),
    ...(clientTransferId ? { client_transfer_id: clientTransferId } : {}),
  });
}

export function setGridPolicy(
  target: string,
  userId: number,
  enabled: boolean,
): Promise<GridPolicy> {
  return postGridJSON<GridPolicy>("/api/v1/grids/policy", {
    target,
    user_id: userId,
    enabled,
  });
}


function gridStrategyParams(target: string, userId: number, extra: Record<string, string | undefined | null> = {}): string {
  const params = new URLSearchParams({ target, user_id: String(userId) });
  for (const [key, value] of Object.entries(extra)) {
    if (value !== undefined && value !== null && value !== "") params.set(key, value);
  }
  return params.toString();
}

export function getGridDetail(
  target: string,
  userId: number,
  strategyId: number,
): Promise<GridDetail> {
  return requestJSON<GridDetail>(
    `/api/v1/grids/${strategyId}?${gridStrategyParams(target, userId)}`,
  );
}

export function getGridOrders(
  target: string,
  userId: number,
  strategyId: number,
  options: {
    level?: number | null;
    side?: string | null;
    state?: string | null;
    beforeSeq?: number | null;
    beforeOrderId?: string | null;
    limit?: number;
  } = {},
): Promise<GridOrderPage> {
  return requestJSON<GridOrderPage>(
    `/api/v1/grids/${strategyId}/orders?${gridStrategyParams(target, userId, {
      level: options.level !== null && options.level !== undefined ? String(options.level) : null,
      side: options.side,
      state: options.state,
      before_seq: options.beforeSeq !== null && options.beforeSeq !== undefined ? String(options.beforeSeq) : null,
      before_order_id: options.beforeOrderId,
      limit: options.limit ? String(options.limit) : undefined,
    })}`,
  );
}

export function getGridFills(
  target: string,
  userId: number,
  strategyId: number,
  options: { beforeTradeId?: number | null; limit?: number } = {},
): Promise<GridFillPage> {
  return requestJSON<GridFillPage>(
    `/api/v1/grids/${strategyId}/fills?${gridStrategyParams(target, userId, {
      before_trade_id:
        options.beforeTradeId !== null && options.beforeTradeId !== undefined
          ? String(options.beforeTradeId)
          : null,
      limit: options.limit ? String(options.limit) : undefined,
    })}`,
  );
}

export function getGridPnl(
  target: string,
  userId: number,
  strategyId: number,
  markPrice?: string | null,
): Promise<GridPnl> {
  return requestJSON<GridPnl>(
    `/api/v1/grids/${strategyId}/pnl?${gridStrategyParams(target, userId, {
      mark_price: markPrice,
    })}`,
  );
}

export function getGridTransfers(
  target: string,
  userId: number,
  strategyId: number,
  options: { beforeSeq?: number | null; limit?: number } = {},
): Promise<GridTransferPage> {
  return requestJSON<GridTransferPage>(
    `/api/v1/grids/${strategyId}/transfers?${gridStrategyParams(target, userId, {
      before_seq:
        options.beforeSeq !== null && options.beforeSeq !== undefined
          ? String(options.beforeSeq)
          : null,
      limit: options.limit ? String(options.limit) : undefined,
    })}`,
  );
}
