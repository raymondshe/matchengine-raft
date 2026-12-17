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
  const preferred = side === "Sell" ? bid : ask;
  const price = Number(preferred) > 0 ? preferred : mark;
  return {
    side,
    price,
    volume: String(Math.abs(size)),
    reduceOnly: true,
  };
}
