//! Delivery liquidation sizing, proposal and decision ids.
//!
//! The delivery ledger is the authority: it validates the mark epoch, position
//! sequence, health and volume, computes the inverse bankruptcy price and
//! creates the reduce-only auction order with ADL/backstop orders. This module
//! provides the worker's deterministic proposal helpers.

use matchengine_raft::order_book::Fixed;

use crate::types::ContractSpec;
use crate::types::DeliveryCommand;
use crate::types::DeliveryContractStatus;
use crate::types::Position;
use crate::types::PositionRisk;

/// Default target health after a partial close.
pub const DEFAULT_TARGET_HEALTH: &str = "1.25";
/// Default maximum fraction of the open position in one proposal.
pub const DEFAULT_MAX_FRACTION: &str = "1.0";

/// Liquidation proposals are allowed only while the contract accepts risk
/// reduction. `ExpiryHalt` and later phases stop new liquidation decisions.
pub fn status_allows_liquidation(status: DeliveryContractStatus) -> bool {
    matches!(
        status,
        DeliveryContractStatus::Trading | DeliveryContractStatus::CloseOnly
    )
}

/// One liquidation decision id, stable for `(contract, position_seq, mark_epoch)`.
/// The retry path reuses it; a fill that changes the position sequence creates
/// a new id.
pub fn liquidation_decision_id(contract: u32, position_seq: u64, mark_epoch: u64) -> u128 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"delivery-liquidation");
    hasher.update(&contract.to_le_bytes());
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

/// Partial-first target volume (inverse/base-quantity contract terms).
///
/// Closing `x` leaves maintenance margin proportional to `(q - x) / q` and
/// (approximately) the same base-coin equity, so restoring
/// `equity / MM >= target` needs:
///
/// ```text
/// x >= q * (1 - equity / (target * MM))
/// ```
///
/// The result is rounded up to the contract's quantity step and capped by the
/// open size, the contract maximum order and the worker's partial fraction. A
/// deeply negative equity yields the full capped size (escalation).
pub fn target_volume(
    risk: &PositionRisk,
    spec: &ContractSpec,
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
    let step_raw = step.raw().max(1);
    let steps = (volume.raw() + step_raw - 1) / step_raw;
    volume = Fixed::from_raw(steps.saturating_mul(step.raw()));
    let mut cap = size.min(spec.max_order);
    if max_fraction > Fixed::ZERO && max_fraction < Fixed::from_units(1) {
        cap = cap.min(size * max_fraction);
    }
    let cap_steps = cap.raw() / step.raw().max(1);
    cap = Fixed::from_raw(cap_steps.saturating_mul(step.raw()));
    if cap < step {
        cap = if size >= step { step } else { size };
    }
    volume.min(cap).max(step).min(size)
}

/// True when `mark` has crossed the position's inverse liquidation price.
pub fn crossed_liquidation_price(risk: &PositionRisk, mark: Fixed) -> bool {
    if risk.size == Fixed::ZERO || risk.liquidation_price <= Fixed::ZERO || mark <= Fixed::ZERO {
        return false;
    }
    if risk.size.raw() > 0 {
        mark <= risk.liquidation_price
    } else {
        mark >= risk.liquidation_price
    }
}

/// True when the candidate is eligible for a liquidation proposal: either its
/// health is at/below maintenance or the mark crossed its liquidation price.
pub fn should_liquidate(risk: &PositionRisk, mark: Fixed) -> bool {
    risk.size != Fixed::ZERO
        && (risk.health <= Fixed::from_units(1) || crossed_liquidation_price(risk, mark))
}

/// A ready-to-submit liquidation decision. The ledger validates all fields and
/// creates the reduce-only auction order + outbox record atomically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiquidationProposal {
    pub user: u64,
    pub contract: u32,
    pub position_seq: u64,
    pub volume: Fixed,
    pub decision_id: u128,
    pub mark_epoch: u64,
    pub mark: Fixed,
}

impl LiquidationProposal {
    pub fn command(&self, evidence: &str) -> DeliveryCommand {
        DeliveryCommand::StartLiquidationAuction {
            decision_id: self.decision_id,
            user: self.user,
            contract: self.contract,
            position_seq: self.position_seq,
            volume: self.volume,
            mark_epoch: self.mark_epoch,
            mark: self.mark,
            reason: "mark_price_liquidation".to_string(),
            evidence: evidence.to_string(),
        }
    }
}

/// Builds a liquidation proposal for one candidate, applying the contract
/// status gate, position-sequence check and inverse partial-first sizing.
#[allow(clippy::too_many_arguments)]
pub fn propose_liquidation(
    risk: &PositionRisk,
    position: &Position,
    spec: &ContractSpec,
    mark_epoch: u64,
    mark: Fixed,
    target_health: Fixed,
    max_fraction: Fixed,
) -> Option<LiquidationProposal> {
    if !status_allows_liquidation(spec.status)
        || mark <= Fixed::ZERO
        || mark_epoch == 0
        || risk.user != position.user
        || risk.contract != spec.contract_id
        || position.contract != spec.contract_id
        || !position.is_open()
        || !should_liquidate(risk, mark)
    {
        return None;
    }
    let volume = target_volume(risk, spec, target_health, max_fraction);
    if volume <= Fixed::ZERO || volume > position.size.abs() || volume > spec.max_order {
        return None;
    }
    Some(LiquidationProposal {
        user: risk.user,
        contract: spec.contract_id,
        position_seq: position.updated_seq,
        volume,
        decision_id: liquidation_decision_id(spec.contract_id, position.updated_seq, mark_epoch),
        mark_epoch,
        mark,
    })
}

