// Chart price-axis formatting derived from the instrument's price tick.
//
// Market data publishes exact decimal price strings, but Lightweight Charts
// defaults every price series to precision 2 / minMove 0.01. That silently
// rounds a 5-decimal order book such as GBP/USD (tick 0.00001) onto a 2-decimal
// chart axis. The series priceFormat below uses the same tick precision and
// minimum move as the order book.

export interface ChartPriceFormat {
  type: "price";
  precision: number;
  minMove: number;
}

const MAX_PRECISION = 18;
const DEFAULT_PRECISION = 2;

/** Number of fractional digits in a plain decimal tick string, or null. */
function decimalPlaces(value: string): number | null {
  const match = /^\+?(\d+)(?:\.(\d+))?$/.exec(value);
  if (!match) return null;
  const fraction = (match[2] ?? "").replace(/0+$/, "");
  return Math.min(fraction.length, MAX_PRECISION);
}

/**
 * Builds a Lightweight Charts price format from an instrument tick/decimals.
 *
 * `priceTick` wins when present ("0.00001" -> precision 5, minMove 0.00001);
 * `priceDecimals` is the fallback for metadata that only carries the decimal
 * count. Invalid metadata falls back to the 2-decimal default.
 */
export function chartPriceFormat(
  priceTick?: string | number | null,
  priceDecimals?: number | null,
): ChartPriceFormat {
  const rawTick =
    priceTick === null || priceTick === undefined ? "" : String(priceTick).trim();
  let precision: number | null = null;
  let minMove: number | null = null;
  if (rawTick) {
    const parsed = Number(rawTick);
    if (Number.isFinite(parsed) && parsed > 0) {
      minMove = parsed;
      precision = decimalPlaces(rawTick);
      if (precision === null) {
        // Accept scientific notation such as "1e-5" from external metadata.
        precision = Math.min(
          MAX_PRECISION,
          Math.max(0, Math.ceil(-Math.log10(parsed) - 1e-9)),
        );
      }
    }
  }
  if (precision === null && priceDecimals !== null && priceDecimals !== undefined) {
    const decimals = Number(priceDecimals);
    if (Number.isFinite(decimals) && decimals >= 0) {
      precision = Math.min(Math.trunc(decimals), MAX_PRECISION);
    }
  }
  if (precision === null) precision = DEFAULT_PRECISION;
  if (minMove === null || !Number.isFinite(minMove) || minMove <= 0) {
    // Parse the decimal exponent instead of `10 ** -precision`, which rounds
    // (for example 10 ** -5 is 0.000009999999999999999).
    minMove = Number(`1e-${precision}`);
  }
  return { type: "price", precision, minMove };
}
