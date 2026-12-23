// Client-side spot freeze estimate used between private order patches and the
// next authoritative `/state` read. Mirrors the BFF's spot policy in
// `order_system/src/freeze.rs` for resting orders; unsupported policies return
// null so the UI keeps `—` until the fresh state response arrives.

import { addDecimalStrings, compareDecimalStrings, decimalParts, signedDecimalParts } from "./decimal";
import type { DeskOrderEntry, Economics, Freeze, SymbolConfig } from "./types";

interface Scaled {
  units: bigint;
  scale: number;
}

function renderScaled(value: Scaled): string {
  const scale = Math.max(0, value.scale);
  const text = value.units.toString().padStart(scale + 1, "0");
  const whole = text.slice(0, text.length - scale) || "0";
  const fraction = scale > 0 ? text.slice(text.length - scale).replace(/0+$/, "") : "";
  return fraction ? `${whole}.${fraction}` : whole;
}

function multiply(left: string, right: string): Scaled | null {
  const a = decimalParts(left);
  const b = decimalParts(right);
  if (!a || !b) return null;
  return { units: a.digits * b.digits, scale: a.scale + b.scale };
}

function ceilToStep(value: string, step: string): string | null {
  const amount = decimalParts(value);
  const unit = decimalParts(step);
  if (!amount || !unit || unit.digits <= 0n) return null;
  const scale = Math.max(amount.scale, unit.scale);
  const amountUnits = amount.digits * 10n ** BigInt(scale - amount.scale);
  const unitUnits = unit.digits * 10n ** BigInt(scale - unit.scale);
  const rounded = ((amountUnits + unitUnits - 1n) / unitUnits) * unitUnits;
  return renderScaled({ units: rounded, scale });
}

function precisionStep(decimals: number): string {
  const clamped = Math.max(0, Math.min(18, Math.trunc(decimals)));
  if (clamped === 0) return "1";
  return `0.${"0".repeat(clamped - 1)}1`;
}

function baseStep(config: SymbolConfig): string {
  const precision = precisionStep(config.base_asset.decimals);
  const lot = config.base_lot?.trim();
  if (!lot || !decimalParts(lot) || decimalParts(lot)?.digits === 0n) return precision;
  return compareDecimalStrings(lot, precision) >= 0 ? lot : precision;
}

function isPositive(value: string | null | undefined): value is string {
  if (!value) return false;
  const parsed = decimalParts(value);
  return Boolean(parsed && parsed.digits > 0n);
}

function isImmediate(tif: string | undefined): boolean {
  const value = (tif ?? "").trim().toUpperCase();
  return value === "IOC" || value === "FOK";
}

function validRate(value: string | undefined): string | null {
  if (!value) return null;
  const parsed = signedDecimalParts(value);
  if (!parsed) return null;
  // Freeze estimates clamp fee rebates to zero (matching the BFF).
  return parsed.negative ? "0" : value.trim();
}

function rateForOrder(order: DeskOrderEntry["order"]): { role: string; rate: string } | null {
  const stop = isPositive(order.stop_price);
  const canRest = order.live === "Limit" && !stop && !isImmediate(order.tif as string | undefined);
  if (!canRest) {
    const rate = validRate(order.taker_fee_rate);
    return rate === null ? null : { role: "taker", rate };
  }
  const rate = validRate(order.maker_fee_rate);
  return rate === null ? null : { role: "maker", rate };
}

