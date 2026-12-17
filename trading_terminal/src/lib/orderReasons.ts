// Human-readable copy for engine rejection and cancel reasons. The engine
// serializes `RejectReason` in snake_case (and older frames may use camelCase)
// so normalize before looking up the trader-facing explanation.

const REASON_TEXT: Record<string, string> = {
  fok_unfillable:
    "The FOK order could not be filled completely at its limit price; nothing was executed.",
  post_only_would_cross:
    "The post-only order would have crossed the book; adjust the price or remove post-only.",
  stop_would_trigger:
    "The stop price was already crossed by the last trade; choose a trigger beyond the current market.",
  gtd_already_expired:
    "The GTD expiry must be after the order timestamp; choose a later expiry.",
  order_not_found: "The order was no longer resting; refresh open orders.",
  unsupported_order:
    "This order or order type cannot be amended; cancel and place a new order.",
  amend_would_cross:
    "The amended price would cross the book; cancel and place a new order instead.",
  self_trade_prevented: "Self-trade prevention cancelled the order.",
  peg_would_cross:
    "The pegged price would cross the opposite touch; check the reference and offset.",
  peg_reference_unavailable:
    "No reference bid/ask or last trade is available for the peg; try again or enter a limit price.",
  invalid_order:
    "The order price or quantity is out of range, or the order combination is unsupported; check the price tick, quantity step and order type.",
  target_closed: "The market is closed for new orders.",
  perp_price_band: "The price was outside the allowed perp price band.",
  price_band: "The price was outside the allowed price band.",
  expired: "The order reached its expiry time.",
  insufficient_collateral: "There was not enough collateral for the order.",
  insufficient_funds: "There was not enough available balance for the order.",
  insufficient_hold: "There was not enough available balance for the order.",
  insufficient_balance: "There was not enough available balance for the order.",
  rejected: "The engine rejected the order.",
  options_invalid_order:
    "This contract or position does not allow that order. Check the contract status, price tick, quantity step and open position size.",
  options_insufficient_collateral:
    "There was not enough collateral for the order.",
  options_contract_not_trading:
    "This contract is not accepting new risk. Reduce-only and cancellations remain available.",
  contract_not_trading:
    "This contract is not accepting new risk. Reduce-only and cancellations remain available.",
  stale_risk:
    "The margin quote expired. A fresh quote was requested; review it and submit again.",
  bridge_not_backed:
    "The collateral bridge is not fully backed right now; new risk is paused.",
  account_close_only:
    "This account is close-only; only reduce-only orders and cancellations are allowed.",
};

export function normalizeReasonKey(value: unknown): string {
  const raw = String(value ?? "")
    .trim()
    .replace(/^["']+|["']+$/g, "");
  if (!raw) return "";
  return raw
    .replace(/([a-z0-9])([A-Z])/g, "$1_$2")
    .replace(/[\s-]+/g, "_")
    .toLowerCase();
}

/** Map a known engine/ledger reason, keeping unknown values readable. */
export function orderReasonText(
  reason: string | null | undefined,
  fallback = "",
): string {
  const key = normalizeReasonKey(reason);
  if (!key) return fallback;
  const known = REASON_TEXT[key];
  if (known) return known;
  return `${key.replaceAll("_", " ")}.`;
}

export function cancelReasonText(reason: string | null | undefined): string {
  return orderReasonText(reason, "Order cancelled.");
}

export const PENDING_REJECTED_COPY =
  "The engine rejected the order. Check the order type/TIF (for example FOK liquidity or post-only crossing), price tick and quantity step.";

export function rejectedOrderCopy(
  reason: string | null | undefined,
  fallback = PENDING_REJECTED_COPY,
): string {
  const key = normalizeReasonKey(reason);
  if (!key) return fallback;
  return REASON_TEXT[key] ?? `${key.replaceAll("_", " ")}.`;
}
