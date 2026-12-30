//! Exact level generation and parameter validation.

use crate::fixed::Fixed;
use crate::types::{GridError, GridParams, Mode, Product, ProductRules, Side, Spacing, Trigger};

/// Hard ceiling on interior grid levels, independent of operator policy.
pub const HARD_MAX_GRID_COUNT: u32 = 1_000;

/// Validates immutable strategy parameters against normalized product rules.
pub fn validate_params(params: &GridParams, rules: &ProductRules) -> Result<(), GridError> {
    if params.lower_price.raw() <= 0
        || params.upper_price.raw() <= params.lower_price.raw()
        || rules.price_tick.raw() <= 0
        || rules.qty_step.raw() <= 0
        || rules.min_qty.raw() <= 0
        || rules.max_grid_count == 0
        || rules.max_leverage == 0
        || rules.fee_buffer_bps > 10_000
        || rules.initial_margin_rate_bps > 10_000
    {
        return Err(GridError::InvalidParams);
    }
    if params.grid_count == 0
        || params.grid_count > HARD_MAX_GRID_COUNT
        || params.grid_count > rules.max_grid_count
    {
        return Err(GridError::InvalidParams);
    }
    if params.quantity_per_grid.raw() < rules.min_qty.raw()
        || params.quantity_per_grid.raw() % rules.qty_step.raw() != 0
    {
        return Err(GridError::InvalidPrecision);
    }
    if params.lower_price.raw() % rules.price_tick.raw() != 0
        || params.upper_price.raw() % rules.price_tick.raw() != 0
    {
        return Err(GridError::InvalidPrecision);
    }
    if params.leverage == 0 || params.leverage > rules.max_leverage {
        return Err(GridError::InvalidParams);
    }
    if params.product == Product::Spot && params.leverage != 1 {
        return Err(GridError::InvalidParams);
    }
    if params.mode != Mode::Long && !params.product.supports_short() {
        return Err(GridError::InvalidParams);
    }
    if params.initial_position.raw() % rules.qty_step.raw() != 0 {
        return Err(GridError::InvalidPrecision);
    }
    match params.mode {
        Mode::Long if params.initial_position.is_negative() => {
            return Err(GridError::InvalidParams);
        }
        Mode::Short
            if !params.initial_position.is_negative() && params.initial_position.raw() != 0 =>
        {
            return Err(GridError::InvalidParams);
        }
        _ => {}
    }
    if !rules.allow_cross_zero && params.mode == Mode::Neutral {
        return Err(GridError::InvalidParams);
    }
    if params.reference_price.is_some() && params.start_trigger.is_some() {
        return Err(GridError::InvalidParams);
    }
    if let Some(reference) = params.reference_price
        && (reference.raw() <= params.lower_price.raw()
            || reference.raw() >= params.upper_price.raw())
    {
        return Err(GridError::InvalidReference);
    }
    if let Some(Trigger { price, .. }) = params.start_trigger
        && price.raw() <= 0
    {
        return Err(GridError::InvalidParams);
    }
    if params.take_profit.is_some_and(|p| p.raw() <= 0)
        || params.stop_loss.is_some_and(|p| p.raw() <= 0)
    {
        return Err(GridError::InvalidParams);
    }
    Ok(())
}

/// Generates the `N` strictly ascending interior price levels of the band.
///
/// - arithmetic: `P_i = round_tick(lower + (upper - lower) * i / (N + 1))`
/// - geometric: `P_i = round_tick(lower * r^i)` where `r` is the largest fixed-point ratio
///   satisfying `lower * r^(N + 1) <= upper`, found by exact integer binary search.
pub fn build_levels(params: &GridParams, rules: &ProductRules) -> Result<Vec<Fixed>, GridError> {
    validate_params(params, rules)?;
    let n = params.grid_count;
    let intervals = n as i128 + 1;
    let mut levels = Vec::with_capacity(n as usize);

    match params.spacing {
        Spacing::Arithmetic => {
            let span = params
                .upper_price
                .raw()
                .checked_sub(params.lower_price.raw())
                .ok_or(GridError::Overflow)?;
            for i in 1..=n as i128 {
                let offset = Fixed::from_raw(span)
                    .checked_mul_u64(i as u64)
                    .ok_or(GridError::Overflow)?
                    .raw()
                    .checked_div(intervals)
                    .ok_or(GridError::Overflow)?;
                let raw = params
                    .lower_price
                    .raw()
                    .checked_add(offset)
                    .ok_or(GridError::Overflow)?;
                let price = Fixed::from_raw(raw)
                    .round_to_tick(rules.price_tick)
                    .ok_or(GridError::Overflow)?;
                levels.push(price);
            }
        }
        Spacing::Geometric => {
            let ratio =
                geometric_ratio(params.lower_price, params.upper_price, n, rules.price_tick)?;
            let mut price = params.lower_price;
            for _ in 0..n {
                price = price.checked_mul(ratio).ok_or(GridError::Overflow)?;
                let rounded = price
                    .round_to_tick(rules.price_tick)
                    .ok_or(GridError::Overflow)?;
                levels.push(rounded);
            }
        }
    }

    let mut previous = params.lower_price;
    for price in &levels {
        if price.raw() <= previous.raw() || price.raw() >= params.upper_price.raw() {
            return Err(GridError::DuplicateLevel);
        }
        previous = *price;
    }
    Ok(levels)
}

