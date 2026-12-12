//! Options risk-close worker.
//!
//! The worker scans a bounded page of replicated short positions, asks the
//! ledger for the account's current stress health, and proposes a frozen
//! `LiquidateOptionPosition` decision when health is at or below the policy's
//! liquidation threshold. The ledger validates the mark epoch, position
//! sequence, execution band and health, then applies the collateral waterfall.
//! Duplicate replicas and retries converge on the same deterministic decision
//! id; a missed decision is simply re-proposed on the next scan.

use std::fmt;
use std::sync::Arc;

use matchengine_raft::order_book::Fixed;
use serde::Serialize;

use crate::client::ClientError;
use crate::client::OptionLedgerClient;
use crate::types::ContractId;
use crate::types::DecisionId;
use crate::types::OptionCommand;
use crate::types::OptionContractSpec;
use crate::types::OptionLiquidation;
use crate::types::OptionOutcome;
use crate::types::OrderView;
use crate::types::UserId;

#[derive(Debug)]
pub enum RiskError {
    Ledger(ClientError),
    Config(String),
}

impl fmt::Display for RiskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ledger(error) => write!(f, "risk ledger: {error}"),
            Self::Config(message) => write!(f, "risk config: {message}"),
        }
    }
}

impl std::error::Error for RiskError {}

