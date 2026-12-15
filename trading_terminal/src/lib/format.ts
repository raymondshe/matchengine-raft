// Exact display helpers for ledger-backed balances.
//
// The BFF returns 18-scale `Fixed` values as decimal strings (for example
// `"1000000.5"`). Display must not round them through `Number`, so grouping and
// the total are string/BigInt operations.

/** Groups the integer part with thousands separators, preserving the fraction. */
export function formatAmount(value: string): string {
  const negative = value.startsWith("-");
  const magnitude = negative ? value.slice(1) : value;
  const [whole, ...rest] = magnitude.split(".");
  const grouped = whole.replace(/\B(?=(\d{3})+(?!\d))/g, ",");
  const fraction = rest.join(".");
  return `${negative ? "-" : ""}${grouped}${fraction ? `.${fraction}` : ""}`;
}

/**
 * Truncates the fraction to `maxFraction` digits without rounding through
 * `Number`, so a compact table cell keeps the exact ledger digits available in
 * its `title`. Trailing zeros are stripped.
 */
export function formatAmountCompact(value: string, maxFraction = 6): string {
  const negative = value.startsWith("-");
  const magnitude = negative ? value.slice(1) : value;
  const [whole, fraction = ""] = magnitude.split(".");
  const kept = fraction.slice(0, maxFraction).replace(/0+$/, "");
  const grouped = (whole || "0").replace(/\B(?=(\d{3})+(?!\d))/g, ",");
  return `${negative ? "-" : ""}${grouped}${kept ? `.${kept}` : ""}`;
}

/** Adds two non-negative decimal strings exactly (`free + locked`). */
export function addAmounts(left: string, right: string): string {
  const [leftWhole, leftFraction = ""] = left.split(".");
  const [rightWhole, rightFraction = ""] = right.split(".");
  const scale = Math.max(leftFraction.length, rightFraction.length);
  const scaled = (whole: string, fraction: string): bigint =>
    BigInt(`${whole || "0"}${fraction.padEnd(scale, "0")}`);
  const sum = scaled(leftWhole, leftFraction) + scaled(rightWhole, rightFraction);
  const digits = sum.toString().padStart(scale + 1, "0");
  const whole = digits.slice(0, digits.length - scale) || "0";
  const fraction = scale
    ? digits.slice(digits.length - scale).replace(/0+$/, "")
    : "";
  return fraction ? `${whole}.${fraction}` : whole;
}

/** Subtracts `right` from `left` exactly, clamping at zero. */
export function subtractAmounts(left: string, right: string): string {
  const [leftWhole, leftFraction = ""] = left.split(".");
  const [rightWhole, rightFraction = ""] = right.split(".");
  const scale = Math.max(leftFraction.length, rightFraction.length);
  const scaled = (whole: string, fraction: string): bigint =>
    BigInt(`${whole || "0"}${fraction.padEnd(scale, "0")}`);
  const difference =
    scaled(leftWhole, leftFraction) - scaled(rightWhole, rightFraction);
  if (difference <= 0n) return "0";
  const digits = difference.toString().padStart(scale + 1, "0");
  const whole = digits.slice(0, digits.length - scale) || "0";
  const fraction = scale
    ? digits.slice(digits.length - scale).replace(/0+$/, "")
    : "";
  return fraction ? `${whole}.${fraction}` : whole;
}
