// Human-readable mapping for order-desk, wallet, feed and options errors.
// One mapper keeps technical BFF/engine codes out of trader-facing banners.

export interface ErrorDetails {
  status: number | null;
  code: number | string | null;
  kind: string;
  message: string;
  retryable: boolean;
  retryAfterMs: number | null;
}

function record(value: unknown): Record<string, unknown> | null {
  return value && typeof value === "object" ? (value as Record<string, unknown>) : null;
}

function textOf(value: unknown): string {
  if (value instanceof Error) return value.message;
  if (typeof value === "string") return value;
  if (value === null || value === undefined) return "";
  return String(value);
}

export function errorDetails(error: unknown): ErrorDetails {
  const root = record(error);
  const body = record(root?.body);
  const nested = record(body?.error);
  const codeValue = body?.code ?? nested?.code ?? root?.code ?? null;
  const kindValue =
    body?.kind ??
    nested?.kind ??
    root?.kind ??
    (typeof codeValue === "number" && codeValue === -1121
      ? "invalid_symbol"
      : "");
  const messageValue =
    (typeof body?.msg === "string" && body.msg) ||
    (typeof nested?.message === "string" && nested.message) ||
    (typeof body?.message === "string" && body.message) ||
    textOf(error) ||
    (typeof root?.status === "number" ? `HTTP ${root.status}` : "Request failed");
  const retryAfterMs =
    typeof body?.retryAfterMs === "number"
      ? body.retryAfterMs
      : typeof nested?.retryAfterMs === "number"
        ? nested.retryAfterMs
        : null;
  return {
    status: typeof root?.status === "number" ? root.status : null,
    code: typeof codeValue === "number" || typeof codeValue === "string" ? codeValue : null,
    kind: typeof kindValue === "string" ? kindValue : "",
    message: String(messageValue),
    retryable: body?.retryable === true || nested?.retryable === true || retryAfterMs !== null,
    retryAfterMs,
  };
}

function errorCode(error: unknown): string {
  return errorDetails(error).message.trim();
}

export function isTargetClosedError(error: unknown): boolean {
  const details = errorDetails(error);
  const text = `${details.kind} ${details.message} ${textOf(error)}`.toLowerCase();
  return text.includes("target_closed") || text.includes("target_closed");
}

const MESSAGE_MAP: Array<[RegExp, string]> = [
  [/target_closed/i, "This market is temporarily closed for new orders. Existing orders can still be cancelled."],
  [/options_contract_not_trading|contract_not_trading/i, "This contract is not accepting new risk. Reduce-only and cancellations remain available."],
  [/options_close_only|close_only/i, "This account or contract is close-only; only reduce-only orders and cancellations are allowed."],
  [/options_stale_risk|\bstale_risk\b/i, "The margin quote expired. A fresh quote was requested; review it and submit again."],
  [/perp_price_band|price_band/i, "The limit price is outside the allowed band around the current mark. Move it closer to the mark."],
  [/perp_mark_stale/i, "The perpetual mark is stale; new risk is disabled until a fresh mark arrives."],
  [/perp_mark_unhealthy/i, "The perpetual mark source is unhealthy; new risk is disabled until the index recovers."],
  [/perp_mark_unavailable/i, "The perpetual mark source is unavailable; try again shortly."],
  [/perp_read_budget|resource_exhausted/i, "The ledger is busy. Please retry in a moment."],
  [/insufficient_collateral/i, "There is not enough available collateral for this order or transfer."],
  [/insufficient_funds|insufficient_hold|insufficient balance/i, "There is not enough available balance for this request."],
  [/duplicate_client_key|duplicate order id/i, "This client order id was already used with different order parameters."],
  [/order_not_found|unknown order/i, "The order is no longer resting; refresh the open orders list."],
  [/bridge_not_backed/i, "The collateral bridge is not fully backed right now; new risk is paused."],
  [/invalid_order/i, "The engine rejected the order shape. Check the price tick, quantity step and order type."],
  [/failed to deserialize|deserialize|invalid digit|invalid type|bad request|400 bad request|expected value|eof while parsing/i, "Enter a valid value for the selected field."],
  [/failed to fetch|networkerror|load failed/i, "The order desk is unreachable. Check the connection and retry."],
  [/timeout|timed out|504/i, "The request timed out. The intent may still be pending; check history before retrying."],
  [/rate limit|too many requests|429/i, "The desk is rate-limiting requests. Please retry shortly."],
];

export function humanizeDeskError(error: unknown): string {
  const details = errorDetails(error);
  const combined = `${details.kind} ${details.message} ${textOf(error)}`.trim();
  for (const [pattern, replacement] of MESSAGE_MAP) {
    if (pattern.test(combined)) return replacement;
  }
  const raw = details.message.trim();
  if (!raw) return "The request failed. Please retry.";
  // Strip technical prefixes such as "options rejected:" while preserving a
  // human-written backend sentence.
  const cleaned = raw
    .replace(/^(options|perp|spot)\s+rejected:\s*/i, "")
    .replace(/^Error:\s*/i, "")
    .trim();
  if (!cleaned) return "The request failed. Please retry.";
  return cleaned;
}

export { errorCode };
