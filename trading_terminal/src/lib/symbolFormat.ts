// Symbol-defined display precision shared by the order book, tape, orders and
// contract stats. The engine treats price and quantity as exact decimal
// strings; these helpers never route a displayed value through `Number`.

import type { SymbolConfig, SymbolInfo } from "./types";
import {
  decimalPlaces,
  formatDecimal,
  multiplyDecimalByInt,
  roundDecimalToStep,
} from "./decimal";
import { formatAmount } from "./format";

export interface SymbolDisplay {
  priceTick?: string | null;
  priceDecimals?: number | null;
  quantityStep?: string | null;
  quantityDecimals?: number | null;
  quoteDecimals?: number | null;
}

export function displayForConfig(config: SymbolConfig | null | undefined): SymbolDisplay {
  if (!config) return {};
  return {
    priceTick: config.price_tick,
    priceDecimals: config.price_decimals,
    quantityStep: config.base_lot,
    quantityDecimals: config.base_asset.decimals,
    quoteDecimals: config.quote_asset.decimals,
  };
}

/** Feed-only fallback from `/md/info` while the desk snapshot is loading. */
export function displayForInfo(info: SymbolInfo | null | undefined): SymbolDisplay {
  if (!info) return {};
  return {
    priceTick: info.price_tick,
    priceDecimals: info.price_decimals,
    quantityStep: info.quantity_step,
    quantityDecimals: info.quantity_decimals,
  };
}

/** Option contract precision (price tick, contract quantity step, USD quote). */
export function displayForOptionContract(
  contract: { priceTick?: string | null; qtyStep?: string | null } | null | undefined,
): SymbolDisplay {
  if (!contract) return { quantityDecimals: 0, quoteDecimals: 2 };
  return {
    priceTick: contract.priceTick,
    quantityStep: contract.qtyStep,
    quantityDecimals: 0,
    quoteDecimals: 2,
  };
}

function clampDecimals(value: number | null | undefined, fallback: number): number {
  if (value === null || value === undefined || !Number.isFinite(value)) return fallback;
  return Math.max(0, Math.min(18, Math.trunc(value)));
}

export function pricePrecision(display: SymbolDisplay, sample?: string | null): number {
  const configured = decimalPlaces(display.priceTick) ?? display.priceDecimals;
  if (configured !== null && configured !== undefined) return clampDecimals(configured, 2);
  const observed = sample ? decimalPlaces(sample) : null;
  if (observed !== null && observed > 0) return clampDecimals(observed, 18);
  return 2;
}

export function quantityPrecision(display: SymbolDisplay): number {
  return clampDecimals(
    decimalPlaces(display.quantityStep) ?? display.quantityDecimals,
    8,
  );
}

function roundedToStep(
  value: string,
  step: string | null | undefined,
  fallbackDecimals: number,
): string {
  if (step && step.trim() !== "") {
    const rounded = roundDecimalToStep(value, step);
    if (rounded !== null) return rounded;
  }
  return formatDecimal(value, fallbackDecimals, false);
}

/** Fixed price precision with thousands separators, e.g. `1.25176`. */
export function formatSymbolPrice(
  value: string | null | undefined,
  display: SymbolDisplay,
): string {
  if (value === null || value === undefined || value.trim() === "") return "—";
  const precision = pricePrecision(display, value);
  const rounded = roundedToStep(value, display.priceTick, precision);
  return formatAmount(formatDecimal(rounded, precision, false));
}

/** Quantity at the base-lot/asset precision, trailing zeros trimmed. */
export function formatSymbolQuantity(
  value: string | null | undefined,
  display: SymbolDisplay,
): string {
  if (value === null || value === undefined || value.trim() === "") return "—";
  const precision = quantityPrecision(display);
  const rounded = roundedToStep(value, display.quantityStep, precision);
  return formatAmount(formatDecimal(rounded, precision, true));
}

/** Quote-denominated values use the quote asset's settlement precision. */
export function formatSymbolQuote(
  value: string | null | undefined,
  display: SymbolDisplay,
): string {
  if (value === null || value === undefined || value.trim() === "") return "—";
  const precision = clampDecimals(display.quoteDecimals, 2);
  return formatAmount(formatDecimal(value, precision, true));
}

/** Step label for the order-book precision menu (`0.00001` → `0.00001`). */
export function priceBucketStep(tick: string, factor: number): string | null {
  if (!tick.trim()) return null;
  const scaled = multiplyDecimalByInt(tick, factor);
  return scaled;
}
