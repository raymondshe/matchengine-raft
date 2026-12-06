//! Declarative instrument bootstrap for managed perp-ledger cells.
//!
//! The control plane renders one JSON document per cell and mounts it into the
//! StatefulSet. Each voter waits until it is the Raft leader, then submits the
//! missing `ConfigureInstrument` commands. The operation is idempotent: an
//! instrument that already exists is treated as configured.

use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use serde::Deserialize;
use serde::Serialize;
use tracing::info;
use tracing::warn;

use crate::PerpCommand;
use crate::PerpOutcome;
use crate::PerpRaft;
use crate::types::FundingNotional;
use crate::types::InstrumentSpec;
use crate::types::MarginTier;
use crate::types::PerpErrorCode;
use crate::types::asset_id;
use matchengine_raft::order_book::Fixed;
use openraft::async_runtime::WatchReceiver;
use openraft::error::ClientWriteError;
use openraft::error::RaftError;

/// One instrument rendered into the perp-ledger bootstrap ConfigMap.
///
/// The field names are the JSON contract shared with the Kubernetes control
/// plane; keep them camelCase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapInstrument {
    pub instrument: u32,
    pub target: u64,
    pub symbol_id: u32,
    pub base: String,
    pub quote: String,
    pub price_tick: String,
    pub qty_step: String,
    #[serde(default = "default_max_leverage")]
    pub max_leverage: u32,
    #[serde(default = "default_zero")]
    pub maker_fee: String,
    #[serde(default = "default_zero")]
    pub taker_fee: String,
    #[serde(default = "default_max_position")]
    pub max_position: String,
    #[serde(default = "default_max_order")]
    pub max_order: String,
    #[serde(default = "default_maintenance_margin")]
    pub maintenance_margin: String,
    #[serde(default = "default_price_band_bps")]
    pub price_band_bps: u32,
    #[serde(default = "default_insurance_pool")]
    pub insurance_pool: u32,
    #[serde(default = "default_funding_interval_ms")]
    pub funding_interval_ms: u64,
    #[serde(default = "default_funding_rate_cap")]
    pub funding_rate_cap: String,
    #[serde(default = "default_zero")]
    pub interest_rate: String,
    #[serde(default = "default_zero")]
    pub liquidation_fee_rate: String,
    #[serde(default = "default_max_mark_age_ms")]
    pub max_mark_age_ms: u64,
    #[serde(default = "default_max_mark_deviation_bps")]
    pub max_mark_deviation_bps: u32,
}

impl BootstrapInstrument {
    /// Convert the control-plane contract into the replicated instrument spec.
    pub fn spec(&self) -> Result<InstrumentSpec> {
        if self.instrument == 0 {
            anyhow::bail!("instrument must be non-zero");
        }
        if self.base.trim().is_empty() || self.quote.trim().is_empty() {
            anyhow::bail!("base and quote asset codes are required");
        }
        let price_tick = parse_fixed("priceTick", &self.price_tick)?;
        let qty_step = parse_fixed("qtyStep", &self.qty_step)?;
        if price_tick <= Fixed::ZERO || qty_step <= Fixed::ZERO {
            anyhow::bail!("priceTick and qtyStep must be positive");
        }
        if self.max_leverage == 0 {
            anyhow::bail!("maxLeverage must be non-zero");
        }
        let maintenance_margin = parse_fixed("maintenanceMargin", &self.maintenance_margin)?;
        if maintenance_margin < Fixed::ZERO || maintenance_margin >= Fixed::from_units(1) {
            anyhow::bail!("maintenanceMargin must be in [0, 1)");
        }
        let max_position = parse_fixed("maxPosition", &self.max_position)?;
        let max_order = parse_fixed("maxOrder", &self.max_order)?;
        if max_position <= Fixed::ZERO || max_order <= Fixed::ZERO {
            anyhow::bail!("maxPosition and maxOrder must be positive");
        }
        let quote_asset = asset_id(&self.quote);
        Ok(InstrumentSpec {
            instrument_id: self.instrument,
            target: self.target,
            symbol_id: self.symbol_id,
            base_asset: asset_id(&self.base),
            quote_asset,
            settlement_asset: quote_asset,
            price_tick,
            qty_step,
            max_leverage: self.max_leverage,
            margin_tiers: vec![MarginTier {
                max_notional: Fixed::from_units(1_000_000_000),
                max_leverage: self.max_leverage,
                maintenance_margin_rate: maintenance_margin,
            }],
            funding_interval_ms: self.funding_interval_ms,
            funding_notional: FundingNotional::Mark,
            funding_rate_cap: parse_fixed("fundingRateCap", &self.funding_rate_cap)?,
            interest_rate: parse_fixed("interestRate", &self.interest_rate)?,
            liquidation_fee_rate: parse_fixed("liquidationFeeRate", &self.liquidation_fee_rate)?,
            maker_fee_rate: parse_fixed("makerFee", &self.maker_fee)?,
            taker_fee_rate: parse_fixed("takerFee", &self.taker_fee)?,
            max_position,
            max_order,
            price_band_bps: self.price_band_bps,
            insurance_pool: self.insurance_pool,
            max_mark_age_ms: self.max_mark_age_ms,
            max_mark_deviation_bps: self.max_mark_deviation_bps,
        })
    }
}

