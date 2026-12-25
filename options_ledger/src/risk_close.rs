//! Options risk-close worker.
//!
//! The worker scans a bounded page of replicated short positions, asks the
//! ledger for the account's current stress health, and proposes a frozen
//! `LiquidateOptionPosition` decision when health is at or below the policy's
//! liquidation threshold. The ledger validates the mark epoch, position
//! sequence, execution band and health, then applies the collateral waterfall.
//! Duplicate replicas and retries converge on the same deterministic decision
//! id; a missed decision is simply re-proposed on the next scan.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use matchengine_raft::order_book::Fixed;
use serde::Serialize;

use crate::client::ClientError;
use crate::client::OptionLedgerClient;
use crate::types::ContractId;
use crate::types::ContractStatus;
use crate::types::DecisionId;
use crate::types::OptionCommand;
use crate::types::OptionContractSpec;
use crate::types::OptionLiquidation;
use crate::types::OptionMark;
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

/// Batched risk-worker configuration: one process drives every contract in a
/// cell (or one shard of it). `max_decisions` is a shared per-tick write
/// budget, so a liquidation burst on one contract cannot starve the rest
/// across ticks (the contract cursor rotates).
#[derive(Clone, Debug)]
pub struct RiskSetConfig {
    pub contracts: Vec<ContractId>,
    pub page_limit: usize,
    pub max_decisions: usize,
    pub execution_bps: u32,
}

/// Aggregated result of one batched risk scan.
#[derive(Clone, Copy, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RiskSetStats {
    /// Configured contract count.
    pub contracts: usize,
    pub scanned: u64,
    pub shorts: u64,
    pub liquidatable: u64,
    pub liquidated: u64,
    pub cancelled: u64,
    pub skipped: u64,
    pub failures: u64,
    /// Contracts whose scan failed (for example no replicated mark yet).
    pub contract_errors: u64,
    /// Contract errors suppressed by the per-error-class warning throttle.
    pub suppressed_errors: u64,
}

impl RiskSetStats {
    fn add(&mut self, row: &RiskStats) {
        self.scanned += row.scanned;
        self.shorts += row.shorts;
        self.liquidatable += row.liquidatable;
        self.liquidated += row.liquidated;
        self.cancelled += row.cancelled;
        self.skipped += row.skipped;
        self.failures += row.failures;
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
        self.tick_with_budget(now_ms, self.config.max_decisions)
            .await
    }