export function estimateSpotFreeze(
  order: DeskOrderEntry["order"],
  config: SymbolConfig | null | undefined,
  fallbackPrice?: string | null,
): Freeze | null {
  if (!config) return null;
  const policy = (config.fee_asset_policy ?? "").trim().toLowerCase();
  const side = order.side === "Sell" ? "sell" : order.side === "Buy" ? "buy" : "";
  if (!side) return null;
  const price = isPositive(order.price)
    ? order.price
    : isPositive(order.stop_price)
      ? order.stop_price
      : order.live === "Market" && isPositive(fallbackPrice)
        ? fallbackPrice
        : null;
  if (!price) return null;
  const unit = (order.volume_unit ?? "base").trim().toLowerCase();
  if (unit !== "base") return null;
  const volume = addDecimalStrings(order.volume, order.hidden_volume ?? "0");
  if (!isPositive(volume)) return null;
  const quote = multiply(price, volume);
  if (!quote) return null;
  const quoteText = renderScaled(quote);
  const role = rateForOrder(order);
  const roleName = role?.role ?? (order.live === "Limit" && !isPositive(order.stop_price) && !isImmediate(order.tif as string | undefined) ? "maker" : "taker");
  const rate = role?.rate ?? "0";
  const quoteAsset = config.quote_asset.code;
  const baseAsset = config.base_asset.code;
  const quoteRounded = ceilToStep(quoteText, precisionStep(config.quote_asset.decimals));
  const baseRounded = ceilToStep(volume, baseStep(config));
  if (!quoteRounded || !baseRounded) return null;

  if (policy === "received") {
    if (side === "buy") {
      return {
        amount: quoteRounded,
        asset: quoteAsset,
        role: roleName,
        basis: "quote_notional",
        fee_rate: rate,
        reference_price: price,
      };
    }
    return {
      amount: baseRounded,
      asset: baseAsset,
      role: roleName,
      basis: "base_principal",
      fee_rate: rate,
      reference_price: price,
    };
  }

  if (!role) return null;
  if (policy === "quote") {
    if (side === "buy") {
      const fee = multiply(quoteText, role.rate);
      if (!fee) return null;
      const feeText = renderScaled(fee);
      const total = ceilToStep(addDecimalStrings(quoteText, feeText), precisionStep(config.quote_asset.decimals));
      if (!total) return null;
      return {
        amount: total,
        asset: quoteAsset,
        role: role.role,
        basis: "quote_notional_plus_fee",
        fee_rate: role.rate,
        reference_price: price,
      };
    }
    return {
      amount: baseRounded,
      asset: baseAsset,
      role: role.role,
      basis: "base_principal",
      fee_rate: role.rate,
      reference_price: price,
    };
  }

  if (policy === "base") {
    const notional = multiply(volume, price);
    const fee = multiply(volume, role.rate);
    const feeQuote = fee ? multiply(renderScaled(fee), price) : null;
    if (!notional || !feeQuote) return null;
    const notionalText = renderScaled(notional);
    const collateral = compareDecimalStrings(quoteText, notionalText) >= 0 ? quoteText : notionalText;
    const total = ceilToStep(
      addDecimalStrings(collateral, renderScaled(feeQuote)),
      precisionStep(config.quote_asset.decimals),
    );
    if (!total) return null;
    return {
      amount: total,
      asset: quoteAsset,
      role: role.role,
      basis: "quote_collateral_plus_fee",
      fee_rate: role.rate,
      reference_price: price,
    };
  }

  return null;
}

// ---------- derivative (perpetual / inverse delivery) freeze estimates ----------
//
// The BFF `/state` returns authoritative `economics`, but private execution
// reports carry none. These helpers mirror `order_system/src/freeze.rs`'s
// fixed-point (18-decimal raw i128) math so amended/new rows can be re-priced
// immediately from the per-order leverage/reduce-only metadata carried by the
// previous row or a sibling resting order.

const FIXED_SCALE = 18;
const FIXED_ONE = 10n ** BigInt(FIXED_SCALE);
const I128_MAX = (1n << 127n) - 1n;
const I128_MIN = -(1n << 127n);
/** One base-asset precision unit (`1e-8`) used by the delivery ledger. */
const DELIVERY_BASE_STEP = 10n ** 10n;

function parseFixedRaw(value: string | null | undefined): bigint | null {
  if (value === null || value === undefined) return null;
  const parsed = signedDecimalParts(value);
  if (!parsed) return null;
  let digits = parsed.digits;
  let scale = parsed.scale;
  if (scale > FIXED_SCALE) {
    digits /= 10n ** BigInt(scale - FIXED_SCALE);
    scale = FIXED_SCALE;
  }
  const raw = digits * 10n ** BigInt(FIXED_SCALE - scale);
  return parsed.negative && raw !== 0n ? -raw : raw;
}

/** Format a 18-scale raw integer like the ledger `Fixed` display. */
function fixedText(raw: bigint): string {
  const negative = raw < 0n;
  const abs = negative ? -raw : raw;
  const whole = abs / FIXED_ONE;
  const fraction = (abs % FIXED_ONE)
    .toString()
    .padStart(FIXED_SCALE, "0")
    .replace(/0+$/, "");
  const sign = negative ? "-" : "";
  return fraction ? `${sign}${whole}.${fraction}` : `${sign}${whole}`;
}

function fixedMul(left: bigint, right: bigint): bigint | null {
  const result = (left * right) / FIXED_ONE;
  return result < I128_MIN || result > I128_MAX ? null : result;
}

function fixedDiv(left: bigint, right: bigint): bigint | null {
  if (right === 0n) return null;
  const result = (left * FIXED_ONE) / right;
  return result < I128_MIN || result > I128_MAX ? null : result;
}

function ceilToRawStep(value: bigint, step: bigint): bigint {
  if (step <= 0n || value <= 0n) return value;
  const remainder = value % step;
  return remainder === 0n ? value : value + (step - remainder);
}

