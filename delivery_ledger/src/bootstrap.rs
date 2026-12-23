//! Declarative contract bootstrap for managed delivery-ledger cells.
//!
//! The control plane renders one JSON document per cell and mounts it into the
//! StatefulSet. Each voter waits until it is the Raft leader, then submits the
//! missing `ConfigureContract` commands. The operation is idempotent: an
//! existing contract is treated as configured.

use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use matchengine_raft::order_book::Fixed;
use openraft::async_runtime::WatchReceiver;
use openraft::error::ClientWriteError;
use openraft::error::RaftError;
use serde::Deserialize;
use serde::Serialize;
use tracing::info;
use tracing::warn;

use crate::DeliveryCommand;
use crate::DeliveryOutcome;
use crate::DeliveryRaft;
use crate::types::ContractSpec;
use crate::types::DeliveryContractStatus;
use crate::types::DeliveryContractType;
use crate::types::DeliveryErrorCode;
use crate::types::DeliveryMarginTier;
use crate::types::asset_id;

/// One contract rendered into the delivery-ledger bootstrap ConfigMap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapContract {
    pub contract: u32,
    pub target: u64,
    pub symbol_id: u32,
    pub base: String,
    pub quote: String,
    pub multiplier: String,
    #[serde(default = "default_price_tick")]
    pub price_tick: String,
    #[serde(default = "default_qty_step")]
    pub qty_step: String,
    #[serde(default = "default_min_order")]
    pub min_order: String,
    #[serde(default = "default_max_order")]
    pub max_order: String,
    #[serde(default = "default_max_position")]
    pub max_position: String,
    #[serde(default = "default_max_leverage")]
    pub max_leverage: u32,
    #[serde(default = "default_zero")]
    pub maker_fee: String,
    #[serde(default = "default_taker_fee")]
    pub taker_fee: String,
    #[serde(default)]
    pub settlement_fee: Option<String>,
    #[serde(default = "default_zero")]
    pub liquidation_fee: String,
    #[serde(default = "default_maintenance_margin")]
    pub maintenance_margin: String,
    #[serde(default = "default_maintenance_amount")]
    pub maintenance_amount: String,
    #[serde(default)]
    pub margin_tiers: Vec<BootstrapMarginTier>,
    #[serde(default = "default_price_band_bps")]
    pub price_band_bps: u32,
    #[serde(default = "default_insurance_pool")]
    pub insurance_pool: u32,
    pub expiry_ts: u64,
    #[serde(default)]
    pub last_trade_ts: u64,
    #[serde(default)]
    pub settlement_ts: u64,
    #[serde(default = "default_cutoff_before_expiry_ms")]
    pub cutoff_before_expiry_ms: u64,
    #[serde(default = "default_settlement_window_ms")]
    pub settlement_window_ms: u64,
    #[serde(default = "default_min_settlement_samples")]
    pub min_settlement_samples: u32,
    #[serde(default)]
    pub settlement_sources: Vec<String>,
    #[serde(default)]
    pub delist_after_ms: u64,
    #[serde(default)]
    pub status: DeliveryContractStatus,
    #[serde(default)]
    pub contract_type: DeliveryContractType,
    #[serde(default)]
    pub display_alias: String,
    #[serde(default = "default_max_mark_age_ms")]
    pub max_mark_age_ms: u64,
    #[serde(default = "default_max_mark_deviation_bps")]
    pub max_mark_deviation_bps: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapMarginTier {
    pub max_notional_base: String,
    pub max_leverage: u32,
    pub maintenance_margin_rate: String,
    #[serde(default)]
    pub maintenance_amount_base: String,
}