/// Largest fixed-point ratio `r > 1` with `lower * r^(n + 1) <= upper`.
/// Uses integer binary search; no floating point or clock is involved.
fn geometric_ratio(lower: Fixed, upper: Fixed, n: u32, tick: Fixed) -> Result<Fixed, GridError> {
    let scale = Fixed::from_raw(crate::fixed::SCALE).raw();
    let mut lo = (tick.raw() / lower.raw()).max(scale + 1);
    let mut hi = (upper.raw() / lower.raw())
        .saturating_add(1)
        .saturating_mul(scale);
    if hi <= lo {
        hi = lo.saturating_add(1);
    }
    let steps = n as u64 + 1;
    let mut best: Option<i128> = None;
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        if pow_le(lower, Fixed::from_raw(mid), steps, upper) {
            best = Some(mid);
            if mid == i128::MAX {
                break;
            }
            lo = mid + 1;
        } else if mid == lo {
            break;
        } else {
            hi = mid - 1;
        }
    }
    let best = best.ok_or(GridError::InvalidPrecision)?;
    Ok(Fixed::from_raw(best))
}

/// Whether `base * factor^steps <= limit` using checked fixed-point multiplication.
fn pow_le(base: Fixed, factor: Fixed, steps: u64, limit: Fixed) -> bool {
    let mut value = base;
    for _ in 0..steps {
        match value.checked_mul(factor) {
            Some(next) if next.raw() <= limit.raw() => value = next,
            _ => return false,
        }
    }
    true
}

