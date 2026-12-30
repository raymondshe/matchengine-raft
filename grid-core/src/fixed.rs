//! Pure 18-decimal fixed-point arithmetic used by the grid state machine.
//!
//! Values share the engine's `1e18` scale so product adapters can convert with
//! `Fixed::from_raw(engine_fixed.raw())` and `engine_fixed = Fixed::from_raw(core_fixed.raw())`.
//! Every arithmetic operation is checked: overflow and division by zero return `None` rather than
//! wrapping or panicking.

/// Number of fractional decimal digits.
pub const DECIMALS: u32 = 18;
/// One unit in fixed-point representation (`10^18`).
pub const SCALE: i128 = 1_000_000_000_000_000_000;

/// A signed fixed-point decimal with 18 fractional digits.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Fixed(i128);

impl core::fmt::Debug for Fixed {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Fixed({})", self.0)
    }
}

impl Fixed {
    /// Zero.
    pub const ZERO: Self = Self(0);

    /// Rebuilds a value from its scaled integer representation.
    pub const fn from_raw(raw: i128) -> Self {
        Self(raw)
    }

    /// Creates a value from whole units, panicking in debug builds on overflow.
    pub const fn from_units(units: i128) -> Self {
        Self(units * SCALE)
    }

    /// Checked whole-unit construction.
    pub const fn checked_from_units(units: i128) -> Option<Self> {
        match units.checked_mul(SCALE) {
            Some(raw) => Some(Self(raw)),
            None => None,
        }
    }

    /// Returns the scaled integer representation.
    pub const fn raw(self) -> i128 {
        self.0
    }

    /// Returns zero if `self` is zero.
    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }

    /// Returns true for negative values.
    pub const fn is_negative(self) -> bool {
        self.0 < 0
    }

    /// Absolute value, returning `None` on `i128::MIN`.
    pub const fn checked_abs(self) -> Option<Self> {
        match self.0.checked_abs() {
            Some(raw) => Some(Self(raw)),
            None => None,
        }
    }

    /// Checked addition.
    pub const fn checked_add(self, rhs: Self) -> Option<Self> {
        match self.0.checked_add(rhs.0) {
            Some(raw) => Some(Self(raw)),
            None => None,
        }
    }

    /// Checked subtraction.
    pub const fn checked_sub(self, rhs: Self) -> Option<Self> {
        match self.0.checked_sub(rhs.0) {
            Some(raw) => Some(Self(raw)),
            None => None,
        }
    }

    /// Checked negation.
    pub const fn checked_neg(self) -> Option<Self> {
        match self.0.checked_neg() {
            Some(raw) => Some(Self(raw)),
            None => None,
        }
    }

    /// The smaller of two values.
    pub const fn min(self, rhs: Self) -> Self {
        if self.0 <= rhs.0 { self } else { rhs }
    }

    /// The larger of two values.
    pub const fn max(self, rhs: Self) -> Self {
        if self.0 >= rhs.0 { self } else { rhs }
    }

    /// Multiplies two fixed values through a 256-bit intermediate, truncating toward zero.
    pub fn checked_mul(self, rhs: Self) -> Option<Self> {
        let negative = self.is_negative() ^ rhs.is_negative();
        let product = mul_u128(self.0.unsigned_abs(), rhs.0.unsigned_abs());
        let scaled = div_u256_by_u128(product, SCALE as u128)?;
        if scaled > i128::MAX as u128 {
            return None;
        }
        let raw = if negative {
            -(scaled as i128)
        } else {
            scaled as i128
        };
        Some(Self(raw))
    }

    /// Multiplies by an unsigned integer, checking overflow.
    pub const fn checked_mul_u64(self, rhs: u64) -> Option<Self> {
        match self.0.checked_mul(rhs as i128) {
            Some(raw) => Some(Self(raw)),
            None => None,
        }
    }

    /// Computes `(self * numerator) / denominator` with a 256-bit intermediate,
    /// truncating toward zero. Returns `None` on zero denominator or overflow.
    pub fn checked_mul_u64_div_u64(self, numerator: u64, denominator: u64) -> Option<Self> {
        if denominator == 0 {
            return None;
        }
        let negative = self.is_negative();
        let product = mul_u128(self.0.unsigned_abs(), numerator as u128);
        let scaled = div_u256_by_u128(product, denominator as u128)?;
        if scaled > i128::MAX as u128 {
            return None;
        }
        let raw = if negative {
            -(scaled as i128)
        } else {
            scaled as i128
        };
        Some(Self(raw))
    }

    /// Rounds to the nearest multiple of `tick` (half away from zero), preserving sign.
    /// Returns `None` if `tick` is not positive or rounding overflows.
    pub fn round_to_tick(self, tick: Self) -> Option<Self> {
        if tick.0 <= 0 {
            return None;
        }
        let magnitude = self.0.unsigned_abs();
        let step = tick.0.unsigned_abs();
        let quotient = magnitude / step;
        let remainder = magnitude % step;
        let mut rounded = quotient;
        if remainder >= step - remainder {
            rounded = rounded.checked_add(1)?;
        }
        let raw = rounded.checked_mul(step)?;
        if raw > i128::MAX as u128 {
            return None;
        }
        let raw = if self.is_negative() {
            -(raw as i128)
        } else {
            raw as i128
        };
        Some(Self(raw))
    }
}