function precisionStepRaw(decimals: number): bigint {
  const clamped = Math.max(0, Math.min(18, Math.trunc(decimals)));
  return 10n ** BigInt(FIXED_SCALE - clamped);
}

function roundUpDeliveryBase(value: bigint): bigint {
  if (value <= 0n) return 0n;
  return ceilToRawStep(value, DELIVERY_BASE_STEP);
}

function derivativeOrderFields(
  order: DeskOrderEntry["order"],
  config: SymbolConfig,
  fallbackPrice?: string | null,
): { price: bigint; base: bigint; position: string; canRest: boolean } | null {
  if (!config) return null;
  const side = order.side === "Sell" ? "Sell" : order.side === "Buy" ? "Buy" : null;
  if (!side) return null;
  const unit = (order.volume_unit ?? "base").trim().toLowerCase();
  if (unit !== "base") return null;
  const price = isPositive(order.price)
    ? parseFixedRaw(order.price)
    : isPositive(order.stop_price)
      ? parseFixedRaw(order.stop_price)
      : order.live === "Market" && isPositive(fallbackPrice)
        ? parseFixedRaw(fallbackPrice)
        : null;
  if (price === null || price <= 0n) return null;
  const volume = addDecimalStrings(order.volume, order.hidden_volume ?? "0");
  const base = parseFixedRaw(volume);
  if (base === null || base <= 0n) return null;
  const canRest =
    order.live === "Limit" &&
    !isPositive(order.stop_price) &&
    !isImmediate(order.tif as string | undefined);
  return {
    price,
    base,
    position: side === "Buy" ? "long" : "short",
    canRest,
  };
}

function clampedRate(value: string | null | undefined): bigint | null {
  const parsed = parseFixedRaw(value ?? "0");
  if (parsed === null) return null;
  return parsed < 0n ? 0n : parsed;
}

export function estimatePerpEconomics(
  order: DeskOrderEntry["order"],
  config: SymbolConfig | null | undefined,
  leverage: number,
  reduceOnly: boolean,
  fallbackMakerFeeRate?: string | null,
  fallbackTakerFeeRate?: string | null,
): Economics | null {
  if (!config) return null;
  const policy = (config.fee_asset_policy ?? "").trim().toLowerCase();
  if (policy !== "quote") return null;
  if (!Number.isInteger(leverage) || leverage < 1 || leverage > 100) return null;
  const fields = derivativeOrderFields(order, config);
  if (!fields) return null;
  const quote = fixedMul(fields.price, fields.base);
  if (quote === null || quote <= 0n) return null;
  const initialMargin = reduceOnly
    ? 0n
    : fixedDiv(quote, BigInt(leverage) * FIXED_ONE);
  if (initialMargin === null) return null;
  const rate = clampedRate(
    fields.canRest
      ? (order.maker_fee_rate ?? fallbackMakerFeeRate)
      : (order.taker_fee_rate ?? fallbackTakerFeeRate),
  );
  if (rate === null) return null;
  const fee = fixedMul(quote, rate);
  if (fee === null) return null;
  const amount = ceilToRawStep(
    initialMargin + fee,
    precisionStepRaw(config.quote_asset.decimals),
  );
  const role = fields.canRest ? "maker" : "taker";
  const quoteAsset = config.quote_asset.code;
  return {
    product: "perpetual",
    freeze: {
      asset: quoteAsset,
      amount: fixedText(amount),
      basis: "perpetual_margin_plus_fee",
      role,
      fee_rate: fixedText(rate),
      reference_price: fixedText(fields.price),
    },
    maker: null,
    taker: null,
    fee_funding: "deduct_from_margin",
    perpetual: {
      leverage,
      position: fields.position,
      notional: fixedText(quote),
      initial_margin: fixedText(initialMargin),
      fee: { asset: quoteAsset, amount: fixedText(fee) },
      buffer: "0",
    },
    delivery: null,
  };
}

