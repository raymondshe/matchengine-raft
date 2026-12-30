// Spot grid MVP client and pure validation helpers.
//
// Grids run on existing spot targets (for example GBP/USD and SPYI/USD). The
// BFF returns each target's actual base/quote assets, price tick and lot step
// from the replicated symbol config; validation below uses those rules with
// exact BigInt decimal checks rather than `Number`.

import { compareDecimalStrings, decimalParts, isMultipleOfStep } from "./decimal";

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
  range_action: string | null;
  working_children: number;
  funds: GridFunds[];
  created_ts_ms: number;
  updated_seq: number;
  terminal_seq: number | null;
}

export interface GridPolicy {
  enabled: boolean;
  max_grids_per_user: number;
  max_children_per_grid: number;
  max_active_grids: number;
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

export function transferGridFunds(
  target: string,
  userId: number,
  strategyId: number,
  direction: GridFundsDirection,
  asset: string,
  amount: string,
): Promise<GridView> {
  return postGridJSON<GridView>(`/api/v1/grids/${strategyId}/funds/${direction}`, {
    target,
    user_id: userId,
    asset,
    amount: amount.trim(),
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
