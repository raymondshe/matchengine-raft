// Order-desk REST client, ported from `order_system/web/app.js`
// (`fetchJSON`/`postJSON` and the ticket bodies).
//
// Every POST carries `X-Demo-Action: submit`; the BFF rejects requests
// without it. Same-origin via the nginx proxy keeps the BFF's Origin check
// happy (Origin host == proxied Host).

import type {
  ConditionalBody,
  DeskAssets,
  DeskBackends,
  DeskConditionalOrder,
  DeskConditionalResult,
  DeskEventPage,
  DeskOrderStatus,
  DeskPerpPosition,
  DeskState,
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

export async function fetchJSON<T>(
  url: string,
  options: RequestInit = {},
  timeoutMs = TIMEOUT_MS,
): Promise<T> {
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
    return body as T;
  } finally {
    clearTimeout(timer);
  }
}

function postJSON<T>(url: string, body: unknown): Promise<T> {
  return fetchJSON<T>(url, {
    method: "POST",
    headers: { "X-Demo-Action": "submit" },
    body: JSON.stringify(body),
  });
}

export function getBackends(): Promise<DeskBackends> {
  return fetchJSON<DeskBackends>("/api/v1/backends");
}

export function getState(
  target: string,
  depth = 20,
  userId?: number,
  options: { fresh?: boolean } = {},
): Promise<DeskState> {
  const user = userId === undefined ? "" : `&user_id=${encodeURIComponent(String(userId))}`;
  const fresh = options.fresh ? "&fresh=1" : "";
  // The target catalog is fetched once by `useDesk` and refreshed slowly; do
  // not repeat the full catalog in this one-second poll.
  return fetchJSON<DeskState>(
    `/api/v1/state?depth=${depth}&target=${encodeURIComponent(target)}${user}&include_backends=false${fresh}`,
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
