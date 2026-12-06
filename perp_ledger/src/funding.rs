//! Funding schedule and premium math for perpetual markets (#46f).
//!
//! The ledger already owns the price-weighted cumulative index and the bounded
//! `BeginFundingSweep`/`SettleFundingChunk`/`EndFundingSweep` commands. This
//! module produces the next index from a live mark view:
//!
//! ```text
//! rate_8h  = clamp(venue_funding_rate + interest_rate, -cap, +cap)
//! rate     = rate_8h * settle_interval / 8h          (8/N normalization)
//! I_next   = max(0, I_now + basis_price * rate)
//! basis    = mark for FundingNotional::Mark, index for FundingNotional::Index
//! ```
//!
//! A positive rate makes longs pay shorts, matching the venue convention.
//! The MVP uses the venue's published funding rate (the Binance index/mark
//! decision); the premium-index producer remains a production follow-up.

use matchengine_raft::order_book::Fixed;

use crate::mark::MarkView;
use crate::types::FundingNotional;
use crate::types::FundingState;
use crate::types::InstrumentSpec;

/// The industry funding interval used for `8/N` normalization.
pub const FUNDING_BASE_INTERVAL_MS: u64 = 8 * 60 * 60 * 1000;

/// One funding boundary calculation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FundingPlan {
    pub instrument: u32,
    pub epoch: u64,
    pub previous_index: Fixed,
    pub index: Fixed,
    pub delta: Fixed,
    /// Clamped rate for the settle interval after 8/N normalization.
    pub rate: Fixed,
    /// Price multiplied by the rate (mark or index per the instrument spec).
    pub basis_price: Fixed,
    pub interval_ms: u64,
}

/// Compute the next funding index at a boundary.
///
/// `settle_interval_ms` is the actual schedule (normally
/// `spec.funding_interval_ms`; a demo may override it). `normalize` applies
/// the 8/N factor; tests and demos can disable it to make a short cadence
/// visible.
pub fn funding_plan(
    spec: &InstrumentSpec,
    current: &FundingState,
    view: &MarkView,
    epoch: u64,
    settle_interval_ms: u64,
    normalize: bool,
) -> Option<FundingPlan> {
    if view.mark <= Fixed::ZERO || view.index <= Fixed::ZERO || epoch <= current.epoch {
        return None;
    }
    let basis_price = match spec.funding_notional {
        FundingNotional::Mark => view.mark,
        FundingNotional::Index => view.index,
    };
    let raw = view.funding_rate + spec.interest_rate;
    let cap = spec.funding_rate_cap.max(Fixed::ZERO);
    let rate_8h = if raw > cap {
        cap
    } else if raw < -cap {
        -cap
    } else {
        raw
    };
    let interval_ms = settle_interval_ms.max(1);
    let rate = if normalize && FUNDING_BASE_INTERVAL_MS > 0 {
        rate_8h * Fixed::from_units(i128::from(interval_ms))
            / Fixed::from_units(i128::from(FUNDING_BASE_INTERVAL_MS))
    } else {
        rate_8h
    };
    let delta = basis_price * rate;
    let index = (current.index + delta).max(Fixed::ZERO);
    Some(FundingPlan {
        instrument: spec.instrument_id,
        epoch,
        previous_index: current.index,
        index,
        delta: index - current.index,
        rate,
        basis_price,
        interval_ms,
    })
}

