// Notification formatting and storage helpers shared by the header centre and
// live ticket/account surfaces.

import type {
  DeskOrderReport,
  DeskTarget,
  DeskTransferAccount,
  DeskWalletTransfer,
} from "./types";
import { cancelReasonText, orderReasonText, rejectedOrderCopy } from "./orderReasons";

export type NotificationAccount = "spot" | "perp" | "delivery" | "options" | "wallet";

export interface NotificationScope {
  userId: number;
  account: NotificationAccount;
}

export function notificationAccountForView(view: string | null | undefined): NotificationAccount {
  const normalized = (view ?? "").trim().toLowerCase();
  if (normalized === "perp" || normalized === "perpetual" || normalized === "perpetuals") {
    return "perp";
  }
  if (normalized === "delivery" || normalized === "deliveries") return "delivery";
  if (normalized === "options") return "options";
  if (normalized === "wallet") return "wallet";
  return "spot";
}

export function notificationAccountLabel(account: NotificationAccount): string {
  switch (account) {
    case "perp":
      return "Perp";
    case "delivery":
      return "Delivery";
    case "options":
      return "Options";
    case "wallet":
      return "Wallet";
    default:
      return "Spot";
  }
}

/** Convert internal lowercase transfer legs (`spot`, `options`, ...) to display labels. */
export function notificationRouteLabel(route: string): string {
  const normalized = route.trim().toLowerCase();
  if (normalized === "perp" || normalized === "perpetual" || normalized === "perps") {
    return "Perp";
  }
  if (normalized === "delivery" || normalized === "deliveries") {
    return "Delivery";
  }
  if (normalized === "options" || normalized === "option") return "Options";
  if (normalized === "wallet") return "Wallet";
  if (normalized === "spot") return "Spot";
  return route.trim();
}

export function notificationScopeKey(scope: NotificationScope): string {
  return `${scope.userId}:${scope.account}`;
}

/** Convert an internal target id (`gbpusd`, `btcusdt-perp`) into display text. */
export function normalizeNotificationSymbol(raw: string | null | undefined): string {
  const text = (raw ?? "").trim();
  if (!text) return "";
  if (/[A-Z/ ]/.test(text)) return text;
  if (text.toLowerCase().endsWith("-perp")) {
    return `${text.slice(0, -5).toUpperCase()} PERP`;
  }
  if (text.toLowerCase().endsWith("-delivery")) {
    return `${text.slice(0, -9).toUpperCase()} DELIVERY`;
  }
  return text.toUpperCase();
}

export function notificationSymbolForTarget(
  target: Pick<DeskTarget, "id" | "label" | "options_symbol"> | null | undefined,
  fallback?: string,
): string {
  const optionsSymbol = target?.options_symbol?.trim();
  if (optionsSymbol) return optionsSymbol;
  const label = target?.label?.trim();
  if (label) return label;
  return normalizeNotificationSymbol(fallback ?? target?.id ?? "");
}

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
  /** Persistent client order id when the frame carries one. */
  clientOrderId?: string;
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
  userId: number;
  account: NotificationAccount;
}

function reportReason(report: DeskOrderReport): string {
  return report.r?.trim() ? orderReasonText(report.r) : "";
}

/** Convert a normalized private-stream order frame into a user notification. */
export function notificationFromOrderReport(
  report: DeskOrderReport,
  symbolLabel?: string,
): NotificationDraft | null {
  const side = report.S === "BUY" ? "Buy" : "Sell";
  const symbol =
    symbolLabel?.trim() || normalizeNotificationSymbol(report.s) || undefined;
  const qty = report.l && Number(report.l) > 0 ? report.l : report.q;
  const price = report.L && Number(report.L) > 0 ? report.L : report.p;
  const clientOrderId = report.c?.trim() || undefined;
  const base = {
    symbol,
    clientOrderId,
    side,
    price,
    qty,
    orderId: report.i,
    reason: report.r,
  };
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
      message: `${side} ${qty} ${symbol ?? ""} at ${price} · ${reason}`,
    };
  }
  if (report.x === "REJECTED" || report.X === "REJECTED") {
    const reason = report.r?.trim()
      ? rejectedOrderCopy(report.r)
      : "The engine rejected the order.";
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
  const fromRaw =
    entry.from ?? (entry.direction === "withdraw" ? entry.account ?? "perp" : "spot");
  const toRaw =
    entry.to ?? (entry.direction === "withdraw" ? "spot" : entry.account ?? "perp");
  const route = `${notificationRouteLabel(fromRaw)} → ${notificationRouteLabel(toRaw)}`;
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
    route?: DeskTransferAccount[];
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
      `${result.amount ?? ""}${asset ? ` ${asset}` : ""} ${
        result.route?.map(notificationRouteLabel).join(" → ") ?? ""
      }`.trim(),
    intentId: result.transfer_id,
  };
}

export interface MergeNotificationResult {
  items: TerminalNotification[];
  effect: "added" | "updated" | "duplicate";
}

function sameOrder(item: TerminalNotification, draft: NotificationDraft): boolean {
  if (
    draft.orderId !== undefined &&
    draft.orderId !== null &&
    String(draft.orderId).trim() !== "" &&
    item.orderId !== undefined &&
    item.orderId !== null &&
    String(item.orderId) === String(draft.orderId)
  ) {
    return true;
  }
  return Boolean(
    draft.clientOrderId &&
      item.clientOrderId &&
      draft.clientOrderId === item.clientOrderId,
  );
}

