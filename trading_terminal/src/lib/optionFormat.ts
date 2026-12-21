// Display helpers for option Fixed decimals, IVs, Greeks and expiry times.

import { formatAmount, formatAmountCompact } from "./format";
import { formatContractDate, formatLocalDateTime } from "./time";

export function numberValue(value: string | number | null | undefined): number {
  if (value === null || value === undefined) return Number.NaN;
  if (typeof value === "string" && value.trim() === "") return Number.NaN;
  const parsed = Number(value);
  return Number.isFinite(parsed) ? parsed : Number.NaN;
}

export function fixed(value: string | null | undefined, fraction = 4): string {
  if (!value) return "—";
  return formatAmountCompact(value, fraction);
}

export function fixedExact(value: string | null | undefined, fraction = 2): string {
  if (!value) return "—";
  return formatAmount(value.includes(".") ? trimFraction(value, fraction) : value);
}

function trimFraction(value: string, fraction: number): string {
  const negative = value.startsWith("-");
  const [whole, frac = ""] = (negative ? value.slice(1) : value).split(".");
  const kept = frac.slice(0, fraction).replace(/0+$/, "");
  return `${negative ? "-" : ""}${whole}${kept ? `.${kept}` : ""}`;
}

export function usd(value: string | number | null | undefined, fraction = 2): string {
  const parsed = numberValue(value);
  if (!Number.isFinite(parsed)) return "—";
  return parsed.toLocaleString("en-US", {
    minimumFractionDigits: fraction,
    maximumFractionDigits: fraction,
  });
}

export function usdCompact(value: string | number | null | undefined): string {
  const parsed = numberValue(value);
  if (!Number.isFinite(parsed)) return "—";
  const magnitude = Math.abs(parsed);
  if (magnitude >= 1_000_000_000) return `${(parsed / 1_000_000_000).toFixed(2)}B`;
  if (magnitude >= 1_000_000) return `${(parsed / 1_000_000).toFixed(2)}M`;
  if (magnitude >= 1_000) return `${(parsed / 1_000).toFixed(2)}K`;
  return parsed.toLocaleString("en-US", { maximumFractionDigits: 2 });
}

/** IV/premium rates are decimal fractions (`0.25` → `25.00%`). */
export function percent(value: string | number | null | undefined, digits = 2): string {
  const parsed = numberValue(value);
  if (!Number.isFinite(parsed)) return "—";
  return `${(parsed * 100).toFixed(digits)}%`;
}

/**
 * A bid/ask IV belongs to that orderbook side: without a positive side price
 * (or a positive solved IV) the cell must render "—", not the mark IV.
 */
export function sideIv(
  price: string | number | null | undefined,
  iv: string | number | null | undefined,
): string | null {
  const quote = numberValue(price);
  if (!(quote > 0)) return null;
  const value = numberValue(iv);
  if (!(value > 0)) return null;
  return String(iv);
}

export function ratio(value: string | number | null | undefined, digits = 2): string {
  const parsed = numberValue(value);
  if (!Number.isFinite(parsed)) return "—";
  return parsed.toFixed(digits);
}

export interface GreekFormatOptions {
  /** Show per-contract values (`×100`) instead of per-share decimals. */
  perContract?: boolean;
  /** Contract multiplier used to convert per-contract Greeks to per-share. */
  multiplier?: number;
}

function greekMultiplier(options: GreekFormatOptions): number {
  const multiplier = Number(options.multiplier ?? 100);
  return Number.isFinite(multiplier) && multiplier > 0 ? multiplier : 100;
}

/**
 * Format a contract Greek. By default values are normalized to Binance-style
 * per-share decimals (the ledger carries per-contract values scaled by the
 * contract multiplier); `perContract: true` keeps the raw per-contract value.
 */
export function greek(
  value: string | null | undefined,
  options: GreekFormatOptions = {},
): string {
  const parsed = numberValue(value);
  if (!Number.isFinite(parsed)) return "—";
  const perContract = options.perContract === true;
  const shown = perContract ? parsed : parsed / greekMultiplier(options);
  const magnitude = Math.abs(shown);
  if (perContract) {
    if (magnitude >= 1000) return shown.toFixed(0);
    if (magnitude >= 1) return shown.toFixed(2);
    return shown.toFixed(4);
  }
  if (magnitude === 0 || magnitude >= 0.01) return shown.toFixed(4);
  return shown.toFixed(6);
}

/** Tooltip showing both per-share and per-contract values with their units. */
export function greekTitle(
  label: string,
  value: string | null | undefined,
  options: GreekFormatOptions = {},
): string | undefined {
  if (!Number.isFinite(numberValue(value))) return undefined;
  const multiplier = greekMultiplier(options);
  return `${label} ${greek(value, { perContract: false, multiplier })} per share · ${greek(value, { perContract: true, multiplier })} per contract (×${multiplier})`;
}

export function expiryLabel(ts: number): string {
  if (!ts) return "—";
  // Contract expiry is a UTC calendar date (the date is encoded in the symbol).
  return formatContractDate(ts);
}

export function expiryTabLabel(ts: number): string {
  if (!ts) return "—";
  const date = new Date(ts);
  return `${String(date.getUTCMonth() + 1).padStart(2, "0")}-${String(date.getUTCDate()).padStart(2, "0")}`;
}

export function countdown(target: number, now = Date.now()): string {
  if (!target || !Number.isFinite(target)) return "—";
  const remaining = target - now;
  if (remaining <= 0) return "expired";
  const total = Math.floor(remaining / 1000);
  const days = Math.floor(total / 86400);
  const hours = Math.floor((total % 86400) / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  return `${days}d ${String(hours).padStart(2, "0")}:${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
}

export function timestamp(ms: number | null | undefined): string {
  if (!ms || !Number.isFinite(ms) || ms <= 0) return "—";
  return formatLocalDateTime(ms);
}

export function orderStateLabel(state: string): string {
  return state
    .replaceAll("_", " ")
    .replace(/([a-z])([A-Z])/g, "$1 $2")
    .replace(/\b\w/g, (letter) => letter.toUpperCase());
}

export function optionSideLabel(right: string): string {
  return right.toLowerCase() === "call" ? "CALL" : "PUT";
}

export function signed(value: string | number, fraction = 2): string {
  const parsed = numberValue(value);
  if (!Number.isFinite(parsed)) return "—";
  return `${parsed >= 0 ? "+" : ""}${parsed.toFixed(fraction)}`;
}


/** IV display: intrinsic-fallback rows have no meaningful implied vol. */
export function ivLabel(value: string | number | null | undefined, delta?: string | number | null): string {
  const parsed = numberValue(value);
  if (!Number.isFinite(parsed) || parsed <= 0) return "—";
  const d = numberValue(delta);
  if (Number.isFinite(d) && Math.abs(d) >= 0.999 && parsed < 0.001) return "—";
  return percent(parsed);
}

/** Effective leverage: very small ratios are informative only as <0.01x. */
export function leverageLabel(value: string | number | null | undefined): string {
  const parsed = numberValue(value);
  if (!Number.isFinite(parsed) || parsed <= 0) return "—";
  if (parsed < 0.01) return "<0.01x";
  return `${parsed.toFixed(2)}x`;
}