    /// One scan capped by a caller-supplied decision budget. The batched set
    /// shares one budget across contracts; a liquidation burst stops the scan
    /// instead of proposing an unbounded number of closes in one tick.
    pub async fn tick_with_budget(
        &mut self,
        now_ms: u64,
        max_decisions: usize,
    ) -> Result<RiskStats, RiskError> {
        if max_decisions == 0 {
            return Ok(RiskStats::default());
        }
        let spec = self.cached_spec(now_ms).await?;
        if matches!(
            spec.status,
            ContractStatus::Settled | ContractStatus::Delisted
        ) {
            // A terminal contract has no positions to close; avoid the mark and
            // position-page reads on every idle tick.
            return Ok(RiskStats::default());
        }
        let Some(mark) = usable_risk_mark(
            self.client
                .contract_risk(self.config.contract)
                .await?
                .and_then(|risk| risk.mark),
        )?
        else {
            // A zero mark is ordinary for a worthless deep-OTM contract near
            // expiry. The ledger rejects zero-mark liquidations, and a short
            // option with zero mark has no liability to close here, so skip
            // the contract instead of reporting a worker failure every tick.
            return Ok(RiskStats::default());
        };
        let mut stats = RiskStats::default();
        // Contract-scoped page: only this contract's positions are read. The
        // old global `positions_page` made every risk child scan every
        // position in the ledger.
        let mut start_user = 0u64;
        'pages: loop {
            let page = self
                .client
                .positions_by_contract(self.config.contract, start_user, self.config.page_limit)
                .await?;
            if page.is_empty() {
                break;
            }
            let page_len = page.len();
            let mut last_user = None;
            for position in page.positions {
                last_user = Some(position.user);
                stats.scanned += 1;
                if position.size >= Fixed::ZERO {
                    continue;
                }
                stats.shorts += 1;
                let risk = match self
                    .client
                    .risk(position.user, self.config.contract)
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
                let open = self.client.orders_for_user(position.user, true, 64).await?;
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
                    position.user,
                    self.config.contract,
                    position.updated_seq,
                    risk.risk_epoch,
                );
                let evidence = format!(
                    "health={};margin={};mark={};epoch={};ts={}",
                    risk.health, risk.maintenance_margin, mark.mark, risk.risk_epoch, now_ms
                );
                let command = OptionCommand::LiquidateOptionPosition {
                    decision_id,
                    user: position.user,
                    contract: self.config.contract,
                    position_seq: position.updated_seq,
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
                if stats.liquidated >= max_decisions as u64 {
                    break 'pages;
                }
            }
            if page_len < self.config.page_limit {
                break;
            }
            let Some(last_user) = last_user else {
                break;
            };
            if last_user == UserId::MAX {
                break;
            }
            start_user = last_user.saturating_add(1);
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

/// One batched risk process. Contracts are deduplicated and sorted, and the
/// scan starts at a rotating cursor so a contract that consumes the decision
/// budget every tick cannot starve the contracts after it.
pub struct RiskWorkerSet {
    workers: Vec<RiskWorker>,
    max_decisions: usize,
    cursor: usize,
    /// Per-error-class `(last_logged_ms, suppressed_count)`. Missing marks are
    /// routine while a chain is listing or its pricer is degraded; logging one
    /// warning per contract per tick floods the pod logs.
    error_log: BTreeMap<String, (u64, u64)>,
}

const ERROR_LOG_INTERVAL_MS: u64 = 60_000;
const ERROR_LOG_CLASSES: usize = 64;

impl RiskWorkerSet {
    pub fn new(client: OptionLedgerClient, config: RiskSetConfig) -> Result<Self, RiskError> {
        if config.contracts.is_empty() {
            return Err(RiskError::Config(
                "at least one contract is required".into(),
            ));
        }
        if config.max_decisions == 0 {
            return Err(RiskError::Config("max_decisions must be positive".into()));
        }
        if config.contracts.contains(&0) {
            return Err(RiskError::Config("contract must be positive".into()));
        }
        let mut contracts = config.contracts;
        contracts.sort_unstable();
        contracts.dedup();
        let workers = contracts
            .into_iter()
            .map(|contract| {
                RiskWorker::new(
                    client.clone(),
                    RiskConfig {
                        contract,
                        page_limit: config.page_limit,
                        max_decisions: config.max_decisions,
                        execution_bps: config.execution_bps,
                    },
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            workers,
            max_decisions: config.max_decisions,
            cursor: 0,
            error_log: BTreeMap::new(),
        })
    }

    pub fn contracts(&self) -> Vec<ContractId> {
        self.workers.iter().map(RiskWorker::contract).collect()
    }

    pub fn len(&self) -> usize {
        self.workers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.workers.is_empty()
    }

    /// Scan every contract until the shared decision budget is exhausted. A
    /// failing contract is counted and logged; it never stops the other
    /// contracts (a contract without a replicated mark is routine).
    pub async fn tick(&mut self, now_ms: u64) -> RiskSetStats {
        let len = self.workers.len();
        let mut stats = RiskSetStats {
            contracts: len,
            ..RiskSetStats::default()
        };
        if len == 0 {
            return stats;
        }
        let mut remaining = self.max_decisions;
        let mut processed = 0;
        let mut failures: BTreeMap<String, u64> = BTreeMap::new();
        for offset in 0..len {
            if remaining == 0 {
                break;
            }
            let index = (self.cursor + offset) % len;
            let worker = &mut self.workers[index];
            match worker.tick_with_budget(now_ms, remaining).await {
                Ok(row) => {
                    stats.add(&row);
                    remaining = remaining.saturating_sub(row.liquidated as usize);
                }
                Err(error) => {
                    stats.contract_errors += 1;
                    *failures.entry(error.to_string()).or_insert(0) += 1;
                }
            }
            processed = offset + 1;
        }
        self.cursor = (self.cursor + processed) % len;
        stats.suppressed_errors = report_risk_failures(&mut self.error_log, failures, now_ms);
        stats
    }
}

/// Logs one aggregated warning per error class per interval and returns the
/// number of contract failures suppressed on this tick.
fn report_risk_failures(
    error_log: &mut BTreeMap<String, (u64, u64)>,
    failures: BTreeMap<String, u64>,
    now_ms: u64,
) -> u64 {
    if failures.is_empty() {
        error_log.clear();
        return 0;
    }
    let mut suppressed_total = 0u64;
    for (message, count) in failures {
        if let Some((last_ms, suppressed)) = error_log.get_mut(&message) {
            if now_ms.saturating_sub(*last_ms) < ERROR_LOG_INTERVAL_MS {
                *suppressed = suppressed.saturating_add(count);
                suppressed_total = suppressed_total.saturating_add(count);
                tracing::debug!(
                    contracts = count,
                    %message,
                    total_suppressed = *suppressed,
                    "risk tick failed (throttled)"
                );
                continue;
            }
            let previously_suppressed = *suppressed;
            *last_ms = now_ms;
            *suppressed = 0;
            tracing::warn!(
                contracts = count,
                %message,
                suppressed = previously_suppressed,
                "risk tick failed"
            );
        } else {
            if error_log.len() >= ERROR_LOG_CLASSES {
                error_log.clear();
            }
            error_log.insert(message.clone(), (now_ms, 0));
            tracing::warn!(contracts = count, %message, "risk tick failed");
        }
    }
    suppressed_total
}

/// A missing replicated mark is a retryable worker error; a present zero mark
/// is a valid worthless-contract observation that has no liquidation action.
fn usable_risk_mark(mark: Option<OptionMark>) -> Result<Option<OptionMark>, RiskError> {
    match mark {
        None => Err(RiskError::Config("no replicated mark is available".into())),
        Some(mark) if mark.mark > Fixed::ZERO => Ok(Some(mark)),
        Some(_) => Ok(None),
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

    #[tokio::test]
    async fn risk_sets_deduplicate_and_validate_contracts() {
        let client = OptionLedgerClient::connect_lazy_uri("http://127.0.0.1:1").unwrap();
        let set = RiskWorkerSet::new(
            client.clone(),
            RiskSetConfig {
                contracts: vec![3, 1, 3, 2],
                page_limit: 8,
                max_decisions: 4,
                execution_bps: 0,
            },
        )
        .unwrap();
        assert_eq!(set.contracts(), vec![1, 2, 3]);
        assert_eq!(set.len(), 3);
        assert!(
            RiskWorkerSet::new(
                client.clone(),
                RiskSetConfig {
                    contracts: Vec::new(),
                    page_limit: 8,
                    max_decisions: 4,
                    execution_bps: 0,
                },
            )
            .is_err()
        );
        assert!(
            RiskWorkerSet::new(
                client.clone(),
                RiskSetConfig {
                    contracts: vec![0],
                    page_limit: 8,
                    max_decisions: 4,
                    execution_bps: 0,
                },
            )
            .is_err()
        );
        assert!(
            RiskWorkerSet::new(
                client,
                RiskSetConfig {
                    contracts: vec![1],
                    page_limit: 8,
                    max_decisions: 0,
                    execution_bps: 0,
                },
            )
            .is_err()
        );
    }

    #[test]
    fn risk_set_stats_aggregate_contract_rows() {
        let mut set = RiskSetStats::default();
        set.add(&RiskStats {
            scanned: 3,
            shorts: 2,
            liquidatable: 1,
            liquidated: 1,
            cancelled: 0,
            skipped: 1,
            failures: 0,
        });
        set.add(&RiskStats {
            scanned: 1,
            shorts: 1,
            liquidatable: 0,
            liquidated: 0,
            cancelled: 1,
            skipped: 1,
            failures: 2,
        });
        assert_eq!(set.scanned, 4);
        assert_eq!(set.shorts, 3);
        assert_eq!(set.liquidatable, 1);
        assert_eq!(set.liquidated, 1);
        assert_eq!(set.cancelled, 1);
        assert_eq!(set.skipped, 2);
        assert_eq!(set.failures, 2);
    }

    #[test]
    fn risk_set_error_warnings_are_throttled_per_class() {
        let mut error_log = BTreeMap::new();
        let missing = BTreeMap::from([("no replicated mark is available".to_string(), 3u64)]);
        assert_eq!(
            0,
            report_risk_failures(&mut error_log, missing.clone(), 1_000)
        );
        assert_eq!(
            3,
            report_risk_failures(&mut error_log, missing.clone(), 2_000)
        );
        assert_eq!(
            3,
            report_risk_failures(&mut error_log, missing.clone(), 3_000)
        );
        // A different error class logs immediately instead of being hidden
        // behind the missing-mark throttle.
        let other = BTreeMap::from([("risk ledger: unavailable".to_string(), 1u64)]);
        assert_eq!(0, report_risk_failures(&mut error_log, other, 3_100));
        assert_eq!(
            0,
            report_risk_failures(
                &mut error_log,
                missing.clone(),
                1_000 + ERROR_LOG_INTERVAL_MS
            )
        );
        // A clean tick clears the state so a later failure warns immediately again.
        assert_eq!(
            0,
            report_risk_failures(
                &mut error_log,
                BTreeMap::new(),
                2_000 + ERROR_LOG_INTERVAL_MS
            )
        );
        assert_eq!(
            0,
            report_risk_failures(&mut error_log, missing, 2_100 + ERROR_LOG_INTERVAL_MS)
        );
    }

    #[test]
    fn zero_risk_marks_are_skipped_while_missing_marks_retry() {
        let mark = |value: Fixed| OptionMark {
            contract: 1,
            mark: value,
            iv: Fixed::ZERO,
            stress_im_per_contract: Fixed::ZERO,
            stress_mm_per_contract: Fixed::ZERO,
        };
        assert!(matches!(
            usable_risk_mark(None),
            Err(RiskError::Config(message)) if message == "no replicated mark is available"
        ));
        assert_eq!(usable_risk_mark(Some(mark(Fixed::ZERO))).unwrap(), None);
        assert_eq!(
            usable_risk_mark(Some(mark(-Fixed::from_units(1)))).unwrap(),
            None
        );
        assert_eq!(
            usable_risk_mark(Some(mark(Fixed::from_units(1)))).unwrap(),
            Some(mark(Fixed::from_units(1)))
        );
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