function coalesceTarget(
  current: TerminalNotification[],
  draft: NotificationDraft,
): { index: number; duplicate: boolean } {
  if (draft.orderId !== undefined || draft.clientOrderId) {
    if (draft.kind === "partial_fill") {
      if (current.some((item) => sameOrder(item, draft) && item.kind === "fill")) {
        return { index: -1, duplicate: true };
      }
      return {
        index: current.findIndex(
          (item) => sameOrder(item, draft) && item.kind === "partial_fill",
        ),
        duplicate: false,
      };
    }
    if (draft.kind === "fill") {
      if (current.some((item) => sameOrder(item, draft) && item.kind === "fill")) {
        return { index: -1, duplicate: true };
      }
      return {
        index: current.findIndex(
          (item) => sameOrder(item, draft) && item.kind === "partial_fill",
        ),
        duplicate: false,
      };
    }
    if (draft.kind === "amended") {
      return {
        index: current.findIndex(
          (item) => sameOrder(item, draft) && item.kind === "amended",
        ),
        duplicate: false,
      };
    }
    if (
      draft.kind === "canceled" ||
      draft.kind === "rejected" ||
      draft.kind === "expired" ||
      draft.kind === "triggered"
    ) {
      return {
        index: current.findIndex(
          (item) => sameOrder(item, draft) && item.kind === draft.kind,
        ),
        duplicate: false,
      };
    }
  }
  if (draft.kind === "transfer" && draft.intentId) {
    return {
      index: current.findIndex(
        (item) => item.kind === "transfer" && item.intentId === draft.intentId,
      ),
      duplicate: false,
    };
  }
  return { index: -1, duplicate: false };
}

/**
 * Insert or coalesce one scoped notification:
 * - amended rows coalesce per order/client id (one row, latest terms);
 * - partial fills coalesce per order and upgrade into a single fill row;
 * - duplicate fill frames are ignored;
 * - terminal order rows dedupe per order + kind;
 * - transfer rows advance one row per transfer id.
 */
export function mergeNotification(
  current: TerminalNotification[],
  draft: NotificationDraft,
  id: string,
  ts = Date.now(),
  limit = 100,
  scope: NotificationScope = { userId: 0, account: "spot" },
): MergeNotificationResult {
  const target = coalesceTarget(current, draft);
  if (target.duplicate) {
    return { items: current, effect: "duplicate" };
  }
  if (target.index >= 0) {
    const existing = current[target.index];
    const updated: TerminalNotification = {
      ...draft,
      id: existing.id,
      ts,
      read: false,
      userId: scope.userId,
      account: scope.account,
    };
    const items = [
      updated,
      ...current.filter((_, index) => index !== target.index),
    ].slice(0, Math.max(1, limit));
    return { items, effect: "updated" };
  }
  const entry: TerminalNotification = {
    ...draft,
    id,
    ts,
    read: false,
    userId: scope.userId,
    account: scope.account,
  };
  return {
    items: [entry, ...current].slice(0, Math.max(1, limit)),
    effect: "added",
  };
}

export type NotificationStore = Record<string, TerminalNotification[]>;

export function notificationsForScope(
  store: NotificationStore,
  scope: NotificationScope,
): TerminalNotification[] {
  return store[notificationScopeKey(scope)] ?? [];
}

export function unreadForScope(
  store: NotificationStore,
  scope: NotificationScope,
): number {
  return notificationsForScope(store, scope).reduce(
    (sum, item) => sum + (item.read ? 0 : 1),
    0,
  );
}

export function pushNotificationToStore(
  store: NotificationStore,
  draft: NotificationDraft,
  id: string,
  ts = Date.now(),
  limit = 100,
  scope: NotificationScope = { userId: 0, account: "spot" },
): { store: NotificationStore; effect: MergeNotificationResult["effect"] } {
  const key = notificationScopeKey(scope);
  const result = mergeNotification(
    store[key] ?? [],
    draft,
    id,
    ts,
    limit,
    scope,
  );
  if (result.effect === "duplicate") {
    return { store, effect: result.effect };
  }
  return {
    store: { ...store, [key]: result.items },
    effect: result.effect,
  };
}

export function markScopeRead(
  store: NotificationStore,
  scope: NotificationScope,
): NotificationStore {
  const key = notificationScopeKey(scope);
  const current = store[key];
  if (!current?.some((item) => !item.read)) return store;
  return {
    ...store,
    [key]: current.map((item) => (item.read ? item : { ...item, read: true })),
  };
}

export function clearScope(
  store: NotificationStore,
  scope: NotificationScope,
): NotificationStore {
  const key = notificationScopeKey(scope);
  if (!store[key]) return store;
  const next = { ...store };
  delete next[key];
  return next;
}

export function appendNotification(
  current: TerminalNotification[],
  draft: NotificationDraft,
  id: string,
  ts = Date.now(),
  limit = 100,
): TerminalNotification[] {
  return mergeNotification(current, draft, id, ts, limit).items;
}

/** Coalesced amend/partial updates stay visual; new alerts or a fill upgrade can beep. */
export function shouldBeepNotification(
  draft: NotificationDraft,
  effect: MergeNotificationResult["effect"],
): boolean {
  if (draft.kind === "system" || effect === "duplicate") return false;
  if (effect === "updated") return draft.kind === "fill";
  return true;
}

/**
 * Screen-reader live-region copy for actionable order outcomes. Fills and
 * cancels (plus terminal rejects/expiries) must be announced even when the
 * notification popover is closed; other lifecycle updates stay in the list.
 */
export function notificationAnnouncement(draft: NotificationDraft): string | null {
  if (
    draft.kind !== "fill" &&
    draft.kind !== "partial_fill" &&
    draft.kind !== "canceled" &&
    draft.kind !== "rejected" &&
    draft.kind !== "expired"
  ) {
    return null;
  }
  return `${draft.title}: ${draft.message}`;
}

export function unreadCount(items: TerminalNotification[]): number {
  return items.reduce((count, item) => count + (item.read ? 0 : 1), 0);
}

export { cancelReasonText };
