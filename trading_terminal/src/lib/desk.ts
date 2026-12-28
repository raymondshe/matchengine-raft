// Order-desk REST client, ported from `order_system/web/app.js`
// (`fetchJSON`/`postJSON` and the ticket bodies).
//
// Every POST carries `X-Demo-Action: submit`; the BFF rejects requests
// without it. Same-origin via the nginx proxy keeps the BFF's Origin check
// happy (Origin host == proxied Host).

import type {
  ConditionalBody,
  DeskAssets,
  DeskConditionalOrder,
  DeskConditionalResult,
  DeskEventId,
  DeskEventPage,
  DeskOpenOrderRow,
  DeskOrderStatus,
  DeskPerpPosition,
  DeskPerpState,
  DeskTransferAccount,
  DeskWalletTransfer,
  DeskWalletTransferResult,
  DeskWriteResult,
  PlaceBody,
} from "./types";

const TIMEOUT_MS = 5000;

export class DeskError extends Error {
  status: number;
  body: unknown;

  constructor(message: string, status: number, body: unknown) {
    super(message);
    this.status = status;
    this.body = body;
  }
}

export async function fetchJSONWithHeaders<T>(
  url: string,
  options: RequestInit = {},
  timeoutMs = TIMEOUT_MS,
): Promise<{ body: T; headers: Headers }> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    const response = await fetch(url, {
      ...options,
      signal: controller.signal,
      headers: { "Content-Type": "application/json", ...(options.headers ?? {}) },
    });
    const body = (await response.json().catch(() => null)) as
      | (T & { error?: { message?: string } })
      | null;
    if (!response.ok) {
      const message = body?.error?.message ?? `${response.status} ${response.statusText}`;
      throw new DeskError(message, response.status, body);
    }
    return { body: body as T, headers: response.headers };
  } finally {
    clearTimeout(timer);
  }
}

export async function fetchJSON<T>(
  url: string,
  options: RequestInit = {},
  timeoutMs = TIMEOUT_MS,
): Promise<T> {
  return (await fetchJSONWithHeaders<T>(url, options, timeoutMs)).body;
}

function postJSON<T>(url: string, body: unknown): Promise<T> {
  return fetchJSON<T>(url, {
    method: "POST",
    headers: { "X-Demo-Action": "submit" },
    body: JSON.stringify(body),
  });
}

function parseDeskStateVersion(value: string | null): DeskEventId | null {
  const text = (value ?? "").trim();
  if (!text) return null;
  const [left, right] = text.split(":");
  const log_index = Number(left);
  const ordinal = Number(right ?? "0");
  if (
    !Number.isFinite(log_index) ||
    log_index < 0 ||
    !Number.isFinite(ordinal) ||
    ordinal < 0
  ) {
    return null;
  }
  return { log_index, ordinal };
}

/**
 * User-scoped open orders for one target. `X-Desk-State-Version` carries the
 * engine cursor captured before the owner-order read so callers can reject a
 * snapshot that raced a newer private execution report.
 */
export async function getOpenOrders(
  target: string,
  product: string | undefined,
  apiSymbol: string | undefined,
  userId: number,
): Promise<{ orders: DeskOpenOrderRow[]; stateVersion: DeskEventId | null }> {
  const derivative = product === "perpetual" || product === "delivery";
  const params = new URLSearchParams({
    symbol: apiSymbol?.trim() || target,
    userId: String(userId),
  });
  const path = derivative ? "/fapi/v1/openOrders" : "/api/v3/openOrders";
  const { body, headers } = await fetchJSONWithHeaders<DeskOpenOrderRow[]>(
    `${path}?${params.toString()}`,
  );
  return {
    orders: Array.isArray(body) ? body : [],
    stateVersion: parseDeskStateVersion(headers.get("X-Desk-State-Version")),
  };
}

/** User-scoped perpetual/delivery account snapshot (no node/book/catalog internals). */
export function getPerpAccount(
  target: string,
  userId: number,
): Promise<DeskPerpState> {
  return fetchJSON<DeskPerpState>(
    `/api/v1/perp/account?target=${encodeURIComponent(target)}&user_id=${encodeURIComponent(String(userId))}`,
  );
}

/** Ledger-backed balances for the terminal wallet and ticket `Avbl` line. */
export function getAssets(target: string, userId: number): Promise<DeskAssets> {
  return fetchJSON<DeskAssets>(
    `/api/v1/assets?target=${encodeURIComponent(target)}&user_id=${encodeURIComponent(String(userId))}`,
  );
}

