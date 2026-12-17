// Pre-submit perp price-band/tick checks with trader-friendly messages.

import { compareDecimalStrings, formatDecimal, isMultipleOfStep, signedDecimalParts } from "./decimal";
import { formatAmount } from "./format";

export function perpPriceBandError(
  price: string,
  mark: string | null | undefined,
  bps = 500,
  tick?: string | null,
): string | null {
  const trimmed = price.trim();
  if (!trimmed) return null;
  if (!/^\d+(?:\.\d+)?$/.test(trimmed)) return "Enter a valid price.";
  if (tick && !isMultipleOfStep(trimmed, tick)) {
    return `Price must be a multiple of the ${tick} price tick.`;
  }
  const markParsed = signedDecimalParts(mark ?? "");
  const priceParsed = signedDecimalParts(trimmed);
  if (!markParsed || !priceParsed || markParsed.digits === 0n) return null;
  const scale = Math.max(markParsed.scale, priceParsed.scale);
  const markScaled = markParsed.digits * 10n ** BigInt(scale - markParsed.scale);
  const priceScaled = priceParsed.digits * 10n ** BigInt(scale - priceParsed.scale);
  const delta = priceScaled > markScaled ? priceScaled - markScaled : markScaled - priceScaled;
  // delta / mark <= bps / 10_000
  if (delta * 10_000n > markScaled * BigInt(Math.max(0, Math.trunc(bps)))) {
    const low = formatBandEdge(mark ?? "", -bps);
    const high = formatBandEdge(mark ?? "", bps);
    return `Price is outside the allowed 5% band around mark ${formatAmount(formatDecimal(mark ?? "0", 2, true))} (${low} – ${high}).`;
  }
  return null;
}

function formatBandEdge(mark: string, bps: number): string {
  const parsed = signedDecimalParts(mark);
  if (!parsed) return "—";
  const numerator = parsed.digits * (10_000n + BigInt(bps));
  const negative = parsed.negative && numerator !== 0n;
  const magnitude = negative ? -numerator : numerator;
  const scale = parsed.scale + 4;
  const targetScale = 2;
  let rounded: bigint;
  if (scale >= targetScale) {
    const divisor = 10n ** BigInt(scale - targetScale);
    rounded = (magnitude + divisor / 2n) / divisor;
  } else {
    rounded = magnitude * 10n ** BigInt(targetScale - scale);
  }
  const text = rounded.toString().padStart(targetScale + 1, "0");
  const whole = text.slice(0, text.length - targetScale) || "0";
  const fraction = text.slice(text.length - targetScale).replace(/0+$/, "");
  const body = fraction ? `${whole}.${fraction}` : whole;
  return formatAmount(`${negative ? "-" : ""}${body}`);
}

export function isBuyBelowSell(
  side: string,
  price: string,
  bid: string | null,
  ask: string | null,
): boolean {
  if (!price || !bid || !ask) return false;
  if (compareDecimalStrings(bid, ask) >= 0) return false;
  return side === "Buy" ? compareDecimalStrings(price, ask) >= 0 : compareDecimalStrings(price, bid) <= 0;
}