/// Parses the default target health string once per worker construction.
pub fn default_target_health() -> Fixed {
    DEFAULT_TARGET_HEALTH
        .parse()
        .expect("valid default target health")
}

/// Parses the default max fraction string once per worker construction.
pub fn default_max_fraction() -> Fixed {
    DEFAULT_MAX_FRACTION
        .parse()
        .expect("valid default max fraction")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::DeliveryContractType;
    use crate::types::DeliveryMarginTier;
    use crate::types::PositionState;
    use crate::types::asset_id;

    fn spec() -> ContractSpec {
        ContractSpec {
            contract_id: 1,
            target: 1,
            symbol_id: 1,
            base_asset: asset_id("BTC"),
            quote_asset: asset_id("USDT"),
            contract_multiplier: Fixed::from_units(100),
            price_tick: "0.1".parse().unwrap(),
            qty_step: "0.001".parse().unwrap(),
            min_order: Fixed::from_units(1),
            max_position: Fixed::from_units(1_000_000),
            max_order: Fixed::from_units(10),
            max_leverage: 20,
            margin_tiers: vec![DeliveryMarginTier {
                max_notional_base: Fixed::from_units(1_000_000_000),
                max_leverage: 20,
                maintenance_margin_rate: "0.005".parse().unwrap(),
                maintenance_amount_base: Fixed::ZERO,
            }],
            liquidation_fee_rate: Fixed::ZERO,
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: Fixed::ZERO,
            settlement_fee_rate: Fixed::ZERO,
            price_band_bps: 500,
            insurance_pool: 1,
            max_mark_age_ms: 5_000,
            max_mark_deviation_bps: 500,
            expiry_ts: 4_102_444_800_000,
            last_trade_ts: 0,
            settlement_ts: 4_102_444_800_000,
            cutoff_before_expiry_ms: 600_000,
            settlement_window_ms: 1_800_000,
            min_settlement_samples: 1_800,
            settlement_sources: Vec::new(),
            delist_after_ms: 0,
            status: DeliveryContractStatus::Trading,
            contract_type: DeliveryContractType::CurrentQuarter,
            display_alias: String::new(),
        }
    }

    fn risk(size: &str, margin: &str, pnl: &str, mm: &str, health: &str) -> PositionRisk {
        PositionRisk {
            user: 7,
            contract: 1,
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

    fn position(size: &str, seq: u64) -> Position {
        Position {
            user: 7,
            contract: 1,
            size: size.parse().unwrap(),
            entry_price: "100".parse().unwrap(),
            margin: Fixed::from_units(10),
            realized_pnl: Fixed::ZERO,
            liquidation_price: "95".parse().unwrap(),
            state: PositionState::Open,
            opened_seq: 1,
            updated_seq: seq,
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
    fn decision_ids_change_with_contract_position_and_mark_epoch() {
        let first = liquidation_decision_id(1, 7, 100);
        assert_eq!(first, liquidation_decision_id(1, 7, 100));
        assert_ne!(first, liquidation_decision_id(1, 8, 100));
        assert_ne!(first, liquidation_decision_id(1, 7, 101));
        assert_ne!(first, liquidation_decision_id(2, 7, 100));
    }

    #[test]
    fn status_gate_only_allows_trading_and_close_only() {
        assert!(status_allows_liquidation(DeliveryContractStatus::Trading));
        assert!(status_allows_liquidation(DeliveryContractStatus::CloseOnly));
        for status in [
            DeliveryContractStatus::Listed,
            DeliveryContractStatus::ExpiryHalt,
            DeliveryContractStatus::Settling,
            DeliveryContractStatus::Settled,
            DeliveryContractStatus::Delisted,
        ] {
            assert!(!status_allows_liquidation(status), "{status:?}");
        }
    }

    #[test]
    fn proposal_requires_open_position_and_accepts_stopped_out_contracts() {
        let risk = risk("4", "8", "-3", "8", "0.625");
        let position = position("4", 9);
        let mut contract = spec();
        let proposal = propose_liquidation(
            &risk,
            &position,
            &contract,
            5,
            "90".parse().unwrap(),
            default_target_health(),
            default_max_fraction(),
        )
        .expect("proposal");
        assert_eq!(proposal.position_seq, 9);
        assert_eq!(proposal.decision_id, liquidation_decision_id(1, 9, 5));
        assert_eq!(proposal.volume, Fixed::from_units(2));

        contract.status = DeliveryContractStatus::ExpiryHalt;
        assert!(
            propose_liquidation(
                &risk,
                &position,
                &contract,
                5,
                "90".parse().unwrap(),
                default_target_health(),
                default_max_fraction(),
            )
            .is_none()
        );

        let mut closed = position;
        closed.state = PositionState::Closed;
        assert!(
            propose_liquidation(
                &risk,
                &closed,
                &spec(),
                5,
                "90".parse().unwrap(),
                default_target_health(),
                default_max_fraction(),
            )
            .is_none()
        );
    }
}
