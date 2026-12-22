//! Inverse (coin-margined) delivery-futures math.
//!
//! All formulas are checked and return `None` on overflow, zero/negative
//! denominators or invalid inputs. State code must route notional, margin,
//! PnL, entry price, fee and liquidation calculations through this module.

use matchengine_raft::order_book::Fixed;

use crate::types::DeliveryMarginTier;
use crate::types::Position;

/// One base-asset precision unit at the canonical 8-decimal coin precision
/// (`1e-8`). Holds/margin/fees are rounded up to this unit to avoid
/// under-collateralization.
pub const BASE_PRECISION: Fixed = Fixed::from_raw(10_000_000_000);

fn add(left: Fixed, right: Fixed) -> Option<Fixed> {
    left.raw().checked_add(right.raw()).map(Fixed::from_raw)
}

fn sub(left: Fixed, right: Fixed) -> Option<Fixed> {
    left.raw().checked_sub(right.raw()).map(Fixed::from_raw)
}

fn mul(left: Fixed, right: Fixed) -> Option<Fixed> {
    left.checked_mul(right)
}

fn div(left: Fixed, right: Fixed) -> Option<Fixed> {
    if right.raw() == 0 {
        return None;
    }
    left.checked_div(right)
}

/// Round a positive value up to `step` (both at 18-scale).
pub fn round_up_to(value: Fixed, step: Fixed) -> Fixed {
    if value <= Fixed::ZERO || step <= Fixed::ZERO {
        return value.max(Fixed::ZERO);
    }
    let raw = value.raw();
    let step_raw = step.raw();
    let units = raw.saturating_add(step_raw - 1) / step_raw;
    Fixed::from_raw(units.saturating_mul(step_raw))
}

/// Round up to the base-asset precision unit.
pub fn round_up_base(value: Fixed) -> Fixed {
    round_up_to(value, BASE_PRECISION)
}

/// Inverse base-coin notional: `abs(contracts) * multiplier / price`.
pub fn notional_base(contracts: Fixed, multiplier: Fixed, price: Fixed) -> Option<Fixed> {
    if price <= Fixed::ZERO || multiplier <= Fixed::ZERO || contracts == Fixed::ZERO {
        return None;
    }
    div(mul(contracts.abs(), multiplier)?, price)
}

/// Select the worst-case margin tier for a base-coin notional. Tiers are
/// expected to be ordered by `max_notional_base`; the highest tier covering
/// the notional wins, and leverage is capped by every covering tier.
pub fn tier_for_notional(
    contracts: Fixed,
    multiplier: Fixed,
    price: Fixed,
    tiers: &[DeliveryMarginTier],
) -> Option<&DeliveryMarginTier> {
    let notional = notional_base(contracts, multiplier, price)?;
    tiers
        .iter()
        .filter(|tier| notional <= tier.max_notional_base)
        .min_by(|left, right| left.max_leverage.cmp(&right.max_leverage))
        .or_else(|| tiers.last())
}

/// Initial margin in base coin for `contracts` at `price` and `leverage`.
/// Rounded up to the base precision unit.
pub fn initial_margin(
    contracts: Fixed,
    multiplier: Fixed,
    price: Fixed,
    leverage: u32,
    tiers: &[DeliveryMarginTier],
    max_leverage: u32,
) -> Option<Fixed> {
    if leverage == 0 || leverage > max_leverage {
        return None;
    }
    let notional = notional_base(contracts, multiplier, price)?;
    let tier_leverage = tiers
        .iter()
        .filter(|tier| notional <= tier.max_notional_base)
        .map(|tier| tier.max_leverage)
        .min()
        .unwrap_or(max_leverage);
    let effective = leverage.min(tier_leverage).max(1);
    let margin = div(notional, Fixed::from_units(i128::from(effective)))?;
    Some(round_up_base(margin))
}

/// Maintenance margin in base coin:
/// `max(notional_base * mmr - maintenance_amount_base, 0)`.
pub fn maintenance_margin(
    contracts: Fixed,
    multiplier: Fixed,
    mark: Fixed,
    tiers: &[DeliveryMarginTier],
) -> Option<Fixed> {
    let notional = notional_base(contracts, multiplier, mark)?;
    let tier = tier_for_notional(contracts, multiplier, mark, tiers)?;
    let rate = tier.maintenance_margin_rate.max(Fixed::ZERO);
    let raw = sub(
        mul(notional, rate)?,
        tier.maintenance_amount_base.max(Fixed::ZERO),
    )?;
    Some(raw.max(Fixed::ZERO))
}

