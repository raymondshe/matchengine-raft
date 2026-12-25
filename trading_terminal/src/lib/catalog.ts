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

/**
 * Resolve the base/quote pair for an inverse delivery target. The BFF label
 * is usually `BTC/USD Delivery`; older/aliases look like `BTCUSD_QUARTER` or
 * `btcusd-quarter`, so fall back to the first alphanumeric token.
 */
export function deliveryPair(target: Pick<DeskTarget, "id" | "label" | "delivery_display_alias">): {
  base: string;
  quote: string;
} {
  const fromLabel = splitLabel(target.label);
  if (fromLabel.base && fromLabel.quote) return fromLabel;
  const candidates = [target.label, target.delivery_display_alias, target.id];
  for (const candidate of candidates) {
    if (!candidate) continue;
    const tokens = candidate
      .trim()
      .split(/[\s/_-]+/)
      .filter(Boolean);
    if (tokens.length === 0) continue;
    if (tokens.length >= 2 && /^(?:USD|USDT|USDC)$/i.test(tokens[1])) {
      return { base: tokens[0].toUpperCase(), quote: tokens[1].toUpperCase() };
    }
    const token = tokens[0].toUpperCase();
    const match = /^([A-Z0-9]+?)(USDT|USDC|USD)$/.exec(token);
    if (match?.[1] && match[2]) {
      return { base: match[1], quote: match[2] };
    }
    if (token.length >= 3) {
      return { base: token, quote: "USD" };
    }
  }
  return { base: "", quote: "USD" };
}

/** Stable feed/topic key for a BFF target (`market_data_symbol` or id). */
export function feedSymbolForTarget(target: Pick<DeskTarget, "id" | "market_data_symbol">): string {
  return target.market_data_symbol?.trim() || target.id;
}

export function targetForFeedSymbol(
  targets: readonly DeskTarget[],
  symbol: string | null | undefined,
): DeskTarget | undefined {
  if (!symbol) return undefined;
  return targets.find(
    (target) => feedSymbolForTarget(target) === symbol || target.id === symbol,
  );
}

/**
 * A delivery target is an active trading default only while its lifecycle is
 * TRADING and none of its cutoff/last-trade/expiry milestones has passed.
 * Expired/settled targets stay selectable but must not win default selection.
 */
export function isActiveDeliveryTarget(
  target: Pick<
    DeskTarget,
    | "phase"
    | "tradingStatus"
    | "cutoffTime"
    | "lastTradeTs"
    | "settlementTs"
    | "delivery_expiry_ts"
    | "delivery_last_trade_ts"
    | "delivery_settlement_ts"
  >,
  nowMs: number = Date.now(),
): boolean {
  const status = target.tradingStatus?.trim().toUpperCase() ?? "";
  const phase = target.phase?.trim().toLowerCase() ?? "";
  const lifecycle = status || (phase === "trading" ? "TRADING" : "");
  if (lifecycle !== "TRADING") return false;
  if (phase && phase !== "trading") return false;
  const deadlines = [
    target.cutoffTime,
    target.delivery_last_trade_ts,
    target.lastTradeTs,
    target.delivery_expiry_ts,
    target.delivery_settlement_ts,
    target.settlementTs,
  ].filter(
    (value): value is number =>
      typeof value === "number" && Number.isFinite(value) && value > 0,
  );
  return deadlines.every((deadline) => deadline > nowMs);
}

/** First active delivery target in catalog order, else the first delivery target. */
export function preferredDeliveryTarget(
  targets: readonly DeskTarget[],
  nowMs: number = Date.now(),
): DeskTarget | undefined {
  let fallback: DeskTarget | undefined;
  for (const target of targets) {
    if (target.product !== "delivery") continue;
    fallback ??= target;
    if (isActiveDeliveryTarget(target, nowMs)) return target;
  }
  return fallback;
}

/** Delivery feed entries with active contracts listed before expired/settled ones. */
export function orderDeliverySymbols<T extends { symbol: string }>(
  symbols: readonly T[],
  targetOf: (symbol: string) => DeskTarget | undefined,
  nowMs: number = Date.now(),
): T[] {
  const active: T[] = [];
  const inactive: T[] = [];
  for (const entry of symbols) {
    const target = targetOf(entry.symbol);
    if (target?.product !== "delivery") continue;
    (isActiveDeliveryTarget(target, nowMs) ? active : inactive).push(entry);
  }
  return [...active, ...inactive];
}