export function getPerpPositions(target: string, userId: number): Promise<DeskPerpPosition[]> {
  return fetchJSON<DeskPerpPosition[]>(
    `/api/v1/perp/positions?target=${encodeURIComponent(target)}&user_id=${encodeURIComponent(String(userId))}`,
  );
}

export function getWalletTransfers(
  userId: number,
  limit = 16,
): Promise<DeskWalletTransfer[]> {
  return fetchJSON<DeskWalletTransfer[]>(
    `/api/v1/wallet/transfers?user_id=${encodeURIComponent(String(userId))}&limit=${limit}`,
  );
}

export function walletTransfer(body: {
  user_id: number;
  amount: string;
  client_transfer_id: string;
  from?: DeskTransferAccount;
  to?: DeskTransferAccount;
  target?: string;
  direction?: "deposit" | "withdraw";
}): Promise<DeskWalletTransferResult> {
  return postJSON<DeskWalletTransferResult>("/api/v1/wallet/transfer", body);
}

export function getOrderStatus(target: string, intentId: string): Promise<DeskOrderStatus> {
  return fetchJSON<DeskOrderStatus>(
    `/api/v1/orders/${encodeURIComponent(intentId)}?target=${encodeURIComponent(target)}`,
  );
}

export function getEvents(
  target: string,
  after: { log_index: number; ordinal: number } | null,
  limit: number,
): Promise<DeskEventPage> {
  const query = after
    ? `after_log_index=${after.log_index}&after_ordinal=${after.ordinal}&limit=${limit}&target=${encodeURIComponent(target)}`
    : `limit=${limit}&target=${encodeURIComponent(target)}`;
  return fetchJSON<DeskEventPage>(`/api/v1/events?${query}`);
}

export function place(body: PlaceBody): Promise<DeskWriteResult> {
  return postJSON<DeskWriteResult>("/api/v1/orders", body);
}

export function getConditionals(
  target: string,
  userId: number,
  limit = 64,
): Promise<DeskConditionalOrder[]> {
  return fetchJSON<DeskConditionalOrder[]>(
    `/api/v1/perp/conditionals?target=${encodeURIComponent(target)}&user_id=${encodeURIComponent(String(userId))}&limit=${limit}`,
  );
}

export function placeConditional(body: ConditionalBody): Promise<DeskConditionalResult> {
  return postJSON<DeskConditionalResult>("/api/v1/perp/conditional", body);
}

export function cancelConditional(
  target: string,
  userId: number,
  orderId: string,
): Promise<DeskConditionalOrder> {
  return postJSON<DeskConditionalOrder>(
    `/api/v1/perp/conditionals/${encodeURIComponent(orderId)}/cancel?target=${encodeURIComponent(target)}&user_id=${encodeURIComponent(String(userId))}`,
    {},
  );
}

export function cancel(body: {
  user_id: number;
  target: string;
  side: string;
  price: string;
  sequence: number;
}): Promise<DeskWriteResult> {
  return postJSON<DeskWriteResult>("/api/v1/orders/cancel", body);
}

export function amend(body: {
  user_id: number;
  target: string;
  side: string;
  price: string;
  sequence: number;
  new_price?: string;
  new_volume?: string;
}): Promise<DeskWriteResult> {
  return postJSON<DeskWriteResult>("/api/v1/orders/amend", body);
}

export function freezePreview(body: PlaceBody): Promise<{
  economics?: {
    freeze?: { amount: string; asset: string; role: string; basis: string; fee_rate: string; reference_price: string };
    maker?: unknown;
    taker?: unknown;
    perpetual?: { leverage: number; position: string; notional: string; initial_margin: string; fee: { amount: string; asset: string }; buffer: string };
    delivery?: {
      leverage: number;
      position: string;
      multiplier: string;
      notional_base: string;
      initial_margin: string;
      fee: { amount: string; asset: string };
      buffer: string;
    };
  };
  reason?: string;
}> {
  return postJSON("/api/v1/freeze", body);
}

export function newClientId(): string {
  if (window.crypto && typeof window.crypto.randomUUID === "function") {
    return `term-${window.crypto.randomUUID()}`;
  }
  return `term-${Date.now()}-${Math.random().toString(16).slice(2)}`;
}