impl From<ClientError> for RiskError {
    fn from(error: ClientError) -> Self {
        Self::Ledger(error)
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RiskStats {
    pub scanned: u64,
    pub shorts: u64,
    pub liquidatable: u64,
    pub liquidated: u64,
    pub cancelled: u64,
    pub skipped: u64,
    pub failures: u64,
}

#[derive(Clone, Debug)]
pub struct RiskConfig {
    pub contract: ContractId,
    pub page_limit: usize,
    pub max_decisions: usize,
    /// Extra execution premium over the option mark, in basis points, used to
    /// represent the auction/backstop fill. Must stay inside the contract band.
    pub execution_bps: u32,
}

impl Default for RiskConfig {
    fn default() -> Self {
        Self {
            contract: 1,
            page_limit: 128,
            max_decisions: 32,
            execution_bps: 0,
        }
    }
}

/// The contract spec is immutable for risk purposes (the ledger re-validates
/// the contract phase and band on every decision). One read per worker per
/// 30s avoids a per-tick contract round trip across a large chain.
const SPEC_REFRESH_MS: u64 = 30_000;

pub struct RiskWorker {
    client: OptionLedgerClient,
    config: RiskConfig,
    spec_cache: Option<(Arc<OptionContractSpec>, u64)>,
}

impl RiskWorker {
    pub fn new(client: OptionLedgerClient, config: RiskConfig) -> Result<Self, RiskError> {
        if config.contract == 0 {
            return Err(RiskError::Config("contract must be positive".into()));
        }
        if config.max_decisions == 0 {
            return Err(RiskError::Config("max_decisions must be positive".into()));
        }
        Ok(Self {
            client,
            config,
            spec_cache: None,
        })
    }

    pub fn contract(&self) -> ContractId {
        self.config.contract
    }

    async fn cached_spec(&mut self, now_ms: u64) -> Result<Arc<OptionContractSpec>, RiskError> {
        if let Some((spec, fetched_ms)) = &self.spec_cache
            && now_ms.saturating_sub(*fetched_ms) < SPEC_REFRESH_MS
        {
            return Ok(spec.clone());
        }
        let spec = Arc::new(
            self.client
                .contract(self.config.contract)
                .await?
                .ok_or_else(|| RiskError::Config("contract is not configured".into()))?,
        );
        self.spec_cache = Some((spec.clone(), now_ms));
        Ok(spec)
    }

    pub async fn tick(&mut self, now_ms: u64) -> Result<RiskStats, RiskError> {
        let spec = self.cached_spec(now_ms).await?;
        let mark = self
            .client
            .contract_risk(self.config.contract)
            .await?
            .and_then(|risk| risk.mark)
            .ok_or_else(|| RiskError::Config("no replicated mark is available".into()))?;
        if mark.mark <= Fixed::ZERO {
            return Err(RiskError::Config("replicated mark is not positive".into()));
        }
        let mut stats = RiskStats::default();
        let mut after = (0u64, 0u32);
        'pages: loop {
            let page = self
                .client
                .positions_page(Some(after), self.config.page_limit)
                .await?;
            if page.is_empty() {
                break;
            }
            let page_len = page.len();
            for view in page {
                let key = (view.position.user, view.position.contract);
                after = key;
                stats.scanned += 1;
                if view.position.contract != self.config.contract
                    || view.position.size >= Fixed::ZERO
                {
                    continue;
                }
                stats.shorts += 1;
                let risk = match self
                    .client
                    .risk(view.position.user, self.config.contract)
                    .await?
                {
                    Some(risk) => risk,
                    None => {
                        stats.skipped += 1;
                        continue;
                    }
                };
                if risk.liquidation_health <= Fixed::ZERO || risk.health > risk.liquidation_health {
                    stats.skipped += 1;
                    continue;
                }
                if risk.risk_ts_ms == 0
                    || risk.risk_max_age_ms == 0
                    || now_ms.saturating_sub(risk.risk_ts_ms) > risk.risk_max_age_ms
                    || risk.risk_ts_ms > now_ms.saturating_add(risk.risk_max_age_ms)
                {
                    stats.skipped += 1;
                    continue;
                }
                stats.liquidatable += 1;

                // A working order would let the position reopen after the
                // close. Cancel the user's orders for this contract first and
                // retry on the next scan once the ingestor retires them.
                let open = self
                    .client
                    .orders_for_user(view.position.user, true, 64)
                    .await?;
                let mut cancelled = 0u64;
                for order in open
                    .iter()
                    .filter(|order| order.order.contract == self.config.contract)
                {
                    if self.cancel(order).await {
                        cancelled += 1;
                    }
                }
                if cancelled > 0 {
                    stats.cancelled += cancelled;
                    continue;
                }

                let execution_price = matched_execution(
                    mark.mark,
                    self.config.execution_bps.min(spec.price_band_bps),
                    &spec,
                );
                let decision_id = liquidation_decision_id(
                    view.position.user,
                    self.config.contract,
                    view.position.updated_seq,
                    risk.risk_epoch,
                );
                let evidence = format!(
                    "health={};margin={};mark={};epoch={};ts={}",
                    risk.health, risk.maintenance_margin, mark.mark, risk.risk_epoch, now_ms
                );
                let command = OptionCommand::LiquidateOptionPosition {
                    decision_id,
                    user: view.position.user,
                    contract: self.config.contract,
                    position_seq: view.position.updated_seq,
                    mark_epoch: risk.risk_epoch,
                    execution_price,
                    reason: "margin_call".to_string(),
                    evidence: evidence.chars().take(240).collect(),
                    now_ms,
                };
                match self.client.submit(&command).await?.outcome {
                    OptionOutcome::Liquidated { .. } => {
                        stats.liquidated += 1;
                    }
                    OptionOutcome::Rejected { code } => match code {
                        crate::types::OptionErrorCode::DecisionConflict => {
                            if self.client.liquidation(decision_id).await?.is_some() {
                                stats.liquidated += 1;
                            } else {
                                stats.skipped += 1;
                            }
                        }
                        crate::types::OptionErrorCode::AccountHealthy
                        | crate::types::OptionErrorCode::UnknownPosition
                        | crate::types::OptionErrorCode::StaleRisk
                        | crate::types::OptionErrorCode::ContractNotTrading
                        | crate::types::OptionErrorCode::OpenOrdersRemain => {
                            stats.skipped += 1;
                        }
                        _ => stats.failures += 1,
                    },
                    _ => stats.failures += 1,
                }
                if stats.liquidated >= self.config.max_decisions as u64 {
                    break 'pages;
                }
            }
            if page_len < self.config.page_limit {
                break;
            }
        }
        Ok(stats)
    }

    async fn cancel(&self, order: &OrderView) -> bool {
        match self.client.cancel_intent(order.order.id).await {
            Ok(_) => true,
            Err(error) => {
                tracing::warn!(
                    contract = self.config.contract,
                    order = %order.order.id,
                    %error,
                    "risk cancel failed"
                );
                false
            }
        }
    }

    pub async fn liquidations_for_user(
        &self,
        user: UserId,
        limit: usize,
    ) -> Result<Vec<OptionLiquidation>, RiskError> {
        self.client
            .liquidations_for_user(user, limit)
            .await
            .map_err(RiskError::Ledger)
    }
}

fn matched_execution(mark: Fixed, bps: u32, spec: &OptionContractSpec) -> Fixed {
    let bump = mark * Fixed::from_units(i128::from(bps)) / Fixed::from_units(10_000);
    let price = mark + bump;
    if spec.price_tick > Fixed::ZERO {
        let steps = (price / spec.price_tick).raw() / Fixed::from_units(1).raw();
        let floored = spec.price_tick * Fixed::from_units(steps.max(1));
        if floored > Fixed::ZERO {
            return floored;
        }
    }
    price
}

/// Deterministic id shared by every replica proposing the same close.
pub fn liquidation_decision_id(
    user: UserId,
    contract: ContractId,
    position_seq: u64,
    mark_epoch: u64,
) -> DecisionId {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"option-liquidation");
    hasher.update(&user.to_le_bytes());
    hasher.update(&contract.to_le_bytes());
    hasher.update(&position_seq.to_le_bytes());
    hasher.update(&mark_epoch.to_le_bytes());
    let hash = hasher.finalize();
    let raw = u128::from_le_bytes(hash.as_bytes()[..16].try_into().expect("16-byte hash"));
    raw.max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ExerciseStyle;
    use crate::types::OptionRight;
    use crate::types::SettlementStyle;

