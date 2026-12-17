// Exact decimal helpers for order tickets.
//
// Engine prices/quantities arrive as canonical decimal strings. A browser
// `Number` loses precision beyond 15-16 significant digits, so tick/step
// checks use unscaled BigInt digits instead.

/** Split a plain non-negative decimal string into unscaled digits and scale. */
export function decimalParts(value: string): { digits: bigint; scale: number } | null {
  const match = /^(\d*)(?:\.(\d*))?$/.exec(value.trim());
  if (!match) return null;
  const whole = match[1] ?? "";
  const fraction = match[2] ?? "";
  if (!whole && !fraction) return null;
  return { digits: BigInt((whole || "0") + fraction), scale: fraction.length };
}

/**
 * Whether `value` is an exact multiple of `step`.
 *
 * An unknown step (undefined/empty/zero) leaves the value to the server, and
 * an unparseable value returns false so a ticket cannot submit it as valid.
 */
export function isMultipleOfStep(value: string, step: string | undefined): boolean {
  if (!step) return true;
  const amount = decimalParts(value);
  const unit = decimalParts(step);
  if (!amount || !unit) return false;
  if (unit.digits <= 0n) return true;
  const scale = Math.max(amount.scale, unit.scale);
  const scaledAmount = amount.digits * 10n ** BigInt(scale - amount.scale);
  const scaledStep = unit.digits * 10n ** BigInt(scale - unit.scale);
  return scaledAmount % scaledStep === 0n;
}

/** Signed unscaled decimal digits used by the exact display primitives. */
export interface SignedDecimal {
  negative: boolean;
  digits: bigint;
  scale: number;
}

/** Parse a signed plain decimal string (`-1.25`, `0.01`, `3`). */
export function signedDecimalParts(value: string): SignedDecimal | null {
  const text = value.trim();
  const negative = text.startsWith("-");
  let body = negative ? text.slice(1) : text;
  if (body.startsWith("+")) body = body.slice(1);
  if (!/^\d*(?:\.\d*)?$/.test(body) || !body.replace(".", "")) return null;
  const [whole, fraction = ""] = body.split(".");
  const digits = BigInt((whole || "0") + fraction);
  return { negative: negative && digits !== 0n, digits, scale: fraction.length };
}

function decimalFromScaled(value: bigint, scale: number): SignedDecimal {
  return { negative: value < 0n, digits: value < 0n ? -value : value, scale };
}

function decimalText(value: SignedDecimal, trim: boolean): string {
  let digits = value.digits;
  let scale = value.scale;
  let text = digits.toString().padStart(scale + 1, "0");
  let whole = text.slice(0, text.length - scale) || "0";
  let fraction = scale > 0 ? text.slice(text.length - scale) : "";
  if (trim) fraction = fraction.replace(/0+$/, "");
  if (fraction) return `${value.negative ? "-" : ""}${whole}.${fraction}`;
  return `${value.negative ? "-" : ""}${whole}`;
}

function aligned(
  left: SignedDecimal,
  right: SignedDecimal,
): { left: bigint; right: bigint; scale: number } {
  const scale = Math.max(left.scale, right.scale);
  const leftDigits =
    (left.negative ? -left.digits : left.digits) * 10n ** BigInt(scale - left.scale);
  const rightDigits =
    (right.negative ? -right.digits : right.digits) * 10n ** BigInt(scale - right.scale);
  return { left: leftDigits, right: rightDigits, scale };
}

/** Add two signed decimal strings without passing through `Number`. */
export function addDecimalStrings(left: string, right: string): string {
  const a = signedDecimalParts(left);
  const b = signedDecimalParts(right);
  if (!a || !b) return left || right;
  const values = aligned(a, b);
  return decimalText(decimalFromScaled(values.left + values.right, values.scale), true);
}

/** Subtract `right` from `left` exactly. */
export function subtractDecimalStrings(left: string, right: string): string {
  const a = signedDecimalParts(left);
  const b = signedDecimalParts(right);
  if (!a || !b) return left || right;
  const values = aligned(a, b);
  return decimalText(decimalFromScaled(values.left - values.right, values.scale), true);
}

/** Exact midpoint of two signed decimal strings. */
export function midDecimalStrings(left: string, right: string): string {
  const a = signedDecimalParts(left);
  const b = signedDecimalParts(right);
  if (!a || !b) return left || right;
  const values = aligned(a, b);
  const sum = values.left + values.right;
  if (sum % 2n === 0n) {
    return decimalText(decimalFromScaled(sum / 2n, values.scale), true);
  }
  return decimalText(decimalFromScaled(sum * 5n, values.scale + 1), true);
}

