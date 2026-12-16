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
import type { DeskBackends, DeskTarget } from "./types";

// The discovery document is static catalog data but the BFF may still resolve
// option contracts on a cold start, so give it more room than a desk poll.
const DISCOVERY_TIMEOUT_MS = 15_000;

interface ExchangeSymbol {
  symbol: string;
  status?: string;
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
  underlyingCode?: string;
  side?: string;
  strikePrice?: string;
  expiryDate?: number;
}

interface ExchangeInfo {
  symbols?: ExchangeSymbol[];
  optionSymbols?: ExchangeSymbol[];
}

export interface CatalogLoad {
  backends: DeskBackends;
  source: "exchangeInfo" | "backends";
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
): DeskBackends | null {
  const targets: DeskTarget[] = [];
  for (const symbol of spot) targets.push(spotTarget(symbol));
  for (const symbol of perp) targets.push(perpTarget(symbol));
  for (const symbol of options) {
    const target = optionsTarget(symbol);
    // A BFF that predates the exchangeInfo extensions still returns option
    // symbols, but without the contract/feed mapping the options page cannot
    // trade them. Let the legacy catalog answer instead of half-listing them.
    if (!target || !target.options_contract || !target.market_data_symbol) return null;
    targets.push(target);
  }
  return { targets };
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
      if (catalog) return { backends: catalog, source: "exchangeInfo" };
    } catch {
      // A malformed/older discovery document falls through to the BFF
      // catalog rather than blanking the page.
    }
  }
  // Older BFF, partial discovery, or a transient product error: the legacy
  // catalog is still authoritative and includes every BFF target.
  return { backends: await getBackends(), source: "backends" };
}