/// Initial child side at a level relative to the activation reference.
/// Returns `None` when the level equals `reference` (initially dormant).
pub fn initial_side(price: Fixed, reference: Fixed) -> Option<Side> {
    if price.raw() < reference.raw() {
        Some(Side::Buy)
    } else if price.raw() > reference.raw() {
        Some(Side::Sell)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixed::SCALE;

    fn rules() -> ProductRules {
        ProductRules {
            base_asset: crate::types::AssetId(1),
            quote_asset: crate::types::AssetId(2),
            margin_asset: crate::types::AssetId(2),
            price_tick: Fixed::from_units(1),
            qty_step: Fixed::from_units(1),
            transfer_step: Fixed::from_units(1),
            min_qty: Fixed::from_units(1),
            max_grid_count: 200,
            allow_short: false,
            allow_cross_zero: false,
            max_leverage: 1,
            fee_buffer_bps: 10,
            initial_margin_rate_bps: 0,
            min_health_buffer: Fixed::ZERO,
        }
    }

    fn params() -> GridParams {
        GridParams {
            product: Product::Spot,
            mode: Mode::Long,
            lower_price: Fixed::from_units(90),
            upper_price: Fixed::from_units(110),
            grid_count: 4,
            spacing: Spacing::Arithmetic,
            quantity_per_grid: Fixed::from_units(1),
            leverage: 1,
            initial_position: Fixed::ZERO,
            reference_price: Some(Fixed::from_units(100)),
            start_trigger: None,
            take_profit: None,
            stop_loss: None,
            range_action: None,
        }
    }

    #[test]
    fn arithmetic_levels_are_interior_tick_aligned_and_ascending() {
        let levels = build_levels(&params(), &rules()).unwrap();
        assert_eq!(
            levels,
            vec![
                Fixed::from_units(94),
                Fixed::from_units(98),
                Fixed::from_units(102),
                Fixed::from_units(106),
            ]
        );
    }

    #[test]
    fn geometric_levels_are_ascending_and_inside_band() {
        let mut p = params();
        p.spacing = Spacing::Geometric;
        let levels = build_levels(&p, &rules()).unwrap();
        assert_eq!(levels.len(), 4);
        for pair in levels.windows(2) {
            assert!(pair[1] > pair[0]);
        }
        assert!(levels[0] > p.lower_price);
        assert!(levels[3] < p.upper_price);
    }

    #[test]
    fn initial_side_classifies_above_below_and_equal() {
        let r = Fixed::from_units(100);
        assert_eq!(initial_side(Fixed::from_units(99), r), Some(Side::Buy));
        assert_eq!(initial_side(Fixed::from_units(101), r), Some(Side::Sell));
        assert_eq!(initial_side(r, r), None);
    }

    #[test]
    fn validate_params_rejects_bad_bounds_precision_leverage_and_mode() {
        let mut r = rules();
        let mut p = params();
        assert_eq!(validate_params(&p, &r), Ok(()));

        p.lower_price = p.upper_price;
        assert_eq!(validate_params(&p, &r), Err(GridError::InvalidParams));
        p = params();
        p.grid_count = 0;
        assert_eq!(validate_params(&p, &r), Err(GridError::InvalidParams));
        p = params();
        p.grid_count = 201;
        assert_eq!(validate_params(&p, &r), Err(GridError::InvalidParams));
        p = params();
        p.quantity_per_grid = Fixed::from_raw(1);
        assert_eq!(validate_params(&p, &r), Err(GridError::InvalidPrecision));
        p = params();
        p.lower_price = Fixed::from_raw(1);
        assert_eq!(validate_params(&p, &r), Err(GridError::InvalidPrecision));
        p = params();
        p.leverage = 2;
        assert_eq!(validate_params(&p, &r), Err(GridError::InvalidParams));
        p = params();
        p.mode = Mode::Short;
        assert_eq!(validate_params(&p, &r), Err(GridError::InvalidParams));
        p = params();
        p.initial_position = Fixed::from_units(-1);
        assert_eq!(validate_params(&p, &r), Err(GridError::InvalidParams));
        p = params();
        p.reference_price = Some(Fixed::from_units(100));
        p.start_trigger = Some(crate::types::Trigger {
            price: Fixed::from_units(99),
            direction: crate::types::TriggerDirection::Above,
        });
        assert_eq!(validate_params(&p, &r), Err(GridError::InvalidParams));
        p = params();
        p.reference_price = Some(p.lower_price);
        assert_eq!(validate_params(&p, &r), Err(GridError::InvalidReference));
        p = params();
        p.take_profit = Some(Fixed::ZERO);
        assert_eq!(validate_params(&p, &r), Err(GridError::InvalidParams));
        p = params();
        p.stop_loss = Some(Fixed::ZERO);
        assert_eq!(validate_params(&p, &r), Err(GridError::InvalidParams));

        r.min_health_buffer = Fixed::ZERO;
        r.fee_buffer_bps = 10_001;
        assert_eq!(
            validate_params(&params(), &r),
            Err(GridError::InvalidParams)
        );
        r = rules();
        r.initial_margin_rate_bps = 10_001;
        assert_eq!(
            validate_params(&params(), &r),
            Err(GridError::InvalidParams)
        );
        r = rules();
        r.max_leverage = 0;
        assert_eq!(
            validate_params(&params(), &r),
            Err(GridError::InvalidParams)
        );
        r = rules();
        r.qty_step = Fixed::ZERO;
        assert_eq!(
            validate_params(&params(), &r),
            Err(GridError::InvalidParams)
        );
        r = rules();
        r.min_qty = Fixed::ZERO;
        assert_eq!(
            validate_params(&params(), &r),
            Err(GridError::InvalidParams)
        );
        r = rules();
        r.max_grid_count = 0;
        assert_eq!(
            validate_params(&params(), &r),
            Err(GridError::InvalidParams)
        );
    }

    #[test]
    fn geometric_ratio_rejects_band_too_narrow_for_tick() {
        let mut p = params();
        p.spacing = Spacing::Geometric;
        p.lower_price = Fixed::from_units(100);
        p.upper_price = Fixed::from_units(101);
        p.reference_price = Some(Fixed::from_raw(100 * SCALE + SCALE / 2));
        p.grid_count = 90;
        let mut r = rules();
        r.price_tick = Fixed::from_units(1);
        assert_eq!(build_levels(&p, &r), Err(GridError::DuplicateLevel));
    }
}
