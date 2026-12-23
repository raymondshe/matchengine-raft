// Public options book/tape reads.
//
// The preferred source is the market-data WebSocket when the global terminal
// service advertises the contract's feed symbol. A dedicated options feed is
// not necessarily proxied by every terminal deployment, so the page also
// supports the BFF's Binance-compatible `/eapi/v1/depth|trades|klines` reads.
// Both paths return the same normalized shapes.

import { decimalParts } from "./decimal";
import type { Bar } from "./bars";
import type { OptionChainRow, OptionContract } from "./options";
import type { DeskTarget, MdOptionContract, SymbolInfo } from "./types";

const TIMEOUT_MS = 8000;

/** Feed symbol for a target. Hand-written targets default to the target id. */
export function marketDataSymbol(target: DeskTarget): string {
  return target.market_data_symbol?.trim() || target.id;
}

/** Identity of the selected option contract used to resolve its feed topic. */
export interface OptionFeedIdentity {
  /** Options-ledger contract id (NOT the market-data symbol_id). */
  contractId: number;
  symbol?: string;
  expiryTs?: number;
  strike?: string;
  right?: string;
  underlying?: string;
}

export function optionFeedIdentity(
  target: DeskTarget | null,
  contract: OptionContract | null,
  row: OptionChainRow | null,
): OptionFeedIdentity {
  const symbol =
    contract?.symbol?.trim() ||
    row?.symbol?.trim() ||
    target?.options_symbol?.trim() ||
    "";
  return {
    contractId:
      target?.options_contract ?? contract?.contractId ?? row?.contract ?? 0,
    symbol,
    expiryTs:
      contract?.expiryTs ?? row?.expiryTs ?? target?.options_expiry_ts ?? undefined,
    strike:
      contract?.strike ?? row?.strike ?? target?.options_strike ?? undefined,
    right:
      contract?.right ?? row?.right ?? target?.options_right ?? undefined,
    underlying:
      target?.options_underlying?.trim() ||
      contract?.underlying?.trim() ||
      (symbol.includes("-") ? symbol.split("-")[0] : ""),
  };
}

function normalizeRight(value: string | undefined): string {
  const lower = value?.trim().toLowerCase() ?? "";
  if (!lower) return "";
  if (lower.startsWith("c")) return "call";
  if (lower.startsWith("p")) return "put";
  return lower;
}

function underlyingBase(value: string | undefined): string {
  const compact = (value ?? "").toUpperCase().replace(/[^A-Z0-9]/g, "");
  for (const suffix of ["USDT", "USDC", "USD"]) {
    if (compact.length > suffix.length && compact.endsWith(suffix)) {
      return compact.slice(0, -suffix.length);
    }
  }
  return compact;
}

function sameDecimalValue(left: string, right: string): boolean {
  const a = decimalParts(left);
  const b = decimalParts(right);
  if (!a || !b) return left.trim() === right.trim();
  const scale = Math.max(a.scale, b.scale);
  return (
    a.digits * 10n ** BigInt(scale - a.scale) ===
    b.digits * 10n ** BigInt(scale - b.scale)
  );
}

function registrationContractMatches(
  contract: MdOptionContract | null | undefined,
  identity: OptionFeedIdentity,
): boolean {
  if (!contract) return false;
  if (
    identity.expiryTs !== undefined &&
    (contract.expiry_ts === undefined || contract.expiry_ts !== identity.expiryTs)
  ) {
    return false;
  }
  if (
    identity.strike !== undefined &&
    (contract.strike === undefined ||
      !sameDecimalValue(identity.strike, contract.strike))
  ) {
    return false;
  }
  const right = normalizeRight(identity.right);
  if (right && normalizeRight(contract.right) !== right) return false;
  const underlying = underlyingBase(identity.underlying);
  const registeredUnderlying = underlyingBase(contract.underlying);
  if (
    underlying &&
    registeredUnderlying &&
    underlying !== registeredUnderlying
  ) {
    return false;
  }
  return (
    identity.expiryTs !== undefined ||
    identity.strike !== undefined ||
    right !== ""
  );
}