    fn spec() -> OptionContractSpec {
        OptionContractSpec {
            contract_id: 1,
            target: 1,
            symbol_id: 1,
            underlying_id: 1,
            contract_multiplier: Fixed::from_units(100),
            quote_asset: 2,
            settlement_asset: 2,
            premium_asset: 2,
            expiry_ts: 1,
            last_trade_ts: 1,
            settlement_ts: 2,
            strike: Fixed::from_units(500),
            right: OptionRight::Call,
            exercise_style: ExerciseStyle::European,
            settlement_style: SettlementStyle::Cash,
            price_tick: Fixed::from_units(1) / Fixed::from_units(100),
            qty_step: Fixed::from_units(1),
            min_order: Fixed::from_units(1),
            max_order: Fixed::from_units(1_000),
            max_position: Fixed::from_units(1_000),
            max_exercise: Fixed::from_units(1_000),
            status: crate::types::ContractStatus::Trading,
            auto_exercise: true,
            price_band_bps: 500,
            max_leverage: 5,
            margin_tiers: Vec::new(),
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: Fixed::ZERO,
            exercise_fee_rate: Fixed::ZERO,
            settlement_fee_rate: Fixed::ZERO,
            insurance_pool: 1,
        }
    }

    #[test]
    fn decision_ids_are_deterministic_and_payload_specific() {
        let first = liquidation_decision_id(7, 1, 4, 2);
        assert_eq!(first, liquidation_decision_id(7, 1, 4, 2));
        assert_ne!(first, liquidation_decision_id(7, 1, 5, 2));
        assert_ne!(first, liquidation_decision_id(7, 1, 4, 3));
        assert_ne!(first, liquidation_decision_id(8, 1, 4, 2));
        assert_ne!(first, 0);
    }

    #[test]
    fn execution_stays_inside_the_tick_grid() {
        let spec = spec();
        let mark = Fixed::from_units(10) + Fixed::from_units(1) / Fixed::from_units(4);
        let execution = matched_execution(mark, 100, &spec);
        assert_eq!(
            execution,
            Fixed::from_units(10) + Fixed::from_units(35) / Fixed::from_units(100)
        );
        assert!(execution > mark);
        assert_eq!(matched_execution(mark, 0, &spec), mark);
    }
}
