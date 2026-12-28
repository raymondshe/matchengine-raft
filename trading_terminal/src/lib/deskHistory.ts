// Per-user spot/perp order and fill history from the Binance-shaped BFF
// endpoints, plus client-side filters and CSV export. The raw engine event
// stream remains available only as a debug view.

import { DeskError } from "./desk";

export type HistoryProduct = "spot" | "perpetual";

export interface DeskTradeRow {
  id: string;
  tradeId: string;
  orderId: string;
  clientOrderId: string;
  symbol: string;
  side: string;
  price: string;
  qty: string;
  quoteQty: string;
  fee: string;
  feeAsset: string;
  role: "Maker" | "Taker";
  realizedPnl: string;
  time: number;
}

export interface DeskOrderRow {
  orderId: string;
  clientOrderId: string;
  symbol: string;
  side: string;
  type: string;
  status: string;
  price: string;
  qty: string;
  executedQty: string;
  quoteQty: string;
  time: number;
  updateTime: number;
}

export interface HistoryPage<T> {
  rows: T[];
  nextCursor: string | null;
  hasMore: boolean;
}

export interface HistoryQuery {
  product: HistoryProduct;
  target: string;
  userId: number;
  limit?: number;
  cursor?: string | null;
  orderId?: string | null;
  fromId?: string | null;
  startTime?: number | null;
  endTime?: number | null;
}

function text(value: unknown): string {
  if (value === null || value === undefined) return "";
  return String(value);
}

function num(value: unknown): number {
  const parsed = Number(value ?? 0);
  return Number.isFinite(parsed) ? parsed : 0;
}

function record(value: unknown): Record<string, unknown> {
  return value && typeof value === "object" ? (value as Record<string, unknown>) : {};
}

function descendingId(left: string, right: string): number {
  if (/^\d+$/.test(left) && /^\d+$/.test(right)) {
    const a = BigInt(left);
    const b = BigInt(right);
    return a === b ? 0 : a > b ? -1 : 1;
  }
  return right.localeCompare(left);
}

export function parseTradeRows(product: HistoryProduct, raw: unknown): DeskTradeRow[] {
  if (!Array.isArray(raw)) return [];
  const rows = raw.map<DeskTradeRow>((item) => {
    const row = record(item);
    const isSpot = product === "spot";
    const maker = isSpot ? row.isMaker === true : row.maker === true;
    const side = isSpot
      ? row.isBuyer === true
        ? "BUY"
        : "SELL"
      : text(row.side || (row.buyer === true ? "BUY" : "SELL")).toUpperCase();
    const id = text(row.tradeId ?? row.id);
    return {
      id: id || `${text(row.orderId)}:${num(row.time)}`,
      tradeId: id,
      orderId: text(row.orderId),
      clientOrderId: text(row.clientOrderId),
      symbol: text(row.symbol),
      side,
      price: text(row.price),
      qty: text(row.qty),
      quoteQty: text(row.quoteQty),
      fee: text(row.commission),
      feeAsset: text(row.commissionAsset),
      role: maker ? "Maker" : "Taker",
      realizedPnl: text(row.realizedPnl ?? "0"),
      time: num(row.time),
    };
  });
  // The BFF orders fills by time descending; keep the same deterministic
  // tie-break client-side so merged/historical pages never reshuffle.
  return rows.sort(
    (a, b) =>
      b.time - a.time ||
      descendingId(a.tradeId, b.tradeId) ||
      descendingId(a.orderId, b.orderId),
  );
}

export function parseOrderRows(raw: unknown): DeskOrderRow[] {
  if (!Array.isArray(raw)) return [];
  return raw.map((item) => {
    const row = record(item);
    return {
      orderId: text(row.orderId),
      clientOrderId: text(row.clientOrderId),
      symbol: text(row.symbol),
      side: text(row.side).toUpperCase(),
      type: text(row.type),
      status: text(row.status),
      price: text(row.price),
      qty: text(row.origQty ?? row.quantity),
      executedQty: text(row.executedQty),
      quoteQty: text(row.cummulativeQuoteQty),
      time: num(row.time ?? row.transactTime),
      updateTime: num(row.updateTime ?? row.time ?? row.transactTime),
    };
  });
}

function historyUrl(query: HistoryQuery, kind: "orders" | "trades"): string {
  const spot = query.product === "spot";
  const path =
    kind === "orders"
      ? spot
        ? "/api/v3/allOrders"
        : "/fapi/v1/allOrders"
      : spot
        ? "/api/v3/myTrades"
        : "/fapi/v1/userTrades";
  const params = new URLSearchParams({
    symbol: query.target,
    userId: String(query.userId),
    limit: String(query.limit ?? 100),
  });
  if (query.cursor) params.set("cursor", query.cursor);
  if (query.orderId) params.set("orderId", query.orderId);
  if (query.fromId) params.set("fromId", query.fromId);
  if (query.startTime) params.set("startTime", String(query.startTime));
  if (query.endTime) params.set("endTime", String(query.endTime));
  return `${path}?${params.toString()}`;
}

