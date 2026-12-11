//! Declarative contract bootstrap for managed options-ledger cells.
//!
//! The control plane renders one JSON document per cell and mounts it into the
//! StatefulSet. Each voter waits until it is the Raft leader, then submits the
//! missing `ConfigureContract` commands. The operation is idempotent: a
//! contract that already exists is treated as configured.

use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use serde::Deserialize;
use serde::Serialize;
use tracing::info;
use tracing::warn;

use crate::OptionCommand;
use crate::OptionOutcome;
use crate::OptionRaft;
use crate::types::ExerciseStyle;
use crate::types::OptionContractSpec;
use crate::types::OptionErrorCode;
use crate::types::OptionRight;
use crate::types::OptionRiskPolicy;
use crate::types::SettlementStyle;
use crate::types::asset_id;
use matchengine_raft::order_book::Fixed;
use openraft::async_runtime::WatchReceiver;
use openraft::error::ClientWriteError;
use openraft::error::RaftError;

/// One contract rendered into the options-ledger bootstrap ConfigMap.
///
/// The field names are the JSON contract shared with the Kubernetes control
/// plane; keep them camelCase. `QQQ/USD` (100 shares per contract) is the V1
/// reference shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapContract {
    pub contract: u32,
    pub target: u64,
    pub symbol_id: u32,
    pub underlying: String,
    pub quote: String,
    #[serde(default = "default_contract_multiplier")]
    pub contract_multiplier: String,
    pub strike: String,
    pub right: OptionRight,
    #[serde(default)]
    pub exercise_style: ExerciseStyle,
    #[serde(default)]
    pub settlement_style: SettlementStyle,
    pub expiry_ts: u64,
    pub last_trade_ts: u64,
    pub settlement_ts: u64,
    /// Session open; `0` means trade immediately after bootstrap.
    #[serde(default)]
    pub open_ts: u64,
    pub price_tick: String,
    pub qty_step: String,
    #[serde(default = "default_min_order")]
    pub min_order: String,
    #[serde(default = "default_max_order")]
    pub max_order: String,
    #[serde(default = "default_max_position")]
    pub max_position: String,
    #[serde(default = "default_max_order")]
    pub max_exercise: String,
    #[serde(default = "default_max_leverage")]
    pub max_leverage: u32,
    #[serde(default = "default_zero")]
    pub maker_fee: String,
    #[serde(default = "default_zero")]
    pub taker_fee: String,
    #[serde(default = "default_zero")]
    pub exercise_fee: String,
    #[serde(default = "default_zero")]
    pub settlement_fee: String,
    #[serde(default = "default_price_band_bps")]
    pub price_band_bps: u32,
    #[serde(default = "default_insurance_pool")]
    pub insurance_pool: u32,
}

impl BootstrapContract {
    /// Convert the control-plane contract into the replicated contract spec.
    pub fn spec(&self) -> Result<OptionContractSpec> {
        self.spec_at(now_ms())
    }