/// Unrealized inverse PnL in base coin for a signed position size:
/// `size * multiplier * (1/entry - 1/mark)`.
pub fn unrealized_pnl(
    size: Fixed,
    entry_price: Fixed,
    mark: Fixed,
    multiplier: Fixed,
) -> Option<Fixed> {
    if size == Fixed::ZERO || entry_price <= Fixed::ZERO || mark <= Fixed::ZERO {
        return None;
    }
    let diff = sub(mark, entry_price)?;
    let denominator = mul(entry_price, mark)?;
    div(mul(mul(size, multiplier)?, diff)?, denominator)
}

/// Realized inverse PnL in base coin for signed closed contracts. A long close
/// uses a positive `closed_signed_contracts`; a short close uses a negative one.
pub fn realized_pnl(
    closed_signed_contracts: Fixed,
    entry_price: Fixed,
    fill_price: Fixed,
    multiplier: Fixed,
) -> Option<Fixed> {
    if closed_signed_contracts == Fixed::ZERO
        || entry_price <= Fixed::ZERO
        || fill_price <= Fixed::ZERO
    {
        return None;
    }
    let diff = sub(fill_price, entry_price)?;
    let denominator = mul(entry_price, fill_price)?;
    div(
        mul(mul(closed_signed_contracts, multiplier)?, diff)?,
        denominator,
    )
}

/// Base-coin fee: `abs(contracts) * multiplier / price * rate`, rounded up to
/// the base precision unit.
pub fn fee_base(contracts: Fixed, multiplier: Fixed, price: Fixed, rate: Fixed) -> Option<Fixed> {
    if rate <= Fixed::ZERO {
        return Some(Fixed::ZERO);
    }
    let notional = notional_base(contracts, multiplier, price)?;
    let fee = mul(notional, rate)?;
    Some(round_up_base(fee))
}

/// Harmonic entry price after increasing a position:
/// `(old_size + add_size) / (old_size/old_entry + add_size/fill_price)`.
pub fn entry_price_after_add(
    old_size: Fixed,
    old_entry: Fixed,
    add_size: Fixed,
    fill_price: Fixed,
) -> Option<Fixed> {
    if old_size == Fixed::ZERO {
        return (fill_price > Fixed::ZERO).then_some(fill_price);
    }
    if add_size == Fixed::ZERO {
        return Some(old_entry);
    }
    if old_entry <= Fixed::ZERO || fill_price <= Fixed::ZERO {
        return None;
    }
    let old_abs = old_size.abs();
    let add_abs = add_size.abs();
    if old_size.raw().signum() != add_size.raw().signum() {
        return None;
    }
    let total = add(old_abs, add_abs)?;
    let old_term = div(old_abs, old_entry)?;
    let add_term = div(add_abs, fill_price)?;
    let denominator = add(old_term, add_term)?;
    div(total, denominator)
}

/// Liquidation price for a position and its selected tier. Returns `0` when
/// the short's denominator is non-positive (no price liquidation).
pub fn liquidation_price(
    size: Fixed,
    entry_price: Fixed,
    margin: Fixed,
    tier: &DeliveryMarginTier,
    multiplier: Fixed,
) -> Option<Fixed> {
    if size == Fixed::ZERO || entry_price <= Fixed::ZERO || margin <= Fixed::ZERO {
        return Some(Fixed::ZERO);
    }
    let q_m = mul(size.abs(), multiplier)?;
    let q_m_over_entry = div(q_m, entry_price)?;
    let one = Fixed::from_units(1);
    if size.raw() > 0 {
        let numerator = mul(q_m, add(one, tier.maintenance_margin_rate)?)?;
        let denominator = add(add(margin, q_m_over_entry)?, tier.maintenance_amount_base)?;
        if denominator <= Fixed::ZERO {
            return Some(Fixed::ZERO);
        }
        div(numerator, denominator)
    } else {
        let numerator = mul(q_m, sub(one, tier.maintenance_margin_rate)?)?;
        let denominator = sub(sub(q_m_over_entry, margin)?, tier.maintenance_amount_base)?;
        if denominator <= Fixed::ZERO {
            return Some(Fixed::ZERO);
        }
        div(numerator, denominator)
    }
}

/// Bankruptcy price for a position: equity reaches zero.
pub fn bankruptcy_price(
    size: Fixed,
    entry_price: Fixed,
    margin: Fixed,
    multiplier: Fixed,
) -> Option<Fixed> {
    if size == Fixed::ZERO || entry_price <= Fixed::ZERO || margin <= Fixed::ZERO {
        return Some(Fixed::ZERO);
    }
    let q_m = mul(size.abs(), multiplier)?;
    let q_m_over_entry = div(q_m, entry_price)?;
    if size.raw() > 0 {
        let denominator = add(margin, q_m_over_entry)?;
        if denominator <= Fixed::ZERO {
            return Some(Fixed::ZERO);
        }
        div(q_m, denominator)
    } else {
        let denominator = sub(q_m_over_entry, margin)?;
        if denominator <= Fixed::ZERO {
            return Some(Fixed::ZERO);
        }
        div(q_m, denominator)
    }
}