async function fetchPage<T>(
  query: HistoryQuery,
  kind: "orders" | "trades",
  parse: (raw: unknown) => T[],
  signal?: AbortSignal,
): Promise<HistoryPage<T>> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 8_000);
  const onAbort = () => controller.abort();
  if (signal) {
    if (signal.aborted) controller.abort();
    else signal.addEventListener("abort", onAbort, { once: true });
  }
  try {
    const response = await fetch(historyUrl(query, kind), {
      signal: controller.signal,
      headers: { "Content-Type": "application/json" },
    });
    const body = (await response.json().catch(() => null)) as unknown;
    if (!response.ok) {
      const message =
        (record(record(body).error).message as string | undefined) ??
        (typeof record(body).msg === "string" ? (record(body).msg as string) : undefined) ??
        `${response.status} ${response.statusText}`;
      throw new DeskError(message, response.status, body);
    }
    const hasMore = response.headers.get("X-Has-More") === "true";
    return {
      rows: parse(body),
      nextCursor: hasMore ? response.headers.get("X-Next-Cursor") : null,
      hasMore,
    };
  } finally {
    clearTimeout(timer);
    signal?.removeEventListener("abort", onAbort);
  }
}

export function fetchDeskTrades(
  query: HistoryQuery,
  signal?: AbortSignal,
): Promise<HistoryPage<DeskTradeRow>> {
  return fetchPage(query, "trades", (raw) => parseTradeRows(query.product, raw), signal);
}

export function fetchDeskOrders(
  query: HistoryQuery,
  signal?: AbortSignal,
): Promise<HistoryPage<DeskOrderRow>> {
  return fetchPage(query, "orders", parseOrderRows, signal);
}

export interface TradeFilters {
  side?: "all" | "BUY" | "SELL";
  role?: "all" | "Maker" | "Taker";
  fromMs?: number | null;
  toMs?: number | null;
  query?: string;
}

export function filterTrades(rows: DeskTradeRow[], filters: TradeFilters): DeskTradeRow[] {
  const needle = (filters.query ?? "").trim().toLowerCase();
  return rows.filter((row) => {
    if (filters.side && filters.side !== "all" && row.side !== filters.side) return false;
    if (filters.role && filters.role !== "all" && row.role !== filters.role) return false;
    if (filters.fromMs && row.time < filters.fromMs) return false;
    if (filters.toMs && row.time > filters.toMs) return false;
    if (needle) {
      const hay = `${row.symbol} ${row.orderId} ${row.clientOrderId} ${row.side} ${row.role}`.toLowerCase();
      if (!hay.includes(needle)) return false;
    }
    return true;
  });
}

export interface OrderFilters {
  side?: "all" | "BUY" | "SELL";
  status?: string;
  fromMs?: number | null;
  toMs?: number | null;
  query?: string;
}

export function filterOrders(rows: DeskOrderRow[], filters: OrderFilters): DeskOrderRow[] {
  const needle = (filters.query ?? "").trim().toLowerCase();
  const status = (filters.status ?? "all").toUpperCase();
  return rows.filter((row) => {
    if (filters.side && filters.side !== "all" && row.side !== filters.side) return false;
    if (status !== "ALL" && status !== "" && row.status.toUpperCase() !== status) return false;
    if (filters.fromMs && row.time < filters.fromMs) return false;
    if (filters.toMs && row.time > filters.toMs) return false;
    if (needle) {
      const hay = `${row.symbol} ${row.orderId} ${row.clientOrderId} ${row.side} ${row.type} ${row.status}`.toLowerCase();
      if (!hay.includes(needle)) return false;
    }
    return true;
  });
}

export function csvCell(value: string | number): string {
  const raw = String(value ?? "");
  return /[",\n]/.test(raw) ? `"${raw.replaceAll('"', '""')}"` : raw;
}

export function tradesCsv(rows: DeskTradeRow[]): string {
  const header = [
    "time",
    "symbol",
    "tradeId",
    "orderId",
    "clientOrderId",
    "side",
    "role",
    "price",
    "qty",
    "quoteQty",
    "fee",
    "feeAsset",
    "realizedPnl",
  ];
  const lines = rows.map((row) =>
    [
      row.time,
      row.symbol,
      row.tradeId,
      row.orderId,
      row.clientOrderId,
      row.side,
      row.role,
      row.price,
      row.qty,
      row.quoteQty,
      row.fee,
      row.feeAsset,
      row.realizedPnl,
    ]
      .map(csvCell)
      .join(","),
  );
  return [header.join(","), ...lines].join("\n");
}

export function ordersCsv(rows: DeskOrderRow[]): string {
  const header = [
    "time",
    "symbol",
    "orderId",
    "clientOrderId",
    "side",
    "type",
    "status",
    "price",
    "qty",
    "executedQty",
    "quoteQty",
  ];
  const lines = rows.map((row) =>
    [
      row.time,
      row.symbol,
      row.orderId,
      row.clientOrderId,
      row.side,
      row.type,
      row.status,
      row.price,
      row.qty,
      row.executedQty,
      row.quoteQty,
    ]
      .map(csvCell)
      .join(","),
  );
  return [header.join(","), ...lines].join("\n");
}

export function downloadCsv(filename: string, content: string): void {
  if (typeof window === "undefined") return;
  const blob = new Blob([content], { type: "text/csv;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = filename;
  document.body.appendChild(link);
  link.click();
  link.remove();
  URL.revokeObjectURL(url);
}