impl BootstrapContract {
    pub fn spec(&self) -> Result<ContractSpec> {
        if self.contract == 0 {
            anyhow::bail!("contract must be non-zero");
        }
        if self.base.trim().is_empty() || self.quote.trim().is_empty() {
            anyhow::bail!("base and quote asset codes are required");
        }
        let multiplier = parse_fixed("multiplier", &self.multiplier)?;
        let price_tick = parse_fixed("priceTick", &self.price_tick)?;
        let qty_step = parse_fixed("qtyStep", &self.qty_step)?;
        let min_order = parse_fixed("minOrder", &self.min_order)?;
        let max_order = parse_fixed("maxOrder", &self.max_order)?;
        let max_position = parse_fixed("maxPosition", &self.max_position)?;
        if multiplier <= Fixed::ZERO
            || price_tick <= Fixed::ZERO
            || qty_step <= Fixed::ZERO
            || min_order <= Fixed::ZERO
            || max_order <= Fixed::ZERO
            || max_position <= Fixed::ZERO
        {
            anyhow::bail!("multiplier, ticks, step and order/position bounds must be positive");
        }
        if self.max_leverage == 0 {
            anyhow::bail!("maxLeverage must be non-zero");
        }
        let maker_fee = parse_fixed("makerFee", &self.maker_fee)?;
        let taker_fee = parse_fixed("takerFee", &self.taker_fee)?;
        let settlement_fee = match self.settlement_fee.as_deref() {
            Some(value) if !value.trim().is_empty() => parse_fixed("settlementFee", value)?,
            _ => taker_fee,
        };
        let liquidation_fee = parse_fixed("liquidationFee", &self.liquidation_fee)?;
        let tiers = if self.margin_tiers.is_empty() {
            let mmr = parse_fixed("maintenanceMargin", &self.maintenance_margin)?;
            if mmr < Fixed::ZERO || mmr >= Fixed::from_units(1) {
                anyhow::bail!("maintenanceMargin must be in [0, 1)");
            }
            vec![DeliveryMarginTier {
                max_notional_base: Fixed::from_units(1_000_000_000),
                max_leverage: self.max_leverage,
                maintenance_margin_rate: mmr,
                maintenance_amount_base: parse_fixed(
                    "maintenanceAmount",
                    &self.maintenance_amount,
                )?,
            }]
        } else {
            self.margin_tiers
                .iter()
                .map(|tier| {
                    Ok(DeliveryMarginTier {
                        max_notional_base: parse_fixed(
                            "marginTiers.maxNotionalBase",
                            &tier.max_notional_base,
                        )?,
                        max_leverage: tier.max_leverage,
                        maintenance_margin_rate: parse_fixed(
                            "marginTiers.maintenanceMarginRate",
                            &tier.maintenance_margin_rate,
                        )?,
                        maintenance_amount_base: if tier.maintenance_amount_base.trim().is_empty() {
                            Fixed::ZERO
                        } else {
                            parse_fixed(
                                "marginTiers.maintenanceAmountBase",
                                &tier.maintenance_amount_base,
                            )?
                        },
                    })
                })
                .collect::<Result<Vec<_>>>()?
        };
        let last_trade_ts = if self.last_trade_ts == 0 {
            self.expiry_ts
        } else {
            self.last_trade_ts
        };
        let settlement_ts = if self.settlement_ts == 0 {
            self.expiry_ts.saturating_add(5_000)
        } else {
            self.settlement_ts
        };
        let spec = ContractSpec {
            contract_id: self.contract,
            target: self.target,
            symbol_id: self.symbol_id,
            base_asset: asset_id(&self.base),
            quote_asset: asset_id(&self.quote),
            contract_multiplier: multiplier,
            price_tick,
            qty_step,
            min_order,
            max_position,
            max_order,
            max_leverage: self.max_leverage,
            margin_tiers: tiers,
            liquidation_fee_rate: liquidation_fee,
            maker_fee_rate: maker_fee,
            taker_fee_rate: taker_fee,
            settlement_fee_rate: settlement_fee,
            price_band_bps: self.price_band_bps,
            insurance_pool: self.insurance_pool,
            max_mark_age_ms: self.max_mark_age_ms,
            max_mark_deviation_bps: self.max_mark_deviation_bps,
            expiry_ts: self.expiry_ts,
            last_trade_ts,
            settlement_ts,
            cutoff_before_expiry_ms: self.cutoff_before_expiry_ms,
            settlement_window_ms: self.settlement_window_ms,
            min_settlement_samples: self.min_settlement_samples,
            settlement_sources: self.settlement_sources.clone(),
            delist_after_ms: self.delist_after_ms,
            status: self.status,
            contract_type: self.contract_type,
            display_alias: self.display_alias.clone(),
        };
        spec.validate()
            .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        Ok(spec)
    }
}

/// Load the contract list rendered by the control plane.
pub fn load(path: &Path) -> Result<Vec<BootstrapContract>> {
    let raw = std::fs::read(path)
        .with_context(|| format!("read bootstrap contracts {}", path.display()))?;
    decode(&raw).with_context(|| format!("parse bootstrap contracts {}", path.display()))
}

pub fn decode(raw: &[u8]) -> Result<Vec<BootstrapContract>> {
    serde_json::from_slice::<Vec<BootstrapContract>>(raw)
        .with_context(|| "decode bootstrap contracts JSON".to_string())
}

fn parse_fixed(field: &str, value: &str) -> Result<Fixed> {
    value
        .parse::<Fixed>()
        .with_context(|| format!("invalid {field} {value:?} (expected a decimal)"))
}