    /// Convert with an explicit clock. A future `openTs` starts `Listed`;
    /// the expiry worker promotes it at the session open.
    pub fn spec_at(&self, now_ms: u64) -> Result<OptionContractSpec> {
        if self.contract == 0 {
            anyhow::bail!("contract must be non-zero");
        }
        if self.underlying.trim().is_empty() || self.quote.trim().is_empty() {
            anyhow::bail!("underlying and quote asset codes are required");
        }
        let price_tick = parse_fixed("priceTick", &self.price_tick)?;
        let qty_step = parse_fixed("qtyStep", &self.qty_step)?;
        let contract_multiplier = parse_fixed("contractMultiplier", &self.contract_multiplier)?;
        let strike = parse_fixed("strike", &self.strike)?;
        if price_tick <= Fixed::ZERO || qty_step <= Fixed::ZERO {
            anyhow::bail!("priceTick and qtyStep must be positive");
        }
        if contract_multiplier <= Fixed::ZERO || strike <= Fixed::ZERO {
            anyhow::bail!("contractMultiplier and strike must be positive");
        }
        if self.max_leverage == 0 {
            anyhow::bail!("maxLeverage must be non-zero");
        }
        let max_position = parse_fixed("maxPosition", &self.max_position)?;
        let max_order = parse_fixed("maxOrder", &self.max_order)?;
        if max_position <= Fixed::ZERO || max_order <= Fixed::ZERO {
            anyhow::bail!("maxPosition and maxOrder must be positive");
        }
        if max_order > max_position {
            anyhow::bail!("maxOrder must not exceed maxPosition");
        }
        if self.expiry_ts == 0
            || self.last_trade_ts == 0
            || self.settlement_ts == 0
            || self.last_trade_ts > self.expiry_ts
            || self.expiry_ts > self.settlement_ts
        {
            anyhow::bail!("timestamps must satisfy lastTradeTs <= expiryTs <= settlementTs");
        }
        let quote_asset = asset_id(&self.quote);
        Ok(OptionContractSpec {
            contract_id: self.contract,
            target: self.target,
            symbol_id: self.symbol_id,
            underlying_id: asset_id(&self.underlying),
            contract_multiplier,
            // The premium and the settlement value are both cash in the quote
            // asset; spot balances live in the spot ledger.
            quote_asset,
            settlement_asset: quote_asset,
            premium_asset: quote_asset,
            expiry_ts: self.expiry_ts,
            last_trade_ts: self.last_trade_ts,
            settlement_ts: self.settlement_ts,
            strike,
            right: self.right,
            exercise_style: self.exercise_style,
            settlement_style: self.settlement_style,
            price_tick,
            qty_step,
            min_order: parse_fixed("minOrder", &self.min_order)?,
            max_order,
            max_position,
            max_exercise: parse_fixed("maxExercise", &self.max_exercise)?,
            status: if self.open_ts > 0 && now_ms < self.open_ts {
                crate::types::ContractStatus::Listed
            } else {
                crate::types::ContractStatus::Trading
            },
            auto_exercise: true,
            price_band_bps: self.price_band_bps,
            max_leverage: self.max_leverage,
            margin_tiers: Vec::new(),
            maker_fee_rate: parse_fixed("makerFee", &self.maker_fee)?,
            taker_fee_rate: parse_fixed("takerFee", &self.taker_fee)?,
            exercise_fee_rate: parse_fixed("exerciseFee", &self.exercise_fee)?,
            settlement_fee_rate: parse_fixed("settlementFee", &self.settlement_fee)?,
            insurance_pool: self.insurance_pool,
        })
    }
}

