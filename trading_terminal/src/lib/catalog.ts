// Tradeable-target discovery.
//
// Binance clients learn what is listed from `exchangeInfo` (one per product):
// `/api/v3/exchangeInfo` for spot, `/fapi/v1/exchangeInfo` for USDⓈ-M
// perpetuals and `/eapi/v1/exchangeInfo` for options. The BFF keeps those
// shapes and adds a small set of `targetId`/`phase`/options extensions the
// terminal needs for order entry and the LiveContract lifecycle.
//
// `/demo/api/backends` remains the BFF's own catalog (the embedded WebUI still
// reads it) and is the compatibility fallback when an older BFF does not serve
// the three exchangeInfo surfaces yet.

import { fetchJSON, getBackends } from "./desk";
import type { DeskBackends, DeskTarget, MdInfo, SymbolInfo } from "./types";

// The discovery document is static catalog data but the BFF may still resolve
// option contracts on a cold start, so give it more room than a desk poll.
const DISCOVERY_TIMEOUT_MS = 15_000;

interface ExchangeSymbol {
  symbol: string;
  status?: string;
  /** Explicit lifecycle trading status from discovery (`TRADING`, `HALTED`, ...). */
  tradingStatus?: string;
  targetId?: string;
  label?: string;
  phase?: string;
  chainRevision?: number;
  group?: string;
  marketData?: boolean;
  marketDataSymbol?: string;
  ledger?: boolean;
  baseAsset?: string;
  quoteAsset?: string;
  underlying?: string;
  underlyingCode?: string;
  multiplier?: string;
  /** Symbol-level billboard accuracy for spot/perp discovery. */
  priceDecimals?: number | null;
  priceTick?: string | null;
  quantityDecimals?: number | null;
  quantityStep?: string | null;
  quoteDecimals?: number | null;
  // Options extensions.
  contractId?: number;
  optionsTarget?: number;
  pricer?: boolean;
  side?: string;
  strikePrice?: string;
  expiryDate?: number;
  lastTradeTs?: number | null;
  settlementTs?: number | null;
  cutoffTime?: number | null;
}

interface ExchangeInfo {
  symbols?: ExchangeSymbol[];
  optionSymbols?: ExchangeSymbol[];
}

export interface ExchangeCatalog extends DeskBackends {
  info: MdInfo;
}

export interface CatalogLoad {
  backends: DeskBackends;
  info: MdInfo;
  source: "exchangeInfo" | "backends";
}

function splitLabel(label: string | undefined): { base: string; quote: string } {
  const pair = (label ?? "").split("/");
  if (pair.length < 2) return { base: "", quote: "" };
  return {
    base: pair[0].trim(),
    quote: pair[1].trim().split(/\s+/)[0] ?? "",
  };
}

export function symbolFromExchange(
  raw: ExchangeSymbol,
  target: DeskTarget,
  product: "spot" | "perpetual" | "options",
): SymbolInfo {
  const feedSymbol =
    target.market_data_symbol?.trim() ||
    raw.marketDataSymbol?.trim() ||
    target.id;
  const fallbackPair = splitLabel(target.label ?? raw.label);
  const baseAsset =
    raw.baseAsset?.trim() ||
    (product === "options"
      ? raw.underlyingCode?.trim() ||
        target.options_underlying?.trim() ||
        raw.underlying?.trim() ||
        ""
      : fallbackPair.base);
  const quoteAsset =
    raw.quoteAsset?.trim() ||
    (product === "options" ? "USD" : fallbackPair.quote);
  const priceDecimals = raw.priceDecimals ?? target.price_decimals ?? null;
  const priceTick = raw.priceTick ?? target.price_tick ?? null;
  const quantityDecimals =
    raw.quantityDecimals ?? target.quantity_decimals ?? null;
  const quantityStep = raw.quantityStep ?? target.quantity_step ?? null;
  const quoteDecimals = raw.quoteDecimals ?? target.quote_decimals ?? null;
  return {
    symbol: feedSymbol,
    symbol_id: 0,
    marketDataSymbol: feedSymbol,
    targetId: raw.targetId?.trim() || target.id,
    apiSymbol: raw.symbol,
    contractId: target.options_contract ?? raw.contractId ?? null,
    base_asset: baseAsset,
    quote_asset: quoteAsset,
    priceDecimals,
    priceTick,
    quantityDecimals,
    quantityStep,
    quoteDecimals,
    price_decimals: priceDecimals,
    price_tick: priceTick,
    quantity_decimals: quantityDecimals,
    quantity_step: quantityStep,
    quote_decimals: quoteDecimals,
    underlying: raw.underlying?.trim() || target.options_underlying?.trim() || undefined,
    expiryDate: raw.expiryDate ?? target.options_expiry_ts ?? undefined,
    strikePrice: raw.strikePrice ?? target.options_strike ?? undefined,
    side: raw.side ?? target.options_right ?? undefined,
    multiplier: raw.multiplier,
    phase: target.phase,
    chainRevision: target.chain_revision,
    registration: null,
  };
}