/** Exact multiple of a decimal step, used for precision-menu labels. */
export function multiplyDecimalByInt(value: string, factor: number): string {
  const parsed = signedDecimalParts(value);
  if (!parsed || !Number.isInteger(factor) || factor < 0) return value;
  return decimalText(decimalFromScaled(parsed.digits * BigInt(factor), parsed.scale), true);
}

/** Floor a decimal to a step multiple without `Number` arithmetic. */
export function floorDecimalToStep(value: string, step: string): string | null {
  const parsed = signedDecimalParts(value);
  const unit = signedDecimalParts(step);
  if (!parsed || !unit || unit.digits <= 0n) return null;
  const scale = Math.max(parsed.scale, unit.scale);
  const amount =
    (parsed.negative ? -parsed.digits : parsed.digits) * 10n ** BigInt(scale - parsed.scale);
  const unitScaled = unit.digits * 10n ** BigInt(scale - unit.scale);
  const quotient = amount / unitScaled;
  return decimalText(decimalFromScaled(quotient * unitScaled, scale), true);
}

/** Round a decimal to the nearest step multiple (half away from zero). */
export function roundDecimalToStep(value: string, step: string): string | null {
  const parsed = signedDecimalParts(value);
  const unit = signedDecimalParts(step);
  if (!parsed || !unit || unit.digits <= 0n) return null;
  const scale = Math.max(parsed.scale, unit.scale);
  const magnitude = parsed.digits * 10n ** BigInt(scale - parsed.scale);
  const unitScaled = unit.digits * 10n ** BigInt(scale - unit.scale);
  const rounded = ((magnitude * 2n + unitScaled) / (2n * unitScaled)) * unitScaled;
  return decimalText(
    decimalFromScaled(parsed.negative ? -rounded : rounded, scale),
    true,
  );
}

/** Display decimals for a step value (`0.00001` → 5, `1` → 0). */
export function decimalPlaces(value: string | null | undefined): number | null {
  if (value === null || value === undefined) return null;
  const match = /^[+-]?\d*(?:\.(\d*))?$/.exec(value.trim());
  if (!match) return null;
  return (match[1] ?? "").replace(/0+$/, "").length;
}

/** Round to `fraction` digits and render fixed or trimmed text. */
export function formatDecimal(
  value: string,
  fraction: number,
  trim = true,
): string {
  const parsed = signedDecimalParts(value);
  if (!parsed) return value;
  const digits = Math.max(0, Math.trunc(fraction));
  let scaled: bigint;
  if (parsed.scale > digits) {
    const divisor = 10n ** BigInt(parsed.scale - digits);
    scaled = (parsed.digits + divisor / 2n) / divisor;
  } else {
    scaled = parsed.digits * 10n ** BigInt(digits - parsed.scale);
  }
  return decimalText(
    decimalFromScaled(parsed.negative ? -scaled : scaled, digits),
    trim,
  );
}


/** Compare two signed decimal strings without floating-point conversion. */
export function compareDecimalStrings(left: string, right: string): number {
  const a = signedDecimalParts(left);
  const b = signedDecimalParts(right);
  if (!a || !b) return left.localeCompare(right);
  const values = aligned(a, b);
  return values.left === values.right ? 0 : values.left > values.right ? 1 : -1;
}

/** Truncate a decimal toward zero to `fraction` fractional digits. */
export function floorDecimal(value: string, fraction: number): string | null {
  const parsed = signedDecimalParts(value);
  if (!parsed) return null;
  const digits = Math.max(0, Math.trunc(fraction));
  if (parsed.scale <= digits) {
    return decimalText(parsed, true);
  }
  const divisor = 10n ** BigInt(parsed.scale - digits);
  return decimalText(
    decimalFromScaled(
      parsed.negative ? -(parsed.digits / divisor) : parsed.digits / divisor,
      digits,
    ),
    true,
  );
}

/**
 * Exact midpoint snapped to the nearest valid tick. Used by quick-price
 * controls so a half-spread value such as 1.250845 always satisfies the
 * engine's exact tick-multiple check.
 */
export function midSnappedToTick(
  bid: string,
  ask: string,
  tick: string | null | undefined,
): string {
  const mid = midDecimalStrings(bid, ask);
  if (!tick || !tick.trim()) return mid;
  return roundDecimalToStep(mid, tick) ?? mid;
}


/** Multiply two signed decimal strings exactly (18-scale prices/quantities). */
export function multiplyDecimalStrings(left: string, right: string): string {
  const a = signedDecimalParts(left);
  const b = signedDecimalParts(right);
  if (!a || !b) return "0";
  const digits = a.digits * b.digits;
  const negative = (a.negative && !b.negative) || (!a.negative && b.negative);
  return decimalText(
    decimalFromScaled(negative ? -digits : digits, a.scale + b.scale),
    true,
  );
}
