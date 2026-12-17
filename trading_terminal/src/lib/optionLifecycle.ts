// Listed-contract filtering shared by discovery and chain views.
//
// Expired/settling/settled/delisted contracts stay in the BFF catalog so
// positions, orders and settlement history can still name them, but they are
// not part of the live options chain or its expiry tabs.

import type { DeskTarget } from "./types";

const HIDDEN_OPTION_PHASES = new Set([
  "expiry_halt",
  "settling",
  "settled",
  "expired",
  "delisted",
]);

// Shared with the BFF `OptionsEnforcement::target_accepts_new_risk`: a
// `feed_pending` target is a market-data readiness state, not a risk state.
// The ledger's close-only and last-trade gates remain authoritative.
const RISK_ALLOWED_PHASES = new Set([
  "trading",
  "listed",
  "ready",
  "feed_pending",
]);

export function riskPhaseAllowed(phase: string | undefined): boolean {
  const normalized = phase?.trim().toLowerCase() ?? "";
  return normalized === "" || RISK_ALLOWED_PHASES.has(normalized);
}

// All live expiries stay visible in the expiry strip. Prefer the nearest
// expiry that actually contains a trading contract so a fresh page lands on a
// tradeable chain instead of a pre-open/listed one, then fall back to the
// nearest future expiry.
export function defaultOptionExpiry(
  expiries: number[],
  tradingExpiries: Iterable<number>,
  now: number,
): number | null {
  const trading = new Set(tradingExpiries);
  return (
    expiries.find((ts) => trading.has(ts)) ??
    expiries.find((ts) => ts > now) ??
    expiries[expiries.length - 1] ??
    null
  );
}

export function listedOptionTarget(target: DeskTarget, now: number): boolean {
  const phase = target.phase?.trim().toLowerCase() ?? "";
  if (HIDDEN_OPTION_PHASES.has(phase)) return false;
  const expiryTs = target.options_expiry_ts ?? 0;
  // Older target catalogs omit the option terms; keep the target so the
  // bounded chain snapshot can still load (its live rows are filtered by
  // expiryTs in useOptionsChain/OptionsPage).
  if (expiryTs <= 0) return true;
  return expiryTs > now;
}