export function infoFromTargets(targets: DeskTarget[]): MdInfo {
  const symbols: SymbolInfo[] = targets.map((target) => {
    const pair = splitLabel(target.label);
    const feedSymbol =
      target.market_data_symbol?.trim() || target.id;
    return {
      symbol: feedSymbol,
      symbol_id: 0,
      marketDataSymbol: feedSymbol,
      targetId: target.id,
      apiSymbol: target.options_symbol?.trim() || target.id.toUpperCase(),
      contractId: target.options_contract ?? null,
      base_asset: target.options_underlying?.trim() || pair.base,
      quote_asset: target.product === "options" ? "USD" : pair.quote,
      priceDecimals: target.price_decimals ?? null,
      priceTick: target.price_tick ?? null,
      quantityDecimals: target.quantity_decimals ?? null,
      quantityStep: target.quantity_step ?? null,
      quoteDecimals: target.quote_decimals ?? null,
      price_decimals: target.price_decimals ?? null,
      price_tick: target.price_tick ?? null,
      quantity_decimals: target.quantity_decimals ?? null,
      quantity_step: target.quantity_step ?? null,
      quote_decimals: target.quote_decimals ?? null,
      expiryDate: target.options_expiry_ts ?? undefined,
      strikePrice: target.options_strike ?? undefined,
      side: target.options_right ?? undefined,
      phase: target.phase,
      chainRevision: target.chain_revision,
      registration: null,
    };
  });
  return { symbols, fast_only: false, streams: [] };
}

export function targetIdFor(symbol: ExchangeSymbol, fallback: string): string {
  const configured = symbol.targetId?.trim();
  return configured && configured.length > 0 ? configured : fallback;
}

function phaseFor(symbol: ExchangeSymbol): string {
  const phase = symbol.phase?.trim();
  return phase && phase.length > 0 ? phase : "trading";
}

export function spotTarget(symbol: ExchangeSymbol): DeskTarget {
  const id = targetIdFor(symbol, symbol.symbol.toLowerCase());
  return {
    id,
    label: symbol.label?.trim() || symbol.symbol,
    product: "spot",
    phase: phaseFor(symbol),
    chain_revision: symbol.chainRevision ?? 0,
    group: symbol.group ?? "",
    market_data: symbol.marketData ?? true,
    market_data_symbol: symbol.marketDataSymbol?.trim() || id,
    price_decimals: symbol.priceDecimals ?? null,
    price_tick: symbol.priceTick ?? null,
    quantity_decimals: symbol.quantityDecimals ?? null,
    quantity_step: symbol.quantityStep ?? null,
    quote_decimals: symbol.quoteDecimals ?? null,
  };
}

export function perpTarget(symbol: ExchangeSymbol): DeskTarget {
  const id = targetIdFor(symbol, symbol.symbol.toLowerCase());
  return {
    id,
    label: symbol.label?.trim() || symbol.symbol,
    product: "perpetual",
    phase: phaseFor(symbol),
    chain_revision: symbol.chainRevision ?? 0,
    group: symbol.group ?? "",
    market_data: symbol.marketData ?? true,
    market_data_symbol: symbol.marketDataSymbol?.trim() || id,
    price_decimals: symbol.priceDecimals ?? null,
    price_tick: symbol.priceTick ?? null,
    quantity_decimals: symbol.quantityDecimals ?? null,
    quantity_step: symbol.quantityStep ?? null,
    quote_decimals: symbol.quoteDecimals ?? null,
  };
}