export function estimateDeliveryEconomics(
  order: DeskOrderEntry["order"],
  config: SymbolConfig | null | undefined,
  multiplier: string,
  leverage: number,
  reduceOnly: boolean,
  feeRate: string,
  fallbackPrice?: string | null,
): Economics | null {
  if (!config) return null;
  if (!Number.isInteger(leverage) || leverage < 1) return null;
  const multiplierRaw = parseFixedRaw(multiplier);
  if (multiplierRaw === null || multiplierRaw <= 0n) return null;
  const fields = derivativeOrderFields(order, config, fallbackPrice);
  if (!fields) return null;
  const contracts = fields.base < 0n ? -fields.base : fields.base;
  const notionalProduct = fixedMul(contracts, multiplierRaw);
  if (notionalProduct === null) return null;
  const notionalBase = fixedDiv(notionalProduct, fields.price);
  if (notionalBase === null) return null;
  const initialMarginRaw = reduceOnly
    ? 0n
    : fixedDiv(notionalBase, BigInt(leverage) * FIXED_ONE);
  if (initialMarginRaw === null) return null;
  const initialMargin = roundUpDeliveryBase(initialMarginRaw);
  const rate = clampedRate(feeRate);
  if (rate === null) return null;
  const feeProduct = fixedMul(notionalBase, rate);
  if (feeProduct === null) return null;
  const fee = roundUpDeliveryBase(feeProduct);
  const baseAsset = config.base_asset.code;
  const role = fields.canRest ? "maker" : "taker";
  return {
    product: "delivery",
    freeze: {
      asset: baseAsset,
      amount: fixedText(initialMargin + fee),
      basis: "delivery_margin_plus_fee",
      role,
      fee_rate: fixedText(rate),
      reference_price: fixedText(fields.price),
    },
    maker: null,
    taker: null,
    fee_funding: "deduct_from_base_margin",
    perpetual: null,
    delivery: {
      leverage,
      position: fields.position,
      multiplier: fixedText(multiplierRaw),
      notional_base: fixedText(notionalBase),
      initial_margin: fixedText(initialMargin),
      fee: { asset: baseAsset, amount: fixedText(fee) },
      buffer: "0",
    },
  };
}

export interface DerivativeEconomicsMeta {
  product: "perpetual" | "delivery";
  leverage: number;
  reduceOnly: boolean;
  multiplier?: string;
  feeRate?: string;
  makerFeeRate?: string;
  takerFeeRate?: string;
}

function isZeroDecimal(value: string | null | undefined): boolean {
  if (!value) return false;
  const parsed = signedDecimalParts(value);
  return Boolean(parsed && parsed.digits === 0n);
}

/**
 * Recover the per-order leverage/reduce-only context from an existing BFF
 * `economics` object. The row's own order supplies maker/taker fee metadata
 * when available. Returns null for spot/options entries.
 */
export function derivativeMetaFromEconomics(
  economics: Economics | null | undefined,
  order?: DeskOrderEntry["order"] | null,
): DerivativeEconomicsMeta | null {
  if (!economics) return null;
  const product = economics.product;
  if (economics.perpetual && product !== "delivery") {
    const leverage = Number(economics.perpetual.leverage);
    if (!Number.isInteger(leverage) || leverage < 1 || leverage > 100) return null;
    return {
      product: "perpetual",
      leverage,
      reduceOnly: isZeroDecimal(economics.perpetual.initial_margin),
      makerFeeRate: order?.maker_fee_rate,
      takerFeeRate: order?.taker_fee_rate,
    };
  }
  if (economics.delivery && product !== "perpetual") {
    const leverage = Number(economics.delivery.leverage);
    if (!Number.isInteger(leverage) || leverage < 1) return null;
    const multiplier = economics.delivery.multiplier?.trim();
    if (!isPositive(multiplier)) return null;
    const feeRate = economics.freeze?.fee_rate?.trim();
    if (!feeRate) return null;
    return {
      product: "delivery",
      leverage,
      reduceOnly: isZeroDecimal(economics.delivery.initial_margin),
      multiplier,
      feeRate,
      makerFeeRate: order?.maker_fee_rate,
      takerFeeRate: order?.taker_fee_rate,
    };
  }
  return null;
}

export function estimateDerivativeEconomics(
  order: DeskOrderEntry["order"],
  config: SymbolConfig | null | undefined,
  meta: DerivativeEconomicsMeta | null | undefined,
  options: { reduceOnly?: boolean; fallbackPrice?: string | null } = {},
): Economics | null {
  if (!config || !meta) return null;
  const reduceOnly = options.reduceOnly ?? meta.reduceOnly;
  if (meta.product === "perpetual") {
    return estimatePerpEconomics(
      order,
      config,
      meta.leverage,
      reduceOnly,
      order.maker_fee_rate ?? meta.makerFeeRate,
      order.taker_fee_rate ?? meta.takerFeeRate,
    );
  }
  if (!meta.multiplier || meta.feeRate === undefined) return null;
  return estimateDeliveryEconomics(
    order,
    config,
    meta.multiplier,
    meta.leverage,
    reduceOnly,
    meta.feeRate,
    options.fallbackPrice,
  );
}

/** First derivative metadata found in a set of sibling desk entries. */
export function findDerivativeMeta(
  entries: DeskOrderEntry[],
  product?: "perpetual" | "delivery" | null,
): DerivativeEconomicsMeta | null {
  for (const entry of entries) {
    const meta = derivativeMetaFromEconomics(entry.economics, entry.order);
    if (meta && (!product || meta.product === product)) return meta;
  }
  return null;
}
