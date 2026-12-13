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
