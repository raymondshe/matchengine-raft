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
