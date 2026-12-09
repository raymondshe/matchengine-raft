// Public options book/tape reads.
//
// The preferred source is the market-data WebSocket when the global terminal
// service advertises the contract's feed symbol. A dedicated options feed is
// not necessarily proxied by every terminal deployment, so the page also
// supports the BFF's Binance-compatible `/eapi/v1/depth|trades|klines` reads.
// Both paths return the same normalized shapes.

import type { DeskTarget, MdInfo } from "./types";

const TIMEOUT_MS = 8000;

export interface MarketDataProbe {
  info: MdInfo;
  /** Same-origin WebSocket route, `/mdopt/ws` or `/md/ws`. */
  wsUrl: string;
}

let mdInfo: Promise<MarketDataProbe | null> | null = null;

/**
 * Cached feed probe. `/mdopt` is the optional options-cell feed route; when
 * the deployment does not proxy it, the global `/md` service is used. A failed
 * probe disables the WS path and the page falls back to the BFF reads.
 */
export function loadMarketDataInfo(): Promise<MarketDataProbe | null> {
  if (mdInfo === null) {
    mdInfo = (async () => {
      for (const [base, wsUrl] of [
        ["/mdopt", "/mdopt/ws"],
        ["/md", "/md/ws"],
      ] as const) {
        try {
          const response = await fetch(`${base}/info`);
          if (!response.ok) continue;
          return { info: (await response.json()) as MdInfo, wsUrl };
        } catch {
          // Try the next route.
        }
      }
      return null;
    })();
  }
  return mdInfo;
}

/** Feed symbol for a target. Hand-written targets default to the target id. */
export function marketDataSymbol(target: DeskTarget): string {
  return target.market_data_symbol?.trim() || target.id;
}

export interface OptionDepth {
  bids: [string, string][];
  asks: [string, string][];
  lastUpdateId: number;
}

export interface OptionTrade {
  id: number;
  price: string;
  qty: string;
  /** 1 = taker buy, -1 = taker sell (Binance options convention). */
  side: number;
  time: number;
}

interface EapiErrorBody {
  code?: number;
  msg?: string;
}

async function fetchJson<T>(url: string): Promise<T> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), TIMEOUT_MS);
  try {
    const response = await fetch(url, { signal: controller.signal });
    const body = (await response.json().catch(() => null)) as
      | (T & EapiErrorBody)
      | null;
    if (!response.ok) {
      const message = body?.msg ?? `${response.status} ${response.statusText}`;
      throw new Error(message);
    }
    return body as T;
  } finally {
    clearTimeout(timer);
  }
}

function symbolQuery(symbol: string): string {
  return new URLSearchParams({ symbol }).toString();
}

export async function getOptionDepth(symbol: string, limit = 20): Promise<OptionDepth> {
  const body = await fetchJson<{
    bids?: [string, string][];
    asks?: [string, string][];
    lastUpdateId?: number;
  }>(`/eapi/v1/depth?${symbolQuery(symbol)}&limit=${limit}`);
  return {
    bids: Array.isArray(body.bids) ? body.bids : [],
    asks: Array.isArray(body.asks) ? body.asks : [],
    lastUpdateId: Number(body.lastUpdateId ?? 0),
  };
}

export async function getOptionTrades(symbol: string, limit = 50): Promise<OptionTrade[]> {
  const body = await fetchJson<OptionTrade[]>(
    `/eapi/v1/trades?${symbolQuery(symbol)}&limit=${limit}`,
  );
  if (!Array.isArray(body)) return [];
  return body
    .map((row) => ({
      id: Number(row.id ?? 0),
      price: String(row.price ?? ""),
      qty: String(row.qty ?? ""),
      side: Number(row.side ?? 0),
      time: Number(row.time ?? 0),
    }))
    .filter((row) => row.id > 0 && row.time > 0 && Number(row.price) > 0);
}

/**
 * Historical klines for the contract chart. Returns the Binance-style rows
 * (`[openMs, open, high, low, close, volume, ..., closed]`) untouched so the
 * caller can narrow them with the same parser as the spot chart.
 */
export async function getOptionKlines(
  symbol: string,
  interval: string,
  limit = 500,
): Promise<unknown[]> {
  const body = await fetchJson<unknown>(
    `/eapi/v1/klines?${symbolQuery(symbol)}&interval=${encodeURIComponent(interval)}&limit=${limit}`,
  );
  return Array.isArray(body) ? body : [];
}
