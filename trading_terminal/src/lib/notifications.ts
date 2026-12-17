// Notification formatting and storage helpers shared by the header centre and
// live ticket/account surfaces.

import type {
  DeskOrderReport,
  DeskWalletTransfer,
} from "./types";

export type NotificationKind =
  | "fill"
  | "partial_fill"
  | "canceled"
  | "rejected"
  | "expired"
  | "amended"
  | "triggered"
  | "transfer"
  | "system";

export interface NotificationDraft {
  kind: NotificationKind;
  title: string;
  message: string;
  symbol?: string;
  side?: string;
  price?: string;
  qty?: string;
  orderId?: number | string;
  intentId?: string;
  reason?: string;
  tone?: "good" | "bad" | "warn" | "neutral";
}

export interface TerminalNotification extends NotificationDraft {
  id: string;
  ts: number;
  read: boolean;
}

export function cancelReasonText(reason: string | null | undefined): string {
  const key = (reason ?? "").trim().toLowerCase();
  if (!key) {
    return "Cancelled by the backend (no explicit reason; a perp mark-band sweep cancels resting orders outside the band).";
  }
  const known: Record<string, string> = {
    self_trade_prevented: "Self-trade prevention cancelled the order.",
    target_closed: "The market is closed for new orders.",
    perp_price_band: "The price was outside the allowed perp price band.",
    price_band: "The price was outside the allowed price band.",
    expired: "The order reached its expiry time.",
    insufficient_collateral: "There was not enough collateral for the order.",
    insufficient_funds: "There was not enough available balance for the order.",
    rejected: "The engine rejected the order.",
    post_only_would_cross: "Post-only refused to cross the book.",
    stop_would_trigger: "The stop price was already crossed by the last trade.",
    amend_would_cross: "The amended price would cross the book.",
    order_not_found: "The order was no longer resting.",
  };
  if (known[key]) return known[key];
  return `${key.replaceAll("_", " ")}.`;
}

function reportReason(report: DeskOrderReport): string {
  return report.r?.trim() ? cancelReasonText(report.r) : "";
}

/** Convert a normalized private-stream order frame into a user notification. */
export function notificationFromOrderReport(
  report: DeskOrderReport,
  symbolLabel?: string,
): NotificationDraft | null {
  const side = report.S === "BUY" ? "Buy" : "Sell";
  const symbol = symbolLabel || report.s || undefined;
  const qty = report.l && Number(report.l) > 0 ? report.l : report.q;
  const price = report.L && Number(report.L) > 0 ? report.L : report.p;
  const base = { symbol, side, price, qty, orderId: report.i, reason: report.r };
  if (report.k === "triggered") {
    return {
      ...base,
      kind: "triggered",
      tone: "neutral",
      title: "Order triggered",
      message: `${side} ${qty} ${symbol ?? ""} triggered at ${price}`,
    };
  }
  if (report.x === "TRADE" || report.X === "FILLED" || report.X === "PARTIALLY_FILLED") {
    const filled = report.X === "FILLED";
    return {
      ...base,
      kind: filled ? "fill" : "partial_fill",
      tone: filled ? "good" : "neutral",
      title: filled ? "Order filled" : "Order partially filled",
      message: `${side} ${qty} ${symbol ?? ""} at ${price}${filled ? "" : ` · ${report.z} filled`}`,
    };
  }
  if (report.x === "CANCELED" || report.x === "CANCELLED" || report.X === "CANCELED") {
    const reason = reportReason(report) || cancelReasonText("");
    return {
      ...base,
      kind: "canceled",
      tone: "warn",
      title: "Order cancelled",
      message: `${side} ${qty} ${symbol ?? ""} at ${price}${reason ? ` · ${reason}` : ""}`,
    };
  }
  if (report.x === "REJECTED" || report.X === "REJECTED") {
    const reason = reportReason(report) || "The engine rejected the order.";
    return {
      ...base,
      kind: "rejected",
      tone: "bad",
      title: "Order rejected",
      message: `${side} ${qty} ${symbol ?? ""} at ${price} · ${reason}`,
    };
  }
  if (report.x === "EXPIRED" || report.X === "EXPIRED") {
    return {
      ...base,
      kind: "expired",
      tone: "warn",
      title: "Order expired",
      message: `${side} ${qty} ${symbol ?? ""} at ${price}`,
    };
  }
  if (report.x === "AMENDMENT" || report.x === "REPLACED" || report.X === "REPLACED") {
    return {
      ...base,
      kind: "amended",
      tone: "neutral",
      title: "Order amended",
      message: `${side} ${qty} ${symbol ?? ""} now at ${price}`,
    };
  }
  return null;
}

export function notificationFromTransfer(
  entry: Pick<
    DeskWalletTransfer,
    "transfer_id" | "direction" | "state" | "amount" | "reason" | "account" | "from" | "to"
  >,
  asset?: string,
): NotificationDraft {
  const state = entry.state.toLowerCase();
  const failed = state === "failed";
  const complete = state === "complete";
  const tone: NotificationDraft["tone"] = failed ? "bad" : complete ? "good" : "warn";
  const route = `${entry.from ?? (entry.direction === "withdraw" ? entry.account ?? "perp" : "spot")} → ${
    entry.to ?? (entry.direction === "withdraw" ? "spot" : entry.account ?? "perp")
  }`;
  const reason = entry.reason?.trim() ? ` · ${entry.reason}` : "";
  return {
    kind: "transfer",
    tone,
    title: failed ? "Transfer failed" : complete ? "Transfer completed" : "Transfer pending",
    message: `${entry.amount}${asset ? ` ${asset}` : ""} ${route}${reason}`,
    intentId: entry.transfer_id,
  };
}

export function notificationFromTransferResult(
  result: {
    transfer_id: string;
    state: string;
    amount?: string;
    message?: string;
    route?: Array<"spot" | "perp" | "options">;
  },
  asset?: string,
): NotificationDraft {
  const state = result.state.toLowerCase();
  const failed = state === "failed";
  const complete = state === "complete";
  return {
    kind: "transfer",
    tone: failed ? "bad" : complete ? "good" : "warn",
    title: failed ? "Transfer failed" : complete ? "Transfer completed" : "Transfer submitted",
    message:
      result.message ??
      `${result.amount ?? ""}${asset ? ` ${asset}` : ""} ${result.route?.join(" → ") ?? ""}`.trim(),
    intentId: result.transfer_id,
  };
}

export function appendNotification(
  current: TerminalNotification[],
  draft: NotificationDraft,
  id: string,
  ts = Date.now(),
  limit = 100,
): TerminalNotification[] {
  const next: TerminalNotification = { ...draft, id, ts, read: false };
  return [next, ...current].slice(0, limit);
}

export function unreadCount(items: TerminalNotification[]): number {
  return items.reduce((count, item) => count + (item.read ? 0 : 1), 0);
}