/// Load the contract list rendered by the control plane.
pub fn load(path: &Path) -> Result<Vec<BootstrapContract>> {
    let raw = std::fs::read(path)
        .with_context(|| format!("read bootstrap contracts {}", path.display()))?;
    serde_json::from_slice::<Vec<BootstrapContract>>(&raw)
        .with_context(|| format!("parse bootstrap contracts {}", path.display()))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn parse_fixed(field: &str, value: &str) -> Result<Fixed> {
    value
        .parse::<Fixed>()
        .with_context(|| format!("invalid {field} {value:?} (expected a decimal)"))
}

/// Configure the declared contracts on the current leader.
///
/// Every voter receives the same bootstrap document, but only the leader can
/// write. Business rejections other than `ContractExists` are logged and
/// retried; a leadership change simply loops until this node leads again.
pub async fn apply(raft: OptionRaft, node_id: u64, specs: Vec<OptionContractSpec>) {
    let mut pending: std::collections::BTreeSet<u32> =
        specs.iter().map(|spec| spec.contract_id).collect();
    loop {
        let leader = raft.metrics().borrow_watched().current_leader;
        if leader == Some(node_id) {
            for spec in &specs {
                if !pending.contains(&spec.contract_id) {
                    continue;
                }
                match raft
                    .client_write(OptionCommand::ConfigureContract { spec: spec.clone() })
                    .await
                {
                    Ok(response) => match response.data.outcome {
                        OptionOutcome::Configured { contract } => {
                            pending.remove(&contract);
                            info!(contract, "option contract configured from bootstrap");
                        }
                        OptionOutcome::Rejected {
                            code: OptionErrorCode::ContractExists,
                        } => {
                            pending.remove(&spec.contract_id);
                            info!(
                                contract = spec.contract_id,
                                "option contract already configured"
                            );
                        }
                        OptionOutcome::Rejected { code } => {
                            warn!(
                                contract = spec.contract_id,
                                code = code.as_str(),
                                "option contract bootstrap rejected; retrying"
                            );
                        }
                        outcome => {
                            warn!(
                                contract = spec.contract_id,
                                ?outcome,
                                "unexpected option contract bootstrap response; retrying"
                            );
                        }
                    },
                    Err(RaftError::APIError(ClientWriteError::ForwardToLeader(_)))
                    | Err(RaftError::APIError(ClientWriteError::LogEntryDiscarded(_))) => break,
                    Err(error) => {
                        warn!(
                            contract = spec.contract_id,
                            %error,
                            "option contract bootstrap write failed; retrying"
                        );
                    }
                }
            }
            if pending.is_empty() {
                info!("option contract bootstrap complete");
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Watch the mounted bootstrap files and reconcile them without a restart.
///
/// The ConfigMap is not part of the StatefulSet pod template, so the kubelet
/// updates the mounted file in place. On every file change the leader submits
/// only the missing contracts (in `OptionCommand::Batch` groups of 128) and a
/// changed risk policy, then waits for the next change. Contracts are never
/// deleted when they disappear from the file; retirement is an operator
/// projection concern (#56/D2).
pub async fn watch(
    raft: OptionRaft,
    node_id: u64,
    state_machine: crate::OptionStateMachine,
    contracts_path: Option<PathBuf>,
    risk_policy_path: Option<PathBuf>,
) {
    let mut contracts_hash = None;
    let mut risk_hash = None;
    loop {
        let contracts_changed = contracts_path
            .as_deref()
            .is_some_and(|path| file_changed(path, &mut contracts_hash));
        let risk_changed = risk_policy_path
            .as_deref()
            .is_some_and(|path| file_changed(path, &mut risk_hash));
        if contracts_changed || risk_changed {
            if raft.metrics().borrow_watched().current_leader == Some(node_id) {
                if contracts_changed && let Some(path) = &contracts_path {
                    reconcile_contracts(&raft, &state_machine, path).await;
                }
                if risk_changed && let Some(path) = &risk_policy_path {
                    reconcile_risk_policy(&raft, &state_machine, path).await;
                }
            } else {
                // A follower will reconcile when it becomes the leader; keep
                // the change visible by clearing the observed hash.
                if contracts_changed {
                    contracts_hash = None;
                }
                if risk_changed {
                    risk_hash = None;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(5_000)).await;
    }
}

fn file_changed(path: &Path, observed: &mut Option<u64>) -> bool {
    match std::fs::read(path) {
        Ok(bytes) => {
            let hash = u64::from_le_bytes(
                blake3::hash(&bytes).as_bytes()[..8]
                    .try_into()
                    .expect("8-byte hash prefix"),
            );
            if *observed == Some(hash) {
                false
            } else {
                *observed = Some(hash);
                true
            }
        }
        Err(error) => {
            warn!(path = %path.display(), %error, "cannot read bootstrap file");
            false
        }
    }
}

async fn reconcile_contracts(
    raft: &OptionRaft,
    state_machine: &crate::OptionStateMachine,
    path: &Path,
) -> usize {
    let contracts = match load(path) {
        Ok(contracts) => contracts,
        Err(error) => {
            warn!(path = %path.display(), %error, "cannot load bootstrap contracts");
            return 1;
        }
    };
    let now = now_ms();
    let mut missing = Vec::new();
    for contract in &contracts {
        let spec = match contract.spec_at(now) {
            Ok(spec) => spec,
            Err(error) => {
                warn!(
                    contract = contract.contract,
                    %error,
                    "invalid bootstrap contract"
                );
                continue;
            }
        };
        match state_machine.contract_view(spec.contract_id).await {
            None => missing.push(spec),
            Some(existing) if same_terms(&existing, &spec) => {}
            Some(_) => warn!(
                contract = spec.contract_id,
                "bootstrap contract changed; immutable terms are not overwritten"
            ),
        }
    }
    if missing.is_empty() {
        return 0;
    }
    let total = missing.len();
    for chunk in missing.chunks(128) {
        let commands = chunk
            .iter()
            .cloned()
            .map(|spec| OptionCommand::ConfigureContract { spec })
            .collect::<Vec<_>>();
        let count = commands.len();
        match raft.client_write(OptionCommand::Batch { commands }).await {
            Ok(response) => match response.data.outcome {
                OptionOutcome::Batch { applied } => info!(
                    applied,
                    requested = count,
                    "option contract bootstrap batch applied"
                ),
                outcome => warn!(
                    ?outcome,
                    "unexpected option contract bootstrap batch response"
                ),
            },
            Err(error) => {
                warn!(%error, "option contract bootstrap batch failed; retrying next change")
            }
        }
    }
    let mut configured_now = 0usize;
    for contract in &contracts {
        if let Ok(spec) = contract.spec_at(now)
            && state_machine
                .contract_view(spec.contract_id)
                .await
                .is_some()
        {
            configured_now += 1;
        }
    }
    info!(
        configured = configured_now,
        total = contracts.len(),
        missing = total,
        "option contract bootstrap reconcile"
    );
    contracts.len().saturating_sub(configured_now)
}

async fn reconcile_risk_policy(
    raft: &OptionRaft,
    state_machine: &crate::OptionStateMachine,
    path: &Path,
) -> bool {
    let policy = match load_risk_policy(path) {
        Ok(policy) => policy,
        Err(error) => {
            warn!(path = %path.display(), %error, "cannot load bootstrap risk policy");
            return false;
        }
    };
    if state_machine
        .risk_policy_view(policy.underlying_id)
        .await
        .as_ref()
        == Some(&policy)
    {
        return true;
    }
    match raft
        .client_write(OptionCommand::SetRiskPolicy {
            policy: policy.clone(),
        })
        .await
    {
        Ok(response) => match response.data.outcome {
            OptionOutcome::RiskPolicy { underlying, epoch } => {
                info!(
                    underlying,
                    epoch, "option risk policy hot-reloaded from bootstrap"
                );
                true
            }
            OptionOutcome::Rejected { code } => {
                warn!(
                    code = code.as_str(),
                    "option risk policy hot reload rejected"
                );
                false
            }
            outcome => {
                warn!(?outcome, "unexpected option risk policy reload response");
                false
            }
        },
        Err(error) => {
            warn!(%error, "option risk policy hot reload failed");
            false
        }
    }
}

/// Compares a configured spec with the desired file spec while ignoring the
/// lifecycle `status`: the expiry worker owns Listed→Trading promotion.
fn same_terms(existing: &OptionContractSpec, desired: &OptionContractSpec) -> bool {
    let mut desired = desired.clone();
    desired.status = existing.status;
    existing == &desired
}

/// Control-plane risk policy document. The control plane writes asset codes and
/// decimal strings; the ledger converts them to the numeric `OptionRiskPolicy`
/// shape after startup.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapRiskPolicy {
    pub underlying: String,
    #[serde(default = "default_option_standard_leverage")]
    pub max_leverage_standard: u32,
    #[serde(default = "default_option_mm_leverage")]
    pub max_leverage_market_maker: u32,
    #[serde(default = "default_option_im_floor")]
    pub im_floor_rate: String,
    #[serde(default = "default_option_mm_floor")]
    pub mm_floor_rate: String,
    #[serde(default = "default_one")]
    pub im_buffer: String,
    #[serde(default = "default_one")]
    pub mm_buffer: String,
    #[serde(default = "default_zero")]
    pub max_short_notional_per_account: String,
    #[serde(default = "default_zero")]
    pub max_short_contracts_per_contract: String,
    #[serde(default = "default_zero")]
    pub max_open_interest_per_contract: String,
    #[serde(default = "default_option_close_only_health")]
    pub close_only_health: String,
    #[serde(default = "default_option_liquidation_health")]
    pub liquidation_health: String,
    #[serde(default = "default_zero")]
    pub liquidation_penalty: String,
    #[serde(default = "default_option_risk_age_ms")]
    pub max_risk_age_ms: u64,
}

impl BootstrapRiskPolicy {
    pub fn policy(&self) -> Result<OptionRiskPolicy> {
        if self.underlying.trim().is_empty() {
            anyhow::bail!("underlying is required");
        }
        let policy = OptionRiskPolicy {
            underlying_id: asset_id(&self.underlying),
            max_leverage_standard: self.max_leverage_standard,
            max_leverage_market_maker: self.max_leverage_market_maker,
            im_floor_rate: parse_fixed("imFloorRate", &self.im_floor_rate)?,
            mm_floor_rate: parse_fixed("mmFloorRate", &self.mm_floor_rate)?,
            im_buffer: parse_fixed("imBuffer", &self.im_buffer)?,
            mm_buffer: parse_fixed("mmBuffer", &self.mm_buffer)?,
            max_short_notional_per_account: parse_fixed(
                "maxShortNotionalPerAccount",
                &self.max_short_notional_per_account,
            )?,
            max_short_contracts_per_contract: parse_fixed(
                "maxShortContractsPerContract",
                &self.max_short_contracts_per_contract,
            )?,
            max_open_interest_per_contract: parse_fixed(
                "maxOpenInterestPerContract",
                &self.max_open_interest_per_contract,
            )?,
            close_only_health: parse_fixed("closeOnlyHealth", &self.close_only_health)?,
            liquidation_health: parse_fixed("liquidationHealth", &self.liquidation_health)?,
            liquidation_penalty: parse_fixed("liquidationPenalty", &self.liquidation_penalty)?,
            max_risk_age_ms: self.max_risk_age_ms,
        };
        policy
            .validate()
            .map_err(|error| anyhow::anyhow!("invalid risk policy: {}", error.as_str()))?;
        Ok(policy)
    }
}

pub fn load_risk_policy(path: &Path) -> Result<OptionRiskPolicy> {
    let raw = std::fs::read(path)
        .with_context(|| format!("read bootstrap risk policy {}", path.display()))?;
    let policy: BootstrapRiskPolicy = serde_json::from_slice(&raw)
        .with_context(|| format!("parse bootstrap risk policy {}", path.display()))?;
    policy.policy()
}

/// Configure the declared risk policy on the current leader. A leadership
/// change loops until this node leads again; a rejection is retried.
pub async fn apply_risk_policy(raft: OptionRaft, node_id: u64, policy: OptionRiskPolicy) {
    loop {
        if raft.metrics().borrow_watched().current_leader == Some(node_id) {
            match raft
                .client_write(OptionCommand::SetRiskPolicy {
                    policy: policy.clone(),
                })
                .await
            {
                Ok(response) => match response.data.outcome {
                    OptionOutcome::RiskPolicy { underlying, epoch } => {
                        info!(
                            underlying,
                            epoch, "option risk policy configured from bootstrap"
                        );
                        return;
                    }
                    OptionOutcome::Rejected { code } => {
                        warn!(
                            code = code.as_str(),
                            "option risk policy bootstrap rejected; retrying"
                        );
                    }
                    outcome => {
                        warn!(
                            ?outcome,
                            "unexpected option risk policy bootstrap response; retrying"
                        );
                    }
                },
                Err(RaftError::APIError(ClientWriteError::ForwardToLeader(_)))
                | Err(RaftError::APIError(ClientWriteError::LogEntryDiscarded(_))) => {}
                Err(error) => {
                    warn!(%error, "option risk policy bootstrap write failed; retrying");
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

fn default_option_standard_leverage() -> u32 {
    5
}
fn default_option_mm_leverage() -> u32 {
    8
}
fn default_option_im_floor() -> String {
    "0.05".to_string()
}
fn default_option_mm_floor() -> String {
    "0.03".to_string()
}
fn default_option_close_only_health() -> String {
    "1.25".to_string()
}
fn default_option_liquidation_health() -> String {
    "1.00".to_string()
}
fn default_option_risk_age_ms() -> u64 {
    5_000
}
fn default_one() -> String {
    "1".to_string()
}

fn default_contract_multiplier() -> String {
    "100".to_string()
}

fn default_zero() -> String {
    "0".to_string()
}

fn default_min_order() -> String {
    "1".to_string()
}

fn default_max_position() -> String {
    "100000".to_string()
}

fn default_max_order() -> String {
    "10000".to_string()
}

fn default_max_leverage() -> u32 {
    5
}

fn default_price_band_bps() -> u32 {
    500
}

fn default_insurance_pool() -> u32 {
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> BootstrapContract {
        BootstrapContract {
            contract: 1,
            target: 1,
            symbol_id: 9,
            underlying: "QQQ".to_string(),
            quote: "USD".to_string(),
            contract_multiplier: "100".to_string(),
            strike: "500".to_string(),
            right: OptionRight::Call,
            exercise_style: ExerciseStyle::European,
            settlement_style: SettlementStyle::Cash,
            expiry_ts: 1_800_000_000_000,
            last_trade_ts: 1_799_999_000_000,
            settlement_ts: 1_800_000_100_000,
            open_ts: 0,
            price_tick: "0.01".to_string(),
            qty_step: "1".to_string(),
            min_order: "1".to_string(),
            max_order: "1000".to_string(),
            max_position: "10000".to_string(),
            max_exercise: "10000".to_string(),
            max_leverage: 5,
            maker_fee: "0".to_string(),
            taker_fee: "0.0004".to_string(),
            exercise_fee: "0".to_string(),
            settlement_fee: "0".to_string(),
            price_band_bps: 500,
            insurance_pool: 1,
        }
    }

    #[test]
    fn spec_uses_the_declared_assets_and_precision() {
        let spec = sample().spec().unwrap();
        assert_eq!(spec.contract_id, 1);
        assert_eq!(spec.symbol_id, 9);
        assert_eq!(spec.underlying_id, asset_id("QQQ"));
        assert_eq!(spec.quote_asset, asset_id("USD"));
        assert_eq!(spec.settlement_asset, asset_id("USD"));
        assert_eq!(spec.contract_multiplier, Fixed::from_units(100));
        assert_eq!(spec.price_tick.to_string(), "0.01");
        assert_eq!(spec.taker_fee_rate.to_string(), "0.0004");
        assert_eq!(spec.max_leverage, 5);
    }

    #[test]
    fn open_ts_starts_listed_and_promotes_with_the_clock() {
        let mut contract = sample();
        contract.open_ts = 1_000;
        assert_eq!(
            contract.spec_at(500).unwrap().status,
            crate::types::ContractStatus::Listed
        );
        assert_eq!(
            contract.spec_at(1_000).unwrap().status,
            crate::types::ContractStatus::Trading
        );
        assert_eq!(
            contract.spec_at(2_000).unwrap().status,
            crate::types::ContractStatus::Trading
        );
    }

    #[test]
    fn json_defaults_match_the_reference_contract() {
        let raw = r#"{
            "contract": 2,
            "target": 2,
            "symbolId": 10,
            "underlying": "QQQ",
            "quote": "USD",
            "strike": "510",
            "right": "Put",
            "expiryTs": 1800000000000,
            "lastTradeTs": 1799999000000,
            "settlementTs": 1800000100000,
            "priceTick": "0.01",
            "qtyStep": "1"
        }"#;
        let parsed: BootstrapContract = serde_json::from_str(raw).unwrap();
        let spec = parsed.spec().unwrap();
        assert_eq!(spec.max_leverage, 5);
        assert_eq!(spec.contract_multiplier, Fixed::from_units(100));
        assert_eq!(spec.maker_fee_rate, Fixed::ZERO);
        assert_eq!(spec.max_position, Fixed::from_units(100_000));
        assert_eq!(spec.max_order, Fixed::from_units(10_000));
        assert_eq!(spec.price_band_bps, 500);
        assert_eq!(spec.right, OptionRight::Put);
    }

    #[test]
    fn same_terms_ignores_lifecycle_status_only() {
        let desired = sample().spec_at(500).unwrap();
        let mut existing = desired.clone();
        existing.status = crate::types::ContractStatus::Trading;
        assert!(same_terms(&existing, &desired));
        let mut changed = desired.clone();
        changed.strike = Fixed::from_units(501);
        assert!(!same_terms(&existing, &changed));
        let mut open_changed = desired.clone();
        open_changed.expiry_ts = open_changed.expiry_ts.saturating_add(1);
        assert!(!same_terms(&existing, &open_changed));
    }

    #[test]
    fn invalid_values_are_rejected() {
        let mut contract = sample();
        contract.price_tick = "0".to_string();
        assert!(contract.spec().is_err());
        let mut contract = sample();
        contract.underlying.clear();
        assert!(contract.spec().is_err());
        let mut contract = sample();
        contract.expiry_ts = contract.last_trade_ts - 1;
        assert!(contract.spec().is_err());
    }
}
