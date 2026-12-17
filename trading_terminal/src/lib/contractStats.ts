// Perpetual contract-strip helpers.
//
// The replicated state snapshot carries `instrument_risk.open_interest`, while
// the public `markPriceUpdate` stream refreshes `openInterest` from the mark
// worker's risk read every few seconds. Prefer the live stream value when it
// is present so the strip stays in sync between event-driven state reads.

function validQuantity(value: string | null | undefined): string | null {
  if (value === null || value === undefined) return null;
  const trimmed = value.trim();
  if (!trimmed) return null;
  const parsed = Number(trimmed);
  return Number.isFinite(parsed) && parsed >= 0 ? trimmed : null;
}

export function resolvePerpOpenInterest(
  stateOpenInterest: string | null | undefined,
  markOpenInterest: string | null | undefined,
): string | null {
  return validQuantity(markOpenInterest) ?? validQuantity(stateOpenInterest);
}