/// Next boundary strictly after `now_ms`, aligned to the interval.
pub fn next_funding_boundary(now_ms: u64, interval_ms: u64) -> u64 {
    let interval = interval_ms.max(1);
    now_ms.div_ceil(interval).saturating_mul(interval)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mark::MarkView;

    fn spec(interval_ms: u64) -> InstrumentSpec {
        InstrumentSpec {
            instrument_id: 1,
            target: 1,
            symbol_id: 1,
            base_asset: 2,
            quote_asset: 4,
            settlement_asset: 4,
            price_tick: Fixed::from_units(1),
            qty_step: Fixed::from_units(1),
            max_leverage: 20,
            margin_tiers: Vec::new(),
            funding_interval_ms: interval_ms,
            funding_notional: FundingNotional::Mark,
            funding_rate_cap: Fixed::from_units(1) / Fixed::from_units(100),
            interest_rate: Fixed::ZERO,
            liquidation_fee_rate: Fixed::ZERO,
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: Fixed::ZERO,
            max_position: Fixed::from_units(1_000_000),
            max_order: Fixed::from_units(1_000_000),
            price_band_bps: 500,
            insurance_pool: 1,
            max_mark_age_ms: 5_000,
            max_mark_deviation_bps: 500,
        }
    }

    fn view(index: &str, mark: &str, funding_rate: &str) -> MarkView {
        MarkView {
            instrument: 1,
            epoch: 10,
            mark: mark.parse().unwrap(),
            index: index.parse().unwrap(),
            price_1: mark.parse().unwrap(),
            price_2: mark.parse().unwrap(),
            price_3: mark.parse().unwrap(),
            basis_ema: Fixed::ZERO,
            funding_rate: funding_rate.parse().unwrap(),
            next_funding_ms: 0,
            open_interest: Fixed::ZERO,
            insurance_balance: Fixed::ZERO,
            funding_epoch: 0,
            timestamp_ms: 1,
            healthy: true,
            reason: String::new(),
            sources: Vec::new(),
        }
    }

    #[test]
    fn eight_hour_rate_uses_the_mark_basis() {
        let mut spec = spec(FUNDING_BASE_INTERVAL_MS);
        spec.funding_rate_cap = "0.01".parse().unwrap();
        let current = FundingState::new(spec.funding_interval_ms, spec.funding_rate_cap);
        let plan = funding_plan(
            &spec,
            &current,
            &view("60000", "60000", "0.0001"),
            1,
            spec.funding_interval_ms,
            true,
        )
        .unwrap();
        assert_eq!(plan.rate, "0.0001".parse::<Fixed>().unwrap());
        assert_eq!(plan.index, "6".parse::<Fixed>().unwrap());
        assert_eq!(plan.delta, "6".parse::<Fixed>().unwrap());
    }

    #[test]
    fn one_hour_interval_is_normalized_by_eight() {
        let mut spec = spec(60 * 60 * 1000);
        spec.funding_rate_cap = "0.01".parse().unwrap();
        let current = FundingState::new(spec.funding_interval_ms, spec.funding_rate_cap);
        let plan = funding_plan(
            &spec,
            &current,
            &view("60000", "60000", "0.0008"),
            1,
            spec.funding_interval_ms,
            true,
        )
        .unwrap();
        assert_eq!(plan.rate, "0.0001".parse::<Fixed>().unwrap());
        assert_eq!(plan.index, "6".parse::<Fixed>().unwrap());
    }

    #[test]
    fn index_basis_and_cap_are_explicit() {
        let mut spec = spec(FUNDING_BASE_INTERVAL_MS);
        spec.funding_notional = FundingNotional::Index;
        spec.funding_rate_cap = "0.005".parse().unwrap();
        let current = FundingState::new(spec.funding_interval_ms, spec.funding_rate_cap);
        let plan = funding_plan(
            &spec,
            &current,
            &view("50000", "51000", "0.02"),
            1,
            spec.funding_interval_ms,
            true,
        )
        .unwrap();
        assert_eq!(plan.rate, "0.005".parse::<Fixed>().unwrap());
        assert_eq!(plan.basis_price, "50000".parse::<Fixed>().unwrap());
        assert_eq!(plan.index, "250".parse::<Fixed>().unwrap());
    }

    #[test]
    fn negative_rate_credits_longs_and_index_floors_at_zero() {
        let mut spec = spec(FUNDING_BASE_INTERVAL_MS);
        spec.funding_rate_cap = "0.01".parse().unwrap();
        let mut current = FundingState::new(spec.funding_interval_ms, spec.funding_rate_cap);
        current.index = "1".parse().unwrap();
        let plan = funding_plan(
            &spec,
            &current,
            &view("60000", "60000", "-0.0001"),
            1,
            spec.funding_interval_ms,
            true,
        )
        .unwrap();
        assert_eq!(plan.delta, "-1".parse::<Fixed>().unwrap());
        assert_eq!(plan.index, Fixed::ZERO);
    }

    #[test]
    fn boundary_is_strictly_after_now() {
        assert_eq!(next_funding_boundary(0, 1000), 0);
        assert_eq!(next_funding_boundary(1, 1000), 1000);
        assert_eq!(next_funding_boundary(1000, 1000), 1000);
        assert_eq!(next_funding_boundary(1001, 1000), 2000);
    }
}