/** Preferred delivery feed entry for view switches and navigation defaults. */
export function preferredDeliverySymbol<T extends { symbol: string }>(
  symbols: readonly T[],
  targetOf: (symbol: string) => DeskTarget | undefined,
  nowMs: number = Date.now(),
): T | undefined {
  return orderDeliverySymbols(symbols, targetOf, nowMs)[0];
}

/**
 * Seed the active market on catalog load. `?view=delivery` and a previously
 * stored expired delivery contract resolve to the first active delivery
 * contract, falling back to catalog order only when none is active.
 */
export function seedMarketSymbol(
  backends: DeskBackends,
  info: MdInfo,
  stored: string | null,
  search: string,
  nowMs: number = Date.now(),
): string | null {
  const view = new URLSearchParams(search).get("view");
  const preferred =
    view === "perp" || view === "perpetuals"
      ? "perpetual"
      : view === "delivery" || view === "deliveries"
        ? "delivery"
        : view === "spot" || view === "trade"
          ? "spot"
          : null;
  const targets = backends.targets;
  const symbolOfTarget = (target: DeskTarget) =>
    target.market_data_symbol?.trim() || target.id;
  const known = (symbol: string | null | undefined): symbol is string =>
    Boolean(symbol && info.symbols.some((entry) => entry.symbol === symbol));
  if (stored) {
    const storedTarget = targets.find((entry) => symbolOfTarget(entry) === stored);
    const storedDeliveryActive =
      storedTarget?.product !== "delivery" ||
      (storedTarget !== undefined && isActiveDeliveryTarget(storedTarget, nowMs));
    if (
      storedTarget &&
      storedTarget.product !== "options" &&
      (!preferred || storedTarget.product === preferred) &&
      storedDeliveryActive &&
      known(stored)
    ) {
      return stored;
    }
  }
  const target =
    (preferred === "delivery"
      ? preferredDeliveryTarget(targets, nowMs)
      : preferred
        ? targets.find((entry) => entry.product === preferred)
        : undefined) ??
    targets.find((entry) => entry.product !== "options") ??
    targets[0];
  const candidate = target ? symbolOfTarget(target) : null;
  if (known(candidate)) return candidate;
  return (
    info.symbols.find((entry) => !entry.symbol.startsWith("!"))?.symbol ??
    info.symbols[0]?.symbol ??
    null
  );
}

function numberOrNull(value: number | string | null | undefined): number | null {
  if (value === null || value === undefined || value === "") return null;
  const parsed = Number(value);
  return Number.isFinite(parsed) ? parsed : null;
}

/** Build the feed/catalog symbol for an inverse delivery futures target. */
export function deliverySymbolFromTarget(target: DeskTarget): SymbolInfo {
  const pair = deliveryPair(target);
  const feedSymbol = feedSymbolForTarget(target);
  const priceDecimals = target.price_decimals ?? null;
  const priceTick = target.price_tick ?? null;
  const quantityDecimals = target.quantity_decimals ?? null;
  const quantityStep = target.quantity_step ?? null;
  const quoteDecimals = target.quote_decimals ?? null;
  const expiryDate = numberOrNull(target.delivery_expiry_ts);
  const lastTradeTs = numberOrNull(target.delivery_last_trade_ts ?? target.lastTradeTs);
  const settlementTs = numberOrNull(
    target.delivery_settlement_ts ?? target.settlementTs,
  );
  return {
    symbol: feedSymbol,
    symbol_id: 0,
    marketDataSymbol: feedSymbol,
    targetId: target.id,
    apiSymbol: target.delivery_display_alias?.trim() || target.id.toUpperCase(),
    contractId: numberOrNull(target.delivery_contract),
    base_asset: pair.base,
    quote_asset: pair.quote,
    product: "delivery",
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
    expiryDate: expiryDate ?? undefined,
    multiplier: target.delivery_multiplier ?? undefined,
    phase: target.phase,
    tradingStatus: target.tradingStatus,
    lastTradeTs: lastTradeTs ?? undefined,
    settlementTs: settlementTs ?? undefined,
    contractType: target.delivery_contract_type ?? undefined,
    displayAlias: target.delivery_display_alias ?? undefined,
    registration: null,
  };
}

