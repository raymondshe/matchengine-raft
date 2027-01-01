// Pure wallet display helpers.

import type { DeskBalance, DeskPerpPosition } from "./types";

function zeroDecimal(value: string): boolean {
  const trimmed = value.trim();
  return trimmed.length > 0 && /^[+-]?0*(?:\.0*)?$/.test(trimmed);
}

/** True when both ledger balance legs are exactly zero (or malformed-zero). */
export function isZeroBalance(
  balance: Pick<DeskBalance, "free" | "locked">,
): boolean {
  return zeroDecimal(balance.free) && zeroDecimal(balance.locked);
}

/** Filter wallet balance cards without losing the full underlying list. */
export function visibleBalances<T extends Pick<DeskBalance, "free" | "locked">>(
  balances: readonly T[],
  hideZero: boolean,
): T[] {
  return hideZero ? balances.filter((balance) => !isZeroBalance(balance)) : [...balances];
}

export type WalletProductKind = "spot" | "perpetual" | "delivery" | "options";

/** Product-specific wallet panel label on the General wallet page. */
export function walletProductTitle(kind: WalletProductKind): string {
  if (kind === "delivery") return "Delivery wallet";
  if (kind === "perpetual") return "Perpetual wallet";
  if (kind === "options") return "Options wallet";
  return "Spot wallet";
}

/** Mark-to-market PnL for one open linear (USDT-margined) perp position. */
export function positionUnrealizedPnl(entry: DeskPerpPosition): number | null {
  const size = Number(entry.position.size);
  const mark = Number(entry.mark?.mark ?? 0);
  const open = Number(entry.position.entry_price);
  if (!Number.isFinite(size) || size === 0 || !Number.isFinite(mark) || mark <= 0) {
    return null;
  }
  return (mark - open) * size;
}

/**
 * Inverse (coin-margined) delivery PnL in base coin:
 * `size * multiplier * (1 / entry_price - 1 / mark)`.
 */
export function deliveryPositionUnrealizedPnl(
  entry: Pick<DeskPerpPosition, "position" | "mark">,
  multiplier: string | number | null | undefined,
): number | null {
  const size = Number(entry.position.size);
  const mark = Number(entry.mark?.mark ?? 0);
  const open = Number(entry.position.entry_price);
  const contractMultiplier = Number(multiplier);
  if (
    !Number.isFinite(size) ||
    size === 0 ||
    !Number.isFinite(mark) ||
    mark <= 0 ||
    !Number.isFinite(open) ||
    open <= 0 ||
    !Number.isFinite(contractMultiplier) ||
    contractMultiplier <= 0
  ) {
    return null;
  }
  return size * contractMultiplier * (1 / open - 1 / mark);
}