/// Settlement PnL in base coin for closing a position at `settlement_price`.
pub fn settlement_pnl(
    position: &Position,
    settlement_price: Fixed,
    multiplier: Fixed,
) -> Option<Fixed> {
    unrealized_pnl(
        position.size,
        position.entry_price,
        settlement_price,
        multiplier,
    )
}

/// Settlement fee in base coin (charged to both longs and shorts).
pub fn settlement_fee(
    contracts: Fixed,
    multiplier: Fixed,
    settlement_price: Fixed,
    rate: Fixed,
) -> Option<Fixed> {
    fee_base(contracts, multiplier, settlement_price, rate)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(value: &str) -> Fixed {
        value.parse().unwrap()
    }

    fn tier(mmr: &str, amount: &str) -> DeliveryMarginTier {
        DeliveryMarginTier {
            max_notional_base: f("1000000"),
            max_leverage: 20,
            maintenance_margin_rate: f(mmr),
            maintenance_amount_base: f(amount),
        }
    }

    #[test]
    fn inverse_notional_and_fees_match_binance_examples() {
        // 100 contracts * 100 USD / 10000 USD = 1 BTC notional.
        let notional = notional_base(f("100"), f("100"), f("10000")).unwrap();
        assert_eq!(notional, f("1"));
        // 0.05% taker fee in base coin on 1 BTC notional = 0.0005 BTC.
        let fee = fee_base(f("100"), f("100"), f("10000"), f("0.0005")).unwrap();
        assert_eq!(fee, f("0.0005"));
        // Higher price lowers base notional.
        assert!(notional_base(f("100"), f("100"), f("20000")).unwrap() < notional);
        assert!(notional_base(f("100"), f("100"), Fixed::ZERO).is_none());
    }

    #[test]
    fn inverse_pnl_is_symmetric_for_longs_and_shorts() {
        // Long 100 contracts at 10000 -> 11000: 100*100*(1/10000-1/11000).
        let long = realized_pnl(f("100"), f("10000"), f("11000"), f("100")).unwrap();
        assert_eq!(long, f("0.090909090909090909"));
        // Short 100 contracts at 10000 -> 9000 is positive and symmetric in
        // price terms with a long from 9000 -> 10000.
        let short = realized_pnl(f("-100"), f("10000"), f("9000"), f("100")).unwrap();
        let long_low = realized_pnl(f("100"), f("9000"), f("10000"), f("100")).unwrap();
        assert_eq!(short, long_low);
        assert!(short > Fixed::ZERO);
    }

    #[test]
    fn harmonic_entry_price_for_adds() {
        // Add 100 at 10000 to 100 at 9000: harmonic = 200 / (100/9000 + 100/10000).
        let entry = entry_price_after_add(f("100"), f("9000"), f("100"), f("10000")).unwrap();
        let expected = div(
            f("200"),
            add(
                div(f("100"), f("9000")).unwrap(),
                div(f("100"), f("10000")).unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(entry, expected);
        assert!(entry < f("9500"));
        assert_eq!(
            entry_price_after_add(Fixed::ZERO, Fixed::ZERO, f("5"), f("100")).unwrap(),
            f("100")
        );
    }

    #[test]
    fn margin_tiers_and_liquidation_prices() {
        let tiers = vec![tier("0.005", "0")];
        let margin = initial_margin(f("100"), f("100"), f("10000"), 10, &tiers, 20).unwrap();
        assert_eq!(margin, f("0.1"));
        let mm = maintenance_margin(f("100"), f("100"), f("10000"), &tiers).unwrap();
        assert_eq!(mm, f("0.005"));
        // Long liquidation price = qM*(1+mmr)/(margin + qM/entry + A).
        let liq = liquidation_price(f("100"), f("10000"), f("0.1"), &tiers[0], f("100")).unwrap();
        // qM=10000; numerator 10050; denominator 0.1+1=1.1 -> 9136.36...
        assert_eq!(liq, f("9136.363636363636363636"));
        // A well-collateralized short cannot be liquidated by price.
        let short_liq =
            liquidation_price(f("-100"), f("10000"), f("2"), &tiers[0], f("100")).unwrap();
        assert_eq!(short_liq, Fixed::ZERO);
        let bank = bankruptcy_price(f("100"), f("10000"), f("0.1"), f("100")).unwrap();
        assert_eq!(bank, f("9090.909090909090909090"));
    }

    #[test]
    fn rounding_is_up_to_base_precision() {
        let tiny = Fixed::from_raw(1);
        assert_eq!(round_up_base(tiny), BASE_PRECISION);
        assert_eq!(round_up_base(Fixed::ZERO), Fixed::ZERO);
    }
}
