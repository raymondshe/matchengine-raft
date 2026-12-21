// Pure option-ticket helpers shared by the chain page and its tests.

import { decimalParts } from "./decimal";
import type { OptionChainRow, OptionSide } from "./options";

export interface OptionDeepLink {
  underlying: string | null;
  expiry: number | "all" | null;
  contract: number | null;
  tab: string | null;
}

function positiveNumber(raw: string | null): number | null {
  if (!raw) return null;
  const value = Number(raw);
  return Number.isFinite(value) && value > 0 ? value : null;
}

/**
 * Parse the chain page's deep-link query without touching `window`, so the
 * same rules apply to a copied URL and to a test.
 */
export function parseOptionDeepLink(search: string): OptionDeepLink {
  const params = new URLSearchParams(search);
  const expiry = params.get("expiry");
  return {
    underlying: params.get("underlying"),
    expiry: expiry === "all" ? "all" : positiveNumber(expiry),
    contract: positiveNumber(params.get("contract")),
    tab: params.get("tab"),
  };
}

/**
 * Resolve the contract named by a deep link without letting a cross-expiry
 * contract silently override an explicit `expiry` query parameter. A null
 * result leaves the page free to select the nearest row for the requested
 * expiry.
 */
export function deepLinkedOptionRow(
  rows: readonly OptionChainRow[],
  contract: number | null,
  expiry: number | "all" | null,
): OptionChainRow | null {
  if (contract === null) return null;
  return (
    rows.find(
      (row) =>
        row.contract === contract &&
        (expiry === null || expiry === "all" || row.expiryTs === expiry),
    ) ?? null
  );
}

/**
 * True when an explicit selection names a contract that is not in the live
 * chain and has no selected row. The page must keep that selection blocked
 * instead of retargeting the ticket to the nearest live contract.
 */
export function optionSelectionBlocked(
  rows: readonly OptionChainRow[],
  selectionContract: number | null,
  hasSelectedRow: boolean,
): boolean {
  if (selectionContract === null || hasSelectedRow) return false;
  return !rows.some((row) => row.contract === selectionContract);
}

/** Return the trimmed value only when it is a finite positive price. */
export function positivePrice(value: string | number | null | undefined): string {
  if (value === null || value === undefined) return "";
  const text = String(value).trim();
  if (!text) return "";
  const parsed = Number(text);
  return Number.isFinite(parsed) && parsed > 0 ? text : "";
}

/** First positive candidate; empty/zero/negative/NaN prices count as unset. */
export function firstPositivePrice(
  ...values: Array<string | number | null | undefined>
): string {
  for (const value of values) {
    const positive = positivePrice(value);
    if (positive) return positive;
  }
  return "";
}

/**
 * Pick the nearest-strike call row for an expiry once a positive live
 * underlying mark exists. Returns null without a mark so first paint can defer
 * selection instead of centering on a median-strike fallback.
 */
export function nearestOptionRow(
  rows: readonly OptionChainRow[],
  expiry: number | "all",
  underlyingMark: number,
): OptionChainRow | null {
  if (!Number.isFinite(underlyingMark) || underlyingMark <= 0) return null;
  const scoped = expiry === "all" ? rows : rows.filter((row) => row.expiryTs === expiry);
  const calls = scoped.filter((row) => row.option_side === "CALL");
  const choices = calls.length > 0 ? calls : scoped;
  if (choices.length === 0) return null;
  let best = choices[0];
  let distance = Number.POSITIVE_INFINITY;
  for (const row of choices) {
    const strike = Number(row.strike);
    if (!Number.isFinite(strike)) continue;
    const next = Math.abs(strike - underlyingMark);
    if (next < distance) {
      distance = next;
      best = row;
    }
  }
  return best;
}

/**
 * Initial ticket price from the live chain row: the side's quoted price first,
 * then the pricer mark and optional BFF fallback mark. `<= 0` values are unset.
 */
export function optionSeedPrice(
  row: Pick<OptionChainRow, "bid" | "ask" | "mark" | "last"> | null | undefined,
  side: OptionSide,
  fallbackMark?: string | null,
): string {
  const sidePrice = row ? (side === "Buy" ? row.ask : row.bid) : null;
  return firstPositivePrice(
    sidePrice,
    row?.mark,
    fallbackMark,
    row?.last,
    row?.ask,
    row?.bid,
  );
}

export interface OptionReduceOnlyState {
  allowed: boolean;
  size: number;
  closable: number;
  reason: string | null;
}

