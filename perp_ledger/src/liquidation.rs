//! Liquidation sizing and decision ids for the #46f risk worker.
//!
//! The perp ledger is the authority: it validates the mark epoch, position
//! sequence, health and volume, computes the bankruptcy price and creates the
//! reduce-only market order. This module only provides the worker's
//! deterministic proposal.

use matchengine_raft::order_book::Fixed;

use crate::types::InstrumentSpec;
use crate::types::PositionRisk;

/// One liquidation decision id, stable for `(instrument, position_seq, mark_epoch)`.
/// The retry path reuses it; a fill that changes the position sequence creates
/// a new id.
pub fn liquidation_decision_id(instrument: u32, position_seq: u64, mark_epoch: u64) -> u128 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"perp-liquidation");
    hasher.update(&instrument.to_le_bytes());
    hasher.update(&position_seq.to_le_bytes());
    hasher.update(&mark_epoch.to_le_bytes());
    let hash = hasher.finalize();
    u128::from(u64::from_le_bytes(
        hash.as_bytes()[..8]
            .try_into()
            .expect("8-byte liquidation hash"),
    ))
    .max(1)
}

/// Partial-first target volume.
///
/// Closing `x` leaves maintenance margin proportional to `(q - x) / q` and
/// (approximately) the same equity, so restoring `equity / MM >= target`
/// needs:
///
/// ```text
/// x >= q * (1 - equity / (target * MM))
/// ```
///
/// The result is rounded up to the quantity step, capped by the open size,
/// the instrument maximum order and the worker's partial fraction. A deeply
/// negative equity yields the full capped size, i.e. an escalation.
pub fn target_volume(
    risk: &PositionRisk,
    spec: &InstrumentSpec,
    target_health: Fixed,
    max_fraction: Fixed,
) -> Fixed {
    let size = risk.size.abs();
    let maintenance = risk.maintenance_margin;
    let step = spec.qty_step;
    if size <= Fixed::ZERO
        || maintenance <= Fixed::ZERO
        || target_health <= Fixed::from_units(1)
        || step <= Fixed::ZERO
    {
        return Fixed::ZERO;
    }
    if risk.health >= target_health {
        return Fixed::ZERO;
    }
    let target_mm = maintenance * target_health;
    let ratio = (risk.equity / target_mm).max(Fixed::ZERO);
    let fraction = (Fixed::from_units(1) - ratio).max(Fixed::ZERO);
    let mut volume = size * fraction;
    // Round up to a whole step.
    let step_raw = step.raw().max(1);
    let steps = (volume.raw() + step_raw - 1) / step_raw;
    volume = Fixed::from_raw(steps.saturating_mul(step.raw()));
    let mut cap = size.min(spec.max_order);
    if max_fraction > Fixed::ZERO && max_fraction < Fixed::from_units(1) {
        cap = cap.min(size * max_fraction);
    }
    // Keep the cap step-aligned and never below one step.
    let cap_steps = cap.raw() / step.raw().max(1);
    cap = Fixed::from_raw(cap_steps.saturating_mul(step.raw()));
    if cap < step {
        cap = if size >= step { step } else { size };
    }
    volume = volume.min(cap).max(step).min(size);
    volume
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::FundingNotional;
    use crate::types::PositionRisk;

    fn spec() -> InstrumentSpec {
        InstrumentSpec {
            instrument_id: 1,
            target: 1,
            symbol_id: 1,
            base_asset: 2,
            quote_asset: 4,
            settlement_asset: 4,
            price_tick: Fixed::from_units(1),
            qty_step: "0.001".parse().unwrap(),
            max_leverage: 20,
            margin_tiers: Vec::new(),
            funding_interval_ms: 8 * 60 * 60 * 1000,
            funding_notional: FundingNotional::Mark,
            funding_rate_cap: "0.01".parse().unwrap(),
            interest_rate: Fixed::ZERO,
            liquidation_fee_rate: Fixed::ZERO,
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: Fixed::ZERO,
            max_position: Fixed::from_units(1_000_000),
            max_order: Fixed::from_units(10),
            price_band_bps: 500,
            insurance_pool: 1,
            max_mark_age_ms: 5_000,
            max_mark_deviation_bps: 500,
        }
    }

    fn risk(size: &str, margin: &str, pnl: &str, mm: &str, health: &str) -> PositionRisk {
        PositionRisk {
            user: 7,
            instrument: 1,
            size: size.parse().unwrap(),
            entry_price: "100".parse().unwrap(),
            margin: margin.parse().unwrap(),
            mark: "90".parse().unwrap(),
            equity: (margin.parse::<Fixed>().unwrap() + pnl.parse::<Fixed>().unwrap()),
            unrealized_pnl: pnl.parse().unwrap(),
            maintenance_margin: mm.parse().unwrap(),
            health: health.parse().unwrap(),
            liquidation_price: "95".parse().unwrap(),
            adl_rank: Fixed::ZERO,
        }
    }

    #[test]
    fn partial_volume_restores_the_target_health() {
        // equity 5, MM 8, target 1.25 => close 1 - 5/10 = 50% of 4 = 2.
        let risk = risk("4", "8", "-3", "8", "0.625");
        let volume = target_volume(
            &risk,
            &spec(),
            "1.25".parse().unwrap(),
            Fixed::from_units(1),
        );
        assert_eq!(volume, Fixed::from_units(2));
    }

    #[test]
    fn negative_equity_escalates_to_the_capped_full_size() {
        let risk = risk("10", "10", "-20", "9", "-1.111");
        let volume = target_volume(
            &risk,
            &spec(),
            "1.25".parse().unwrap(),
            Fixed::from_units(1),
        );
        assert_eq!(volume, Fixed::from_units(10));
    }

    #[test]
    fn max_order_and_partial_fraction_cap_the_target() {
        let risk = risk("100", "100", "-120", "90", "-0.222");
        let volume = target_volume(
            &risk,
            &spec(),
            "1.25".parse().unwrap(),
            "0.1".parse().unwrap(),
        );
        assert_eq!(volume, Fixed::from_units(10));
        let mut wide = spec();
        wide.max_order = Fixed::from_units(1000);
        let volume = target_volume(
            &risk,
            &wide,
            "1.25".parse().unwrap(),
            "0.1".parse().unwrap(),
        );
        assert_eq!(volume, Fixed::from_units(10));
    }

    #[test]
    fn healthy_position_and_degenerate_inputs_have_no_target() {
        let healthy = risk("1", "10", "0", "8", "1.25");
        assert_eq!(
            target_volume(
                &healthy,
                &spec(),
                "1.25".parse().unwrap(),
                Fixed::from_units(1)
            ),
            Fixed::ZERO
        );
        let zero_mm = risk("1", "10", "0", "0", "0");
        assert_eq!(
            target_volume(
                &zero_mm,
                &spec(),
                "1.25".parse().unwrap(),
                Fixed::from_units(1)
            ),
            Fixed::ZERO
        );
    }

    #[test]
    fn decision_ids_change_with_the_position_and_mark_epoch() {
        let first = liquidation_decision_id(1, 7, 100);
        assert_eq!(first, liquidation_decision_id(1, 7, 100));
        assert_ne!(first, liquidation_decision_id(1, 8, 100));
        assert_ne!(first, liquidation_decision_id(1, 7, 101));
        assert_ne!(first, liquidation_decision_id(2, 7, 100));
    }
}