export function optionsTarget(symbol: ExchangeSymbol): DeskTarget | null {
  const right = symbol.side?.trim().toLowerCase();
  if (!symbol.contractId || !symbol.expiryDate || !symbol.strikePrice || !right) {
    return null;
  }
  const id = targetIdFor(symbol, symbol.symbol);
  return {
    id,
    label: symbol.label?.trim() || symbol.symbol,
    product: "options",
    options_ledger: symbol.ledger ?? true,
    options_contract: symbol.contractId,
    options_target: symbol.optionsTarget ?? null,
    options_pricer: symbol.pricer ?? false,
    options_underlying: symbol.underlyingCode?.trim() || "",
    options_symbol: symbol.symbol,
    options_expiry_ts: symbol.expiryDate,
    options_strike: symbol.strikePrice,
    options_right: right,
    phase: phaseFor(symbol),
    tradingStatus: symbol.tradingStatus,
    status: symbol.status,
    lastTradeTs: symbol.lastTradeTs ?? null,
    settlementTs: symbol.settlementTs ?? null,
    cutoffTime: symbol.cutoffTime ?? null,
    chain_revision: symbol.chainRevision ?? 0,
    group: symbol.group ?? "",
    market_data: symbol.marketData ?? true,
    market_data_symbol: symbol.marketDataSymbol?.trim() || "",
  };
}

/**
 * Merge the three Binance discovery documents into one target list. Returns
 * `null` when the documents are unavailable or an older BFF omits the
 * extensions (no `contractId`/`marketDataSymbol` on an option), so the caller
 * can use the legacy `/demo/api/backends` catalog.
 */
export function catalogFromExchangeInfo(
  spot: ExchangeSymbol[],
  perp: ExchangeSymbol[],
  options: ExchangeSymbol[],
): ExchangeCatalog | null {
  const targets: DeskTarget[] = [];
  const symbols: SymbolInfo[] = [];
  for (const symbol of spot) {
    const target = spotTarget(symbol);
    targets.push(target);
    symbols.push(symbolFromExchange(symbol, target, "spot"));
  }
  for (const symbol of perp) {
    const target = perpTarget(symbol);
    targets.push(target);
    symbols.push(symbolFromExchange(symbol, target, "perpetual"));
  }
  for (const symbol of options) {
    const target = optionsTarget(symbol);
    // A BFF that predates the exchangeInfo extensions still returns option
    // symbols, but without the contract/feed mapping the options page cannot
    // trade them. Let the legacy catalog answer instead of half-listing them.
    if (!target || !target.options_contract || !target.market_data_symbol) return null;
    targets.push(target);
    symbols.push(symbolFromExchange(symbol, target, "options"));
  }
  return {
    targets,
    info: { symbols, fast_only: false, streams: [] },
  };
}

export async function loadCatalog(): Promise<CatalogLoad> {
  const [spot, perp, options] = await Promise.allSettled([
    fetchJSON<ExchangeInfo>("/api/v3/exchangeInfo", {}, DISCOVERY_TIMEOUT_MS),
    fetchJSON<ExchangeInfo>("/fapi/v1/exchangeInfo", {}, DISCOVERY_TIMEOUT_MS),
    fetchJSON<ExchangeInfo>("/eapi/v1/exchangeInfo", {}, DISCOVERY_TIMEOUT_MS),
  ]);
  if (
    spot.status === "fulfilled" &&
    spot.value &&
    perp.status === "fulfilled" &&
    perp.value &&
    options.status === "fulfilled" &&
    options.value
  ) {
    try {
      const catalog = catalogFromExchangeInfo(
        spot.value.symbols ?? [],
        perp.value.symbols ?? [],
        options.value.optionSymbols ?? [],
      );
      if (catalog) {
        return { backends: catalog, info: catalog.info, source: "exchangeInfo" };
      }
    } catch {
      // A malformed/older discovery document falls through to the BFF
      // catalog rather than blanking the page.
    }
  }
  // Older BFF, partial discovery, or a transient product error: the legacy
  // catalog is still authoritative and includes every BFF target. Derive the
  // feed symbol metadata locally so the terminal never needs `/md/info`.
  const backends = await getBackends();
  return { backends, info: infoFromTargets(backends.targets), source: "backends" };
}