/**
 * A reduce-only quote/order needs an open position on the opposite side and a
 * volume within the position. Treat flat/wrong-side/over-sized closes as
 * unavailable before calling the ledger so the ticket never polls a 400.
 */
export function reduceOnlyPositionState(
  positions: ReadonlyArray<{ position: { contract: number; size: string } }> | null | undefined,
  contractId: number | null,
  side: OptionSide,
  volume?: number,
): OptionReduceOnlyState {
  if (contractId === null) {
    return { allowed: false, size: 0, closable: 0, reason: "No contract selected." };
  }
  const entry = positions?.find((view) => view.position.contract === contractId);
  const size = Number(entry?.position.size ?? "0");
  if (!Number.isFinite(size) || size === 0) {
    return {
      allowed: false,
      size: 0,
      closable: 0,
      reason: "No open position to reduce — uncheck Reduce-only to open a new position.",
    };
  }
  const reducing = side === "Sell" ? size > 0 : size < 0;
  if (!reducing) {
    return {
      allowed: false,
      size,
      closable: 0,
      reason: "Reduce-only must be opposite the open position side.",
    };
  }
  const closable = Math.abs(size);
  if (volume !== undefined && Number.isFinite(volume) && volume > closable) {
    return {
      allowed: false,
      size,
      closable,
      reason: `Reduce-only volume exceeds the open position (${closable} closable).`,
    };
  }
  return { allowed: true, size, closable, reason: null };
}

/**
 * The header and ticket must agree on mark freshness. OptionsPage computes
 * freshness from its active mark stream and passes it in; the timestamp
 * fallback remains for isolated callers/tests.
 */
export function resolveMarkStale(
  explicit: boolean | undefined,
  markTs: number,
  now: number,
): boolean {
  if (explicit !== undefined) return explicit;
  return markTs > 0 && now - markTs > 5000;
}

/**
 * Round a decimal string to the nearest multiple of `tick`.
 *
 * The ledger rejects an option price that is not an exact tick multiple, and
 * the pricer mark carries all 18 decimals. Snap seeds and hand-typed prices
 * before quoting or submitting so a mark-derived close is accepted.
 */
export function snapToTick(value: string, tick: string | undefined): string {
  if (!tick) return value;
  const amount = decimalParts(value);
  const step = decimalParts(tick);
  if (!amount || !step || step.digits <= 0n) return value;
  const scale = Math.max(amount.scale, step.scale);
  const scaledAmount = amount.digits * 10n ** BigInt(scale - amount.scale);
  const scaledStep = step.digits * 10n ** BigInt(scale - step.scale);
  const snapped = ((scaledAmount + scaledStep / 2n) / scaledStep) * scaledStep;
  const digits = snapped.toString().padStart(scale + 1, "0");
  const whole = digits.slice(0, digits.length - scale) || "0";
  const fraction = scale > 0 ? digits.slice(digits.length - scale).replace(/0+$/, "") : "";
  return fraction ? `${whole}.${fraction}` : whole;
}

export interface OptionCloseSeed {
  side: OptionSide;
  price: string;
  volume: string;
  reduceOnly: true;
}

/**
 * Build a reduce-only seed for an explicit side when it reduces an open
 * position. A close-only/expiry-halt chain click or position-row selection
 * uses this instead of the new-risk seed so the ticket never opens blocked.
 */
export function optionReduceOnlySeed(
  size: number,
  side: OptionSide,
  bid: string,
  ask: string,
  mark: string,
  explicitPrice?: string,
): OptionCloseSeed | null {
  if (!Number.isFinite(size) || size === 0) return null;
  const reducing = side === "Sell" ? size > 0 : size < 0;
  if (!reducing) return null;
  const preferred = side === "Sell" ? bid : ask;
  return {
    side,
    price: firstPositivePrice(explicitPrice, preferred, mark),
    volume: String(Math.abs(size)),
    reduceOnly: true,
  };
}

/**
 * Build the reduce-only Close ticket from a signed position size and the
 * contract's current bid/ask/mark.
 */
export function optionCloseSeed(
  size: number,
  bid: string,
  ask: string,
  mark: string,
): OptionCloseSeed | null {
  if (!Number.isFinite(size) || size === 0) return null;
  const side: OptionSide = size > 0 ? "Sell" : "Buy";
  return optionReduceOnlySeed(size, side, bid, ask, mark);
}