function symbolTermsMatch(
  symbol: SymbolInfo,
  identity: OptionFeedIdentity,
): boolean {
  if (
    symbol.expiryDate === undefined &&
    symbol.strikePrice === undefined &&
    !symbol.side
  ) {
    return false;
  }
  if (
    identity.expiryTs !== undefined &&
    symbol.expiryDate !== identity.expiryTs
  ) {
    return false;
  }
  if (
    identity.strike !== undefined &&
    (symbol.strikePrice === undefined ||
      !sameDecimalValue(identity.strike, symbol.strikePrice))
  ) {
    return false;
  }
  const right = normalizeRight(identity.right);
  if (right && normalizeRight(symbol.side) !== right) return false;
  const underlying = underlyingBase(identity.underlying);
  const symbolUnderlying = underlyingBase(symbol.underlying);
  if (underlying && symbolUnderlying && underlying !== symbolUnderlying) {
    return false;
  }
  return true;
}


/**
 * Resolve the market-data feed symbol for an option contract.
 *
 * Binance-style discovery publishes the feed identity in the three
 * `exchangeInfo` documents (`marketDataSymbol`/`contractId`/`targetId` plus
 * the contract terms). Prefer that explicit identity, then contract terms, and
 * only use the legacy `symbol_id` fallback for old registration rows.
 */
export function resolveOptionFeedSymbol(
  symbols: readonly SymbolInfo[],
  identity: OptionFeedIdentity,
  explicitSymbol?: string | null,
): string {
  if (symbols.length === 0) return "";
  const explicit = explicitSymbol?.trim() ?? "";
  if (explicit && symbols.some((symbol) => symbol.symbol === explicit)) {
    return explicit;
  }
  if (identity.contractId > 0) {
    const explicitContract = symbols.find(
      (symbol) =>
        symbol.contractId === identity.contractId ||
        symbol.registration?.contract_id === identity.contractId,
    );
    if (explicitContract) {
      return (
        explicitContract.marketDataSymbol?.trim() ||
        explicitContract.registration?.market_data_symbol?.trim() ||
        explicitContract.symbol
      );
    }
  }
  const registered = symbols.filter((symbol) => {
    const registration = symbol.registration;
    return Boolean(
      registration && (registration.product === "option" || registration.contract),
    );
  });
  if (identity.contractId > 0) {
    const suffix = `-${identity.contractId}`;
    const idMatches = registered.filter((symbol) =>
      symbol.registration?.registration_id?.trim().endsWith(suffix),
    );
    if (idMatches.length === 1) return idMatches[0].symbol;
    if (idMatches.length > 1) {
      const narrowed = idMatches.filter((symbol) =>
        registrationContractMatches(symbol.registration?.contract, identity),
      );
      if (narrowed.length === 1) return narrowed[0].symbol;
    }
  }
  const termMatches = registered.filter((symbol) =>
    registrationContractMatches(symbol.registration?.contract, identity),
  );
  if (termMatches.length === 1) return termMatches[0].symbol;
  // exchangeInfo-derived symbols carry canonical terms directly (no
  // registration object), so match those too.
  const directTermMatches = symbols.filter((symbol) =>
    symbolTermsMatch(symbol, identity),
  );
  if (directTermMatches.length === 1) return directTermMatches[0].symbol;
  if (identity.contractId > 0) {
    const legacy = symbols.filter(
      (symbol) => !symbol.registration && symbol.symbol_id === identity.contractId,
    );
    if (legacy.length === 1) return legacy[0].symbol;
  }
  return "";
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
 * Parse Binance-style `/eapi/v1/klines` rows into chart bars.
 *
 * `/klines` densifies quiet windows with the previous close and zero volume,
 * so a zero-volume bar with positive OHLC is a valid flat candle. Only rows
 * with a non-positive OHLC value (pre-listing zero fills from an older
 * market-data service) are skipped.
 */
export function parseOptionKlines(rows: unknown[]): Bar[] {
  const bars: Bar[] = [];
  for (const row of rows) {
    if (!Array.isArray(row) || row.length < 6) continue;
    const openMs = Number(row[0]);
    const values = [row[1], row[2], row[3], row[4], row[5]].map(Number);
    if (!Number.isFinite(openMs) || openMs <= 0 || !values.every(Number.isFinite)) continue;
    if (values.slice(0, 4).some((value) => value <= 0)) continue;
    const last = row[row.length - 1];
    bars.push({
      time: Math.floor(openMs / 1_000),
      open: values[0],
      high: values[1],
      low: values[2],
      close: values[3],
      volume: values[4],
      closed: last === true || last === 1 || last === "1",
    });
  }
  return bars;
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