/// Continuously reconcile the rendered bootstrap contract file with the
/// replicated ledger. The control plane updates the mounted ConfigMap in
/// place for quarterly alias/type rollover and newly listed contracts; this
/// watcher applies only new/changed contracts without restarting voters.
pub async fn sync_file(
    raft: DeliveryRaft,
    node_id: u64,
    path: std::path::PathBuf,
    interval_ms: u64,
) {
    let interval = Duration::from_millis(interval_ms.max(200));
    let mut applied_hash: Option<blake3::Hash> = None;
    loop {
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                warn!(path = %path.display(), %error, "cannot read delivery bootstrap contracts; retrying");
                tokio::time::sleep(interval).await;
                continue;
            }
        };
        let hash = blake3::hash(&bytes);
        if applied_hash.as_ref() == Some(&hash) {
            tokio::time::sleep(interval).await;
            continue;
        }
        let specs = match decode(&bytes) {
            Ok(contracts) => match contracts
                .iter()
                .map(BootstrapContract::spec)
                .collect::<Result<Vec<_>>>()
            {
                Ok(specs) => specs,
                Err(error) => {
                    warn!(path = %path.display(), %error, "invalid delivery bootstrap contract spec; waiting for fix");
                    tokio::time::sleep(interval).await;
                    continue;
                }
            },
            Err(error) => {
                warn!(path = %path.display(), %error, "cannot parse delivery bootstrap contracts; waiting for fix");
                tokio::time::sleep(interval).await;
                continue;
            }
        };
        info!(
            contracts = specs.len(),
            path = %path.display(),
            "syncing delivery contracts from bootstrap file"
        );
        apply(raft.clone(), node_id, specs).await;
        applied_hash = Some(hash);
        tokio::time::sleep(interval).await;
    }
}

/// Configure the declared contracts on the current leader. Existing contract
/// rows are idempotent: matching immutable terms update mutable display
/// metadata (preserving runtime status), while a term mismatch is skipped.
pub async fn apply(raft: DeliveryRaft, node_id: u64, specs: Vec<ContractSpec>) {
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
                    .client_write(DeliveryCommand::ConfigureContract { spec: spec.clone() })
                    .await
                {
                    Ok(response) => match response.data.outcome {
                        DeliveryOutcome::Configured { contract } => {
                            pending.remove(&contract);
                            info!(contract, "delivery contract configured from bootstrap");
                        }
                        DeliveryOutcome::Rejected {
                            code: DeliveryErrorCode::ContractExists,
                        } => {
                            pending.remove(&spec.contract_id);
                            info!(
                                contract = spec.contract_id,
                                "delivery contract already configured"
                            );
                        }
                        DeliveryOutcome::Rejected { code } => {
                            warn!(
                                contract = spec.contract_id,
                                code = code.as_str(),
                                "delivery contract bootstrap rejected; retrying"
                            );
                        }
                        outcome => {
                            warn!(
                                contract = spec.contract_id,
                                ?outcome,
                                "unexpected delivery contract bootstrap response; retrying"
                            );
                        }
                    },
                    Err(RaftError::APIError(ClientWriteError::ForwardToLeader(_)))
                    | Err(RaftError::APIError(ClientWriteError::LogEntryDiscarded(_))) => break,
                    Err(error) => {
                        warn!(
                            contract = spec.contract_id,
                            %error,
                            "delivery contract bootstrap write failed; retrying"
                        );
                    }
                }
            }
            if pending.is_empty() {
                info!("delivery contract bootstrap complete");
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

fn default_price_tick() -> String {
    "0.1".to_string()
}
fn default_qty_step() -> String {
    "1".to_string()
}
fn default_min_order() -> String {
    "1".to_string()
}
fn default_max_order() -> String {
    "1000000".to_string()
}
fn default_max_position() -> String {
    "1000000".to_string()
}
fn default_max_leverage() -> u32 {
    20
}
fn default_zero() -> String {
    "0".to_string()
}
fn default_taker_fee() -> String {
    "0.0005".to_string()
}
fn default_maintenance_margin() -> String {
    "0.005".to_string()
}
fn default_maintenance_amount() -> String {
    "0".to_string()
}
fn default_price_band_bps() -> u32 {
    500
}
fn default_insurance_pool() -> u32 {
    1
}
fn default_cutoff_before_expiry_ms() -> u64 {
    600_000
}
fn default_settlement_window_ms() -> u64 {
    1_800_000
}
fn default_min_settlement_samples() -> u32 {
    1_800
}
fn default_max_mark_age_ms() -> u64 {
    5_000
}
fn default_max_mark_deviation_bps() -> u32 {
    500
}