export function symbolFromExchange(
  raw: ExchangeSymbol,
  target: DeskTarget,
  product: "spot" | "perpetual" | "options" | "delivery",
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
      : product === "delivery"
        ? deliveryPair(target).base
        : fallbackPair.base);
  const quoteAsset =
    raw.quoteAsset?.trim() ||
    (product === "options"
      ? "USD"
      : product === "delivery"
        ? deliveryPair(target).quote
        : fallbackPair.quote);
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
    expiryDate:
      raw.expiryDate ??
      target.options_expiry_ts ??
      (product === "delivery" ? target.delivery_expiry_ts ?? undefined : undefined),
    strikePrice: raw.strikePrice ?? target.options_strike ?? undefined,
    side: raw.side ?? target.options_right ?? undefined,
    multiplier:
      raw.multiplier ??
      (product === "delivery" ? target.delivery_multiplier ?? undefined : undefined),
    phase: target.phase,
    chainRevision: target.chain_revision,
    product,
    tradingStatus: target.tradingStatus,
    lastTradeTs:
      product === "delivery"
        ? target.delivery_last_trade_ts ?? target.lastTradeTs ?? undefined
        : undefined,
    settlementTs:
      product === "delivery"
        ? target.delivery_settlement_ts ?? target.settlementTs ?? undefined
        : undefined,
    contractType:
      product === "delivery" ? target.delivery_contract_type ?? undefined : undefined,
    displayAlias:
      product === "delivery" ? target.delivery_display_alias ?? undefined : undefined,
    registration: null,
  };
}

export function infoFromTargets(targets: DeskTarget[]): MdInfo {
  const symbols: SymbolInfo[] = targets.map((target) => {
    if (target.product === "delivery") return deliverySymbolFromTarget(target);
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
      product:
        target.product === "spot" ||
        target.product === "perpetual" ||
        target.product === "options"
          ? target.product
          : undefined,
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

/**
 * Merge delivery futures targets from the BFF `/api/v1/backends` catalog into
 * an exchangeInfo-derived catalog. Delivery is listed on the BFF catalog (not
 * the three spot/perp/options exchangeInfo documents), so the terminal reads
 * both and unions the delivery targets/symbols.
 */
export function mergeDeliveryTargets(
  catalog: ExchangeCatalog,
  targets: readonly DeskTarget[],
): ExchangeCatalog {
  const mergedTargets = [...catalog.targets];
  const mergedSymbols = [...catalog.info.symbols];
  let changed = false;
  for (const target of targets) {
    if (target.product !== "delivery") continue;
    if (!mergedTargets.some((entry) => entry.id === target.id)) {
      mergedTargets.push(target);
      changed = true;
    }
    const symbol = deliverySymbolFromTarget(target);
    if (
      symbol.symbol &&
      !mergedSymbols.some((entry) => entry.symbol === symbol.symbol)
    ) {
      mergedSymbols.push(symbol);
      changed = true;
    }
  }
  if (!changed) return catalog;
  return {
    ...catalog,
    targets: mergedTargets,
    info: { ...catalog.info, symbols: mergedSymbols },
  };
}

export async function loadCatalog(): Promise<CatalogLoad> {
  const [spot, perp, options, backendsResult] = await Promise.allSettled([
    fetchJSON<ExchangeInfo>("/api/v3/exchangeInfo", {}, DISCOVERY_TIMEOUT_MS),
    fetchJSON<ExchangeInfo>("/fapi/v1/exchangeInfo", {}, DISCOVERY_TIMEOUT_MS),
    fetchJSON<ExchangeInfo>("/eapi/v1/exchangeInfo", {}, DISCOVERY_TIMEOUT_MS),
    getBackends(),
  ]);
  const backendCatalog =
    backendsResult.status === "fulfilled" && backendsResult.value
      ? backendsResult.value
      : null;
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
        const merged = backendCatalog
          ? mergeDeliveryTargets(catalog, backendCatalog.targets ?? [])
          : catalog;
        return { backends: merged, info: merged.info, source: "exchangeInfo" };
      }
    } catch {
      // A malformed/older discovery document falls through to the BFF
      // catalog rather than blanking the page.
    }
  }
  // Older BFF, partial discovery, or a transient product error: the legacy
  // catalog is still authoritative and includes every BFF target. Derive the
  // feed symbol metadata locally so the terminal never needs `/md/info`.
  const backends = backendCatalog ?? (await getBackends());
  return { backends, info: infoFromTargets(backends.targets), source: "backends" };
}