/// Full 256-bit product of two `u128` values as little-endian 64-bit limbs.
fn mul_u128(a: u128, b: u128) -> [u64; 4] {
    let a_lo = a as u64 as u128;
    let a_hi = (a >> 64) as u64 as u128;
    let b_lo = b as u64 as u128;
    let b_hi = (b >> 64) as u64 as u128;

    let p0 = a_lo * b_lo;
    let p1 = a_lo * b_hi;
    let p2 = a_hi * b_lo;
    let p3 = a_hi * b_hi;

    let mut limbs = [p0 as u64, (p0 >> 64) as u64, p3 as u64, (p3 >> 64) as u64];
    // p1 and p2 both sit at bit offset 64; add them with carry propagation.
    for product in [p1, p2] {
        let s = limbs[1] as u128 + (product as u64 as u128);
        limbs[1] = s as u64;
        let mut carry = s >> 64;
        let s = limbs[2] as u128 + (product >> 64) + carry;
        limbs[2] = s as u64;
        carry = s >> 64;
        limbs[3] = limbs[3].wrapping_add(carry as u64);
    }
    limbs
}

/// Exact integer division of a 256-bit little-endian value by a non-zero `u128`,
/// truncating toward zero. Uses bit-by-bit long division with a carry bit so the
/// intermediate remainder cannot overflow `u128`.
fn div_u256_by_u128(value: [u64; 4], divisor: u128) -> Option<u128> {
    if divisor == 0 {
        return None;
    }
    let mut remainder: u128 = 0;
    let mut quotient: u128 = 0;
    for bit in (0..256).rev() {
        let limb = (bit / 64) as usize;
        let word = value[limb];
        let current_bit = ((word >> (bit % 64)) & 1) as u128;
        let carry = remainder >> 127;
        remainder = (remainder << 1) | current_bit;
        if carry != 0 || remainder >= divisor {
            remainder = remainder.wrapping_sub(divisor);
            if bit < 128 {
                quotient |= 1u128 << bit;
            } else {
                return None; // quotient does not fit u128
            }
        }
    }
    Some(quotient)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_match_engine_scale() {
        assert_eq!(DECIMALS, 18);
        assert_eq!(SCALE, 1_000_000_000_000_000_000);
        assert_eq!(Fixed::from_units(3).raw(), 3 * SCALE);
        assert_eq!(Fixed::checked_from_units(2), Some(Fixed::from_units(2)));
        assert_eq!(Fixed::checked_from_units(i128::MAX), None);
    }

    #[test]
    fn checked_add_sub_neg_abs_and_ordering() {
        let a = Fixed::from_units(5);
        let b = Fixed::from_units(3);
        assert_eq!(a.checked_add(b), Some(Fixed::from_units(8)));
        assert_eq!(a.checked_sub(b), Some(Fixed::from_units(2)));
        assert_eq!(b.checked_sub(a), Some(Fixed::from_units(-2)));
        assert_eq!(a.checked_neg(), Some(Fixed::from_units(-5)));
        assert_eq!(
            b.checked_sub(a).unwrap().checked_abs(),
            Some(Fixed::from_units(2))
        );
        assert_eq!(Fixed::from_raw(i128::MIN).checked_abs(), None);
        assert_eq!(Fixed::from_raw(i128::MIN).checked_neg(), None);
        assert_eq!(
            Fixed::from_raw(i128::MAX).checked_add(Fixed::from_raw(1)),
            None
        );
        assert_eq!(
            Fixed::from_raw(i128::MIN).checked_sub(Fixed::from_raw(1)),
            None
        );
        assert!(a.min(b) == b && a.max(b) == a);
        assert!(Fixed::ZERO.is_zero());
        assert!(Fixed::from_units(-1).is_negative());
    }

    #[test]
    fn checked_mul_handles_large_notionals_with_256_bit_intermediate() {
        let price = Fixed::from_units(100_000);
        let qty = Fixed::from_units(21_000_000);
        assert_eq!(
            price.checked_mul(qty),
            Some(Fixed::from_units(2_100_000_000_000))
        );
        assert_eq!(
            price.checked_neg().unwrap().checked_mul(qty),
            Some(Fixed::from_units(-2_100_000_000_000))
        );
        assert_eq!(price.checked_mul(Fixed::ZERO), Some(Fixed::ZERO));
        assert_eq!(
            Fixed::from_raw(2).checked_mul(Fixed::from_raw(SCALE / 2)),
            Some(Fixed::from_raw(1))
        );
        assert_eq!(
            Fixed::from_units(2).checked_mul(Fixed::from_raw(i128::MAX)),
            None
        );
    }

    #[test]
    fn checked_mul_u64_div_u64_is_exact_and_rejects_zero_denominator() {
        let qty = Fixed::from_units(10);
        assert_eq!(qty.checked_mul_u64(25), Some(Fixed::from_units(250)));
        assert_eq!(Fixed::from_raw(i128::MAX).checked_mul_u64(2), None);
        assert_eq!(
            qty.checked_mul_u64_div_u64(25, 10_000),
            Some(Fixed::from_raw(250 * SCALE / 10_000))
        );
        assert_eq!(
            Fixed::from_units(100).checked_mul_u64_div_u64(10, 4),
            Some(Fixed::from_units(250))
        );
        assert_eq!(
            Fixed::from_units(-100).checked_mul_u64_div_u64(10, 4),
            Some(Fixed::from_units(-250))
        );
        assert_eq!(qty.checked_mul_u64_div_u64(1, 0), None);
        assert_eq!(
            Fixed::from_raw(i128::MAX).checked_mul_u64_div_u64(2, 1),
            None
        );
    }

    #[test]
    fn round_to_tick_is_deterministic_and_half_away_from_zero() {
        let tick = Fixed::from_units(1);
        assert_eq!(
            Fixed::from_raw(SCALE / 2).round_to_tick(tick),
            Some(Fixed::from_units(1))
        );
        assert_eq!(
            Fixed::from_raw(SCALE / 2 - 1).round_to_tick(tick),
            Some(Fixed::ZERO)
        );
        assert_eq!(
            Fixed::from_units(-15).round_to_tick(Fixed::from_units(10)),
            Some(Fixed::from_units(-20))
        );
        assert_eq!(
            Fixed::from_units(14).round_to_tick(Fixed::from_units(10)),
            Some(Fixed::from_units(10))
        );
        assert_eq!(Fixed::from_units(10).round_to_tick(Fixed::ZERO), None);
        assert_eq!(Fixed::from_units(-1).round_to_tick(Fixed::ZERO), None);
        assert_eq!(
            Fixed::from_raw(i128::MAX).round_to_tick(Fixed::from_raw(2)),
            None
        );
    }

    #[test]
    fn div_u256_by_u128_rejects_zero_and_overflow() {
        assert_eq!(div_u256_by_u128([1, 0, 0, 0], 0), None);
        assert_eq!(div_u256_by_u128(mul_u128(u128::MAX, 2), 1), None);
        assert_eq!(div_u256_by_u128(mul_u128(10, 20), 4), Some(50));
    }
}