/// Load the instrument list rendered by the control plane.
pub fn load(path: &Path) -> Result<Vec<BootstrapInstrument>> {
    let raw = std::fs::read(path)
        .with_context(|| format!("read bootstrap instruments {}", path.display()))?;
    serde_json::from_slice::<Vec<BootstrapInstrument>>(&raw)
        .with_context(|| format!("parse bootstrap instruments {}", path.display()))
}

fn parse_fixed(field: &str, value: &str) -> Result<Fixed> {
    value
        .parse::<Fixed>()
        .with_context(|| format!("invalid {field} {value:?} (expected a decimal)"))
}

/// Configure the declared instruments on the current leader.
///
/// Every voter receives the same bootstrap document, but only the leader can
/// write. Business rejections other than `InstrumentExists` are logged and
/// retried; a leadership change simply loops until this node leads again.
pub async fn apply(raft: PerpRaft, node_id: u64, specs: Vec<InstrumentSpec>) {
    let mut pending: std::collections::BTreeSet<u32> =
        specs.iter().map(|spec| spec.instrument_id).collect();
    loop {
        let leader = raft.metrics().borrow_watched().current_leader;
        if leader == Some(node_id) {
            for spec in &specs {
                if !pending.contains(&spec.instrument_id) {
                    continue;
                }
                match raft
                    .client_write(PerpCommand::ConfigureInstrument { spec: spec.clone() })
                    .await
                {
                    Ok(response) => match response.data.outcome {
                        PerpOutcome::Configured { instrument } => {
                            pending.remove(&instrument);
                            info!(instrument, "perp instrument configured from bootstrap");
                        }
                        PerpOutcome::Rejected {
                            code: PerpErrorCode::InstrumentExists,
                        } => {
                            pending.remove(&spec.instrument_id);
                            info!(
                                instrument = spec.instrument_id,
                                "perp instrument already configured"
                            );
                        }
                        PerpOutcome::Rejected { code } => {
                            warn!(
                                instrument = spec.instrument_id,
                                code = code.as_str(),
                                "perp instrument bootstrap rejected; retrying"
                            );
                        }
                        outcome => {
                            warn!(
                                instrument = spec.instrument_id,
                                ?outcome,
                                "unexpected perp instrument bootstrap response; retrying"
                            );
                        }
                    },
                    Err(RaftError::APIError(ClientWriteError::ForwardToLeader(_)))
                    | Err(RaftError::APIError(ClientWriteError::LogEntryDiscarded(_))) => break,
                    Err(error) => {
                        warn!(
                            instrument = spec.instrument_id,
                            %error,
                            "perp instrument bootstrap write failed; retrying"
                        );
                    }
                }
            }
            if pending.is_empty() {
                info!("perp instrument bootstrap complete");
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

fn default_max_leverage() -> u32 {
    20
}

fn default_zero() -> String {
    "0".to_string()
}

fn default_max_position() -> String {
    "1000000".to_string()
}

fn default_max_order() -> String {
    "100000".to_string()
}

fn default_maintenance_margin() -> String {
    "0.01".to_string()
}

fn default_price_band_bps() -> u32 {
    500
}

fn default_insurance_pool() -> u32 {
    1
}

fn default_funding_interval_ms() -> u64 {
    8 * 60 * 60 * 1000
}

fn default_funding_rate_cap() -> String {
    "0.01".to_string()
}

fn default_max_mark_age_ms() -> u64 {
    5_000
}

fn default_max_mark_deviation_bps() -> u32 {
    500
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> BootstrapInstrument {
        BootstrapInstrument {
            instrument: 1,
            target: 1,
            symbol_id: 9,
            base: "BTC".to_string(),
            quote: "USDT".to_string(),
            price_tick: "0.01".to_string(),
            qty_step: "0.0001".to_string(),
            max_leverage: 20,
            maker_fee: "0".to_string(),
            taker_fee: "0.0004".to_string(),
            max_position: "100".to_string(),
            max_order: "10".to_string(),
            maintenance_margin: "0.01".to_string(),
            price_band_bps: 500,
            insurance_pool: 1,
            funding_interval_ms: 28_800_000,
            funding_rate_cap: "0.01".to_string(),
            interest_rate: "0".to_string(),
            liquidation_fee_rate: "0".to_string(),
            max_mark_age_ms: 5_000,
            max_mark_deviation_bps: 500,
        }
    }

    #[test]
    fn spec_uses_the_declared_assets_and_precision() {
        let spec = sample().spec().unwrap();
        assert_eq!(spec.instrument_id, 1);
        assert_eq!(spec.symbol_id, 9);
        assert_eq!(spec.base_asset, asset_id("BTC"));
        assert_eq!(spec.quote_asset, asset_id("USDT"));
        assert_eq!(spec.price_tick.to_string(), "0.01");
        assert_eq!(spec.taker_fee_rate.to_string(), "0.0004");
        assert_eq!(spec.margin_tiers[0].max_leverage, 20);
    }

    #[test]
    fn json_defaults_match_the_cli_defaults() {
        let raw = r#"{
            "instrument": 2,
            "target": 2,
            "symbolId": 10,
            "base": "ETH",
            "quote": "USDT",
            "priceTick": "0.01",
            "qtyStep": "0.001"
        }"#;
        let parsed: BootstrapInstrument = serde_json::from_str(raw).unwrap();
        let spec = parsed.spec().unwrap();
        assert_eq!(spec.max_leverage, 20);
        assert_eq!(spec.maker_fee_rate, Fixed::ZERO);
        assert_eq!(spec.max_position, Fixed::from_units(1_000_000));
        assert_eq!(spec.max_order, Fixed::from_units(100_000));
        assert_eq!(
            spec.margin_tiers[0].maintenance_margin_rate,
            Fixed::from_units(1) / Fixed::from_units(100)
        );
        assert_eq!(spec.price_band_bps, 500);
        assert_eq!(spec.funding_interval_ms, 28_800_000);
    }

    #[test]
    fn invalid_values_are_rejected() {
        let mut instrument = sample();
        instrument.price_tick = "0".to_string();
        assert!(instrument.spec().is_err());
        let mut instrument = sample();
        instrument.maintenance_margin = "1".to_string();
        assert!(instrument.spec().is_err());
        let mut instrument = sample();
        instrument.base.clear();
        assert!(instrument.spec().is_err());
    }
}
