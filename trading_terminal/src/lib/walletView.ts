// Pure wallet display helpers.

import type { DeskBalance } from "./types";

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
