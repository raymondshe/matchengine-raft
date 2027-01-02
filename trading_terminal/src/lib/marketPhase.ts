// Spot/perp lifecycle-phase presentation shared by the ticket gate and tests.

import { formatMarketTime, marketCountdown, marketHoursLabel } from "./marketHours";
import { riskPhaseAllowed } from "./optionLifecycle";
import type { MarketHours } from "./types";

export function phaseBlocksTrading(phase: string | undefined): boolean {
  const normalized = phase?.trim().toLowerCase() ?? "";
  return normalized !== "" && !riskPhaseAllowed(normalized);
}

/**
 * The phase the ticket must gate on. A blocking lifecycle phase wins; when
 * the phase is stale but the authoritative trading status is blocked (for
 * example a delisted delivery contract still carrying a tradeable target
 * phase), the trading status supplies the gate. Readiness states such as
 * `tradingStatus: TRADING` never override a blocking phase.
 */
export function effectiveMarketPhase(
  phase: string | undefined,
  tradingStatus: string | undefined,
): string | undefined {
  return phaseBlocksTrading(phase) ? phase : tradingStatus;
}

export function phaseBlockedBanner(
  phase: string | undefined,
  isPerp: boolean,
  marketHours?: MarketHours | null,
): string | null {
  if (!phaseBlocksTrading(phase)) return null;
  const normalized = phase?.trim().toLowerCase() ?? "";
  if (normalized === "close_only") {
    return isPerp
      ? "Trading unavailable — this market is close-only. Reduce-only closes are allowed; new risk is disabled."
      : "Trading unavailable — this market is close-only. New orders are disabled; existing orders can still be cancelled.";
  }
  if (normalized === "closed" && marketHours) {
    const session = marketHoursLabel(marketHours);
    const nextOpen = marketHours.nextOpenTs
      ? ` Next open ${formatMarketTime(marketHours.nextOpenTs, marketHours.timezone)} (in ${marketCountdown(marketHours.nextOpenTs, Date.now())}).`
      : "";
    return `Market closed — regular session ${session}.${nextOpen} New orders and amends are disabled; open orders can still be cancelled.`;
  }
  const label = normalized.replaceAll("_", " ");
  return isPerp
    ? `Trading unavailable — market status: ${label}. Reduce-only closes may be available; new risk is disabled.`
    : `Trading unavailable — market status: ${label}. New orders are disabled.`;
}
