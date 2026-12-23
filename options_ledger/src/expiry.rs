//! Options expiry worker.
//!
//! The worker is a phase driver, not a position owner. It advances one contract
//! through the replicated lifecycle:
//!
//! ```text
//! Trading -> CloseOnly (cutoff) -> ExpiryHalt + cancel -> Settling -> Settled
//! ```
//!
//! Settlement enters through the same `SettleExpiryBatch` command as the admin
//! path, so a restart at any phase is idempotent. A settlement price is only
//! proposed after the configured settlement time and only when a fresh source
//! quorum agrees; a missing source never invents a price. The first proposer's
//! price wins in the ledger; another replica adopts the replicated record.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use matchengine_raft::order_book::Fixed;
use serde::Deserialize;
use serde::Serialize;

use crate::client::ClientError;
use crate::client::OptionLedgerClient;
use crate::risk::SourceSample;
use crate::risk::quorum_price;
use crate::types::ContractId;
use crate::types::ContractStatus;
use crate::types::OptionCommand;
use crate::types::OptionContractSpec;
use crate::types::OptionErrorCode;
use crate::types::OptionOutcome;

#[derive(Debug)]
pub enum ExpiryError {
    Ledger(ClientError),
    Source(String),
    Config(String),
}

impl fmt::Display for ExpiryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ledger(error) => write!(f, "expiry ledger: {error}"),
            Self::Source(message) => write!(f, "expiry source: {message}"),
            Self::Config(message) => write!(f, "expiry config: {message}"),
        }
    }
}

impl std::error::Error for ExpiryError {}

impl From<ClientError> for ExpiryError {
    fn from(error: ClientError) -> Self {
        Self::Ledger(error)
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpiryStats {
    pub contract: ContractId,
    pub phase: String,
    pub open_orders_cancelled: u64,
    /// Stale working orders force-expired after the cancel grace elapsed.
    pub open_orders_expired: u64,
    pub positions_settled: u64,
    pub pages_settled: u64,
    pub settlement_price: Option<Fixed>,
    pub done: bool,
}

#[derive(Clone, Debug)]
pub enum SettlementSource {
    Static(Fixed),
    File(std::path::PathBuf),
    Http(String),
}

#[derive(Clone, Debug)]
pub struct ExpiryConfig {
    pub contract: ContractId,
    /// Session open. A `Listed` contract is promoted to `Trading` at this
    /// time; `0` promotes immediately.
    pub open_ts: u64,
    /// Enter close-only this long before `last_trade_ts`.
    pub cutoff_before_last_trade_ms: u64,
    /// Settle only after `settlement_ts` plus this delay.
    pub settlement_delay_ms: u64,
    /// Move `Settled` to `Delisted` after this delay; 0 keeps `Settled`.
    pub delist_after_ms: u64,
    pub max_positions: u32,
    pub min_sources: usize,
    pub quorum_bps: f64,
    pub max_source_age_ms: u64,
    pub page_limit: usize,
    /// Administrative chain close requested by the control plane. The worker
    /// submits the atomic `AdminCloseContract` command instead of the normal
    /// expiry calendar path.
    pub admin_close: bool,
    /// Optional settlement price for the administrative close; empty lets the
    /// ledger use its fresh replicated underlying checkpoint.
    pub admin_close_price: String,
}

impl Default for ExpiryConfig {
    fn default() -> Self {
        Self {
            contract: 1,
            open_ts: 0,
            cutoff_before_last_trade_ms: 300_000,
            settlement_delay_ms: 0,
            delist_after_ms: 0,
            max_positions: 1_000,
            min_sources: 1,
            quorum_bps: 50.0,
            max_source_age_ms: 5_000,
            page_limit: 128,
            admin_close: false,
            admin_close_price: String::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
struct SettlementQuote {
    price: Fixed,
    #[serde(default, alias = "tsMs", alias = "ts_ms")]
    ts_ms: u64,
}

/// Settlement source adapter. Accepts the native `{ "price": "...", "tsMs": 0 }`
/// shape, an object with `close`, an array of Binance-style kline arrays, or an
/// array of objects. The last row wins. This lets the existing market-data
/// service (`/klines`) or an external closing-price endpoint be a source
/// without a new component (#56/D3).
fn parse_settlement_quote(value: &serde_json::Value) -> Result<SettlementQuote, String> {
    let numberish = |value: &serde_json::Value| -> Option<String> {
        match value {
            serde_json::Value::String(text) if !text.trim().is_empty() => {
                Some(text.trim().to_string())
            }
            serde_json::Value::Number(number) => Some(number.to_string()),
            _ => None,
        }
    };
    let timestamp = |value: &serde_json::Value| -> u64 {
        value
            .get("tsMs")
            .or_else(|| value.get("ts_ms"))
            .or_else(|| value.get("closeTime"))
            .or_else(|| value.get("close_time"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
    };
    let (price, ts_ms) = if let Some(object) = value.as_object() {
        let price = object
            .get("price")
            .or_else(|| object.get("close"))
            .and_then(numberish)
            .ok_or_else(|| "expected a price/close field".to_string())?;
        (price, timestamp(value))
    } else {
        let rows = value
            .as_array()
            .ok_or_else(|| "expected an object or an array".to_string())?;
        let last = rows
            .last()
            .ok_or_else(|| "empty settlement history array".to_string())?;
        if let Some(row) = last.as_array() {
            let price = row
                .get(4)
                .and_then(numberish)
                .ok_or_else(|| "kline row has no close at index 4".to_string())?;
            let ts_ms = row.get(6).and_then(serde_json::Value::as_u64).unwrap_or(0);
            (price, ts_ms)
        } else {
            let price = last
                .get("price")
                .or_else(|| last.get("close"))
                .and_then(numberish)
                .ok_or_else(|| "history row has no price/close field".to_string())?;
            (price, timestamp(last))
        }
    };
    let price = price
        .parse::<Fixed>()
        .map_err(|error| format!("invalid settlement price {price:?}: {error}"))?;
    Ok(SettlementQuote { price, ts_ms })
}

/// A contract spec is small but read-only between phase transitions. Each
/// supervisor hosts one worker process per contract, so polling every tick
/// would otherwise turn into one ledger read per contract per cadence. Refresh
/// at a bounded interval instead; every local status write invalidates the
/// cache so the next tick sees the transition immediately.
const SPEC_REFRESH_MS: u64 = 30_000;
/// How long a halted contract waits for its working orders' cancels (and any
/// pending amends their dispatch waits on) before the worker force-expires the
/// remaining rows. This unblocks settlement when the target/engine is gone or
/// a cancel/amend outbox would otherwise stay pending forever.
const CANCEL_GRACE_MS: u64 = 30_000;

pub struct ExpiryWorker {
    client: OptionLedgerClient,
    config: ExpiryConfig,
    sources: Vec<SettlementSource>,
    http: reqwest::Client,
    settlement_started: Option<u64>,
    /// First tick that saw working orders after halting; drives the bounded
    /// cancel grace before force-expiring stale orders.
    halt_started_ms: Option<u64>,
    settled_price: Option<Fixed>,
    spec_cache: Option<(Arc<OptionContractSpec>, u64)>,
}

impl ExpiryWorker {
    pub fn new(
        client: OptionLedgerClient,
        config: ExpiryConfig,
        sources: Vec<SettlementSource>,
    ) -> Result<Self, ExpiryError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(3))
            .build()
            .map_err(|error| ExpiryError::Config(format!("http client: {error}")))?;
        Self::new_with_http(client, config, sources, http)
    }

    /// Shared-client constructor for the batched set: one reqwest pool serves
    /// every contract instead of one client per child process.
    fn new_with_http(
        client: OptionLedgerClient,
        config: ExpiryConfig,
        sources: Vec<SettlementSource>,
        http: reqwest::Client,
    ) -> Result<Self, ExpiryError> {
        if config.contract == 0 {
            return Err(ExpiryError::Config("contract must be positive".into()));
        }
        if sources.is_empty() && !config.admin_close {
            return Err(ExpiryError::Config(
                "at least one settlement source is required".into(),
            ));
        }
        Ok(Self {
            client,
            config,
            sources,
            http,
            settlement_started: None,
            halt_started_ms: None,
            settled_price: None,
            spec_cache: None,
        })
    }

    pub fn contract(&self) -> ContractId {
        self.config.contract
    }

    pub async fn contract_spec(&self) -> Result<OptionContractSpec, ExpiryError> {
        self.client
            .contract(self.config.contract)
            .await?
            .ok_or_else(|| ExpiryError::Config("contract is not configured".into()))
    }

    /// Read the contract through the short-lived cache. Phase decisions only
    /// depend on the static expiry timestamps and the status this worker
    /// writes, so a periodic refresh is enough to notice an administrative
    /// status change.
    async fn cached_spec(&mut self, now_ms: u64) -> Result<Arc<OptionContractSpec>, ExpiryError> {
        if let Some((spec, fetched_ms)) = &self.spec_cache
            && now_ms.saturating_sub(*fetched_ms) < SPEC_REFRESH_MS
        {
            return Ok(spec.clone());
        }
        let spec = Arc::new(self.contract_spec().await?);
        self.spec_cache = Some((spec.clone(), now_ms));
        Ok(spec)
    }

    /// Advance one phase. The caller supplies `now_ms` so tests and controlled
    /// replay use the same deterministic clock as the replicated commands.
    pub async fn tick(&mut self, now_ms: u64) -> Result<ExpiryStats, ExpiryError> {
        if self.config.admin_close {
            return self.tick_admin_close(now_ms).await;
        }
        let spec = self.cached_spec(now_ms).await?;
        let mut stats = ExpiryStats {
            contract: self.config.contract,
            phase: spec.status.as_str().to_string(),
            open_orders_cancelled: 0,
            open_orders_expired: 0,
            positions_settled: 0,
            pages_settled: 0,
            settlement_price: None,
            done: false,
        };
        if !matches!(
            spec.status,
            ContractStatus::ExpiryHalt | ContractStatus::Settling
        ) {
            self.halt_started_ms = None;
        }
        if spec.status == ContractStatus::Delisted {
            stats.phase = "delisted".into();
            stats.done = true;
            return Ok(stats);
        }
        if spec.status == ContractStatus::Settled {
            // Settlement is complete: there is nothing left to page. Returning
            // here keeps a settled contract from re-submitting an empty
            // settlement batch on every poll (relevant when delisting is
            // disabled and the contract stays settled).
            if self.settled_price.is_none() {
                self.settled_price = self
                    .client
                    .settlement(self.config.contract)
                    .await?
                    .map(|settlement| settlement.settlement_price);
            }
            stats.settlement_price = self.settled_price;
            stats.phase = "settled".into();
            stats.done = true;
            return self.maybe_delist(now_ms, stats).await;
        }
        if spec.status == ContractStatus::Listed {
            if now_ms < self.config.open_ts {
                stats.phase = "listed".into();
                return Ok(stats);
            }
            self.set_status(ContractStatus::Trading).await?;
            stats.phase = "trading".into();
        }

        let cutoff = spec
            .last_trade_ts
            .saturating_sub(self.config.cutoff_before_last_trade_ms);
        if now_ms < cutoff {
            stats.phase = "pre_cutoff".into();
            return Ok(stats);
        }

        if now_ms < spec.last_trade_ts {
            if matches!(
                spec.status,
                ContractStatus::Draft | ContractStatus::Listed | ContractStatus::Trading
            ) {
                self.set_status(ContractStatus::CloseOnly).await?;
            }
            stats.phase = "close_only".into();
            return Ok(stats);
        }

        let halted_now = matches!(
            spec.status,
            ContractStatus::Draft
                | ContractStatus::Listed
                | ContractStatus::Trading
                | ContractStatus::CloseOnly
        );
        if halted_now {
            self.set_status(ContractStatus::ExpiryHalt).await?;
        }

        // Cancel every working order before settlement. The ledger refuses
        // settlement while a non-terminal order remains, so a dispatcher-less
        // test simply stays in this phase.
        let open = self
            .client
            .open_orders_by_contract(self.config.contract, self.config.page_limit)
            .await?;
        if !open.is_empty() {
            let started = *self.halt_started_ms.get_or_insert(now_ms);
            let open = open
                .into_iter()
                .take(self.config.page_limit)
                .collect::<Vec<_>>();
            if now_ms.saturating_sub(started) >= CANCEL_GRACE_MS {
                // The dispatcher/engine could not settle these cancels within
                // the grace (target removed, engine unavailable or a lost
                // amended event). Finalize each order as Expired so holds and
                // both outboxes retire instead of blocking settlement forever.
                for view in open {
                    match self
                        .client
                        .submit(&OptionCommand::ExpireOptionOrder {
                            order_id: view.order.id,
                        })
                        .await
                    {
                        Ok(response) => match response.outcome {
                            OptionOutcome::Applied { .. } | OptionOutcome::Intent { .. } => {
                                stats.open_orders_expired += 1;
                            }
                            OptionOutcome::Rejected { code } => {
                                tracing::warn!(
                                    contract = self.config.contract,
                                    order = %view.order.id,
                                    ?code,
                                    "expiry force-expire rejected"
                                );
                            }
                            other => {
                                tracing::warn!(
                                    contract = self.config.contract,
                                    order = %view.order.id,
                                    ?other,
                                    "unexpected expiry force-expire response"
                                );
                            }
                        },
                        Err(error) => {
                            tracing::warn!(
                                contract = self.config.contract,
                                order = %view.order.id,
                                %error,
                                "expiry force-expire failed"
                            );
                        }
                    }
                }
            } else {
                for view in open {
                    if let Err(error) = self.client.cancel_intent(view.order.id).await {
                        tracing::warn!(
                            contract = self.config.contract,
                            order = %view.order.id,
                            %error,
                            "expiry cancel failed"
                        );
                    } else {
                        stats.open_orders_cancelled += 1;
                    }
                }
            }
            stats.phase = "halting_orders".into();
            return Ok(stats);
        }
        self.halt_started_ms = None;
        if halted_now {
            stats.phase = "halted".into();
            return Ok(stats);
        }

        // A replicated settlement from another replica is authoritative.
        if let Some(existing) = self.client.settlement(self.config.contract).await? {
            self.settled_price = Some(existing.settlement_price);
            stats.settlement_price = Some(existing.settlement_price);
            self.settle_pages(
                existing.epoch,
                existing.settlement_price,
                now_ms,
                &mut stats,
            )
            .await?;
            let spec = self.contract_spec().await?;
            if spec.status == ContractStatus::Settled {
                stats.done = true;
                stats.phase = "settled".into();
            } else {
                stats.phase = "settling".into();
            }
            return self.maybe_delist(now_ms, stats).await;
        }

        let settlement_at = spec
            .settlement_ts
            .saturating_add(self.config.settlement_delay_ms);
        if now_ms < settlement_at {
            stats.phase = "awaiting_settlement_window".into();
            return Ok(stats);
        }

        let (price, evidence) = self.quorum_price(now_ms).await?;
        stats.settlement_price = Some(price);
        let epoch = 1;
        if self.settlement_started.is_none() {
            self.settlement_started = Some(now_ms);
        }
        let settlement_ts = spec.settlement_ts.max(now_ms);
        match self
            .client
            .submit(&OptionCommand::SettleExpiryBatch {
                contract: self.config.contract,
                epoch,
                settlement_price: price,
                settlement_ts,
                evidence,
                max_positions: self.config.max_positions,
            })
            .await?
            .outcome
        {
            OptionOutcome::ExpirySettled { done, .. } => {
                self.settled_price = Some(price);
                stats.pages_settled += 1;
                if done {
                    stats.phase = "settled".into();
                    stats.done = true;
                } else {
                    stats.phase = "settling".into();
                }
            }
            OptionOutcome::Rejected { code } => {
                // Another replica may have won with a different exact price;
                // adopt the replicated record and page from it.
                if let Some(existing) = self.client.settlement(self.config.contract).await? {
                    stats.settlement_price = Some(existing.settlement_price);
                    self.settle_pages(
                        existing.epoch,
                        existing.settlement_price,
                        now_ms,
                        &mut stats,
                    )
                    .await?;
                    stats.phase = "settling".into();
                } else {
                    return Err(ExpiryError::Source(format!(
                        "settlement rejected: {}",
                        code.as_str()
                    )));
                }
            }
            other => {
                return Err(ExpiryError::Source(format!(
                    "unexpected settlement response: {other:?}"
                )));
            }
        }
        self.spec_cache = None;
        self.maybe_delist(now_ms, stats).await
    }

    /// Administrative chain close: the ledger command is atomic and
    /// idempotent, so one successful submit finishes the contract. Missing
    /// contracts (already archived) and already-delisted contracts are
    /// terminal no-ops.
    async fn tick_admin_close(&mut self, now_ms: u64) -> Result<ExpiryStats, ExpiryError> {
        let mut stats = ExpiryStats {
            contract: self.config.contract,
            phase: "admin_close".into(),
            open_orders_cancelled: 0,
            open_orders_expired: 0,
            positions_settled: 0,
            pages_settled: 0,
            settlement_price: None,
            done: false,
        };
        let spec = self.client.contract(self.config.contract).await?;
        let Some(spec) = spec else {
            stats.phase = "delisted".into();
            stats.done = true;
            return Ok(stats);
        };
        if spec.status == ContractStatus::Delisted {
            stats.phase = "delisted".into();
            stats.done = true;
            if let Some(settlement) = self.client.settlement(self.config.contract).await? {
                stats.settlement_price = Some(settlement.settlement_price);
            }
            return Ok(stats);
        }
        let price_text = self.config.admin_close_price.trim();
        let price = if price_text.is_empty() {
            Fixed::ZERO
        } else {
            price_text.parse::<Fixed>().map_err(|error| {
                ExpiryError::Config(format!(
                    "contract {} admin close price: {error}",
                    self.config.contract
                ))
            })?
        };
        let response = self
            .client
            .submit(&OptionCommand::AdminCloseContract {
                contract: self.config.contract,
                settlement_price: price,
                now_ms,
                reason: "admin chain close".to_string(),
            })
            .await?;
        match response.outcome {
            OptionOutcome::AdminClosed {
                orders_expired,
                positions_settled,
                settlement_price,
                status,
                ..
            } => {
                stats.phase = status.as_str().to_string();
                stats.done = true;
                stats.open_orders_expired = u64::from(orders_expired);
                stats.positions_settled = u64::from(positions_settled);
                stats.settlement_price = Some(settlement_price);
                Ok(stats)
            }
            OptionOutcome::Rejected {
                code: OptionErrorCode::UnknownContract,
            } => {
                stats.phase = "delisted".into();
                stats.done = true;
                Ok(stats)
            }
            OptionOutcome::Rejected { code } => Err(ExpiryError::Source(format!(
                "admin close rejected: {}",
                code.as_str()
            ))),
            other => Err(ExpiryError::Source(format!(
                "unexpected admin close response: {other:?}"
            ))),
        }
    }

    async fn settle_pages(
        &mut self,
        epoch: u64,
        price: Fixed,
        now_ms: u64,
        stats: &mut ExpiryStats,
    ) -> Result<(), ExpiryError> {
        self.settled_price = Some(price);
        loop {
            let settlement_ts = self.cached_spec(now_ms).await?.settlement_ts.max(now_ms);
            match self
                .client
                .submit(&OptionCommand::SettleExpiryBatch {
                    contract: self.config.contract,
                    epoch,
                    settlement_price: price,
                    settlement_ts,
                    evidence: "replicated settlement record".to_string(),
                    max_positions: self.config.max_positions,
                })
                .await?
                .outcome
            {
                OptionOutcome::ExpirySettled { done, .. } => {
                    self.spec_cache = None;
                    stats.pages_settled += 1;
                    if done {
                        return Ok(());
                    }
                }
                OptionOutcome::Rejected { code } => {
                    return Err(ExpiryError::Source(format!(
                        "settlement page rejected: {}",
                        code.as_str()
                    )));
                }
                other => {
                    return Err(ExpiryError::Source(format!(
                        "unexpected settlement page response: {other:?}"
                    )));
                }
            }
        }
    }

    async fn maybe_delist(
        &mut self,
        now_ms: u64,
        mut stats: ExpiryStats,
    ) -> Result<ExpiryStats, ExpiryError> {
        if self.config.delist_after_ms == 0 {
            return Ok(stats);
        }
        let started = self.settlement_started.unwrap_or(now_ms);
        if now_ms.saturating_sub(started) < self.config.delist_after_ms {
            return Ok(stats);
        }
        let spec = self.cached_spec(now_ms).await?;
        if spec.status == ContractStatus::Settled {
            self.set_status(ContractStatus::Delisted).await?;
        }
        stats.phase = "delisted".into();
        stats.done = true;
        Ok(stats)
    }

    async fn set_status(&mut self, status: ContractStatus) -> Result<(), ExpiryError> {
        let outcome = self
            .client
            .submit(&OptionCommand::SetContractStatus {
                contract: self.config.contract,
                status,
            })
            .await?
            .outcome;
        match outcome {
            OptionOutcome::ContractStatus { .. } => {
                self.spec_cache = None;
                Ok(())
            }
            OptionOutcome::Rejected { code } => Err(ExpiryError::Source(format!(
                "status {} rejected: {}",
                status.as_str(),
                code.as_str()
            ))),
            other => Err(ExpiryError::Source(format!(
                "unexpected status response: {other:?}"
            ))),
        }
    }

    async fn quorum_price(&self, now_ms: u64) -> Result<(Fixed, String), ExpiryError> {
        let mut samples = Vec::with_capacity(self.sources.len());
        let mut labels = Vec::with_capacity(self.sources.len());
        for source in &self.sources {
            match self.fetch_source(source, now_ms).await {
                Ok((price, ts_ms, label)) => {
                    samples.push(SourceSample {
                        price: price.to_f64(),
                        ts_ms,
                    });
                    labels.push(label);
                }
                Err(error) => {
                    tracing::warn!(%error, "expiry settlement source failed");
                }
            }
        }
        let price = quorum_price(
            &samples,
            now_ms,
            self.config.max_source_age_ms,
            self.config.min_sources,
            self.config.quorum_bps,
        )
        .map_err(|error| ExpiryError::Source(error.reason().to_string()))?;
        let price = Fixed::from(price);
        if price <= Fixed::ZERO {
            return Err(ExpiryError::Source("non-positive settlement price".into()));
        }
        let evidence = format!(
            "accepted={};quorum_bps={};ts={};sources={}",
            samples.len(),
            self.config.quorum_bps,
            now_ms,
            labels.join("|")
        );
        Ok((price, evidence.chars().take(240).collect()))
    }

    async fn fetch_source(
        &self,
        source: &SettlementSource,
        now_ms: u64,
    ) -> Result<(Fixed, u64, String), ExpiryError> {
        match source {
            SettlementSource::Static(price) => Ok((*price, now_ms, "static".to_string())),
            SettlementSource::File(path) => {
                let bytes = std::fs::read(path)
                    .map_err(|error| ExpiryError::Source(format!("{}: {error}", path.display())))?;
                let value: serde_json::Value = serde_json::from_slice(&bytes)
                    .map_err(|error| ExpiryError::Source(format!("{}: {error}", path.display())))?;
                let quote = parse_settlement_quote(&value)
                    .map_err(|error| ExpiryError::Source(format!("{}: {error}", path.display())))?;
                Ok((
                    quote.price,
                    if quote.ts_ms == 0 {
                        now_ms
                    } else {
                        quote.ts_ms
                    },
                    format!("file:{}", path.display()),
                ))
            }
            SettlementSource::Http(url) => {
                let response = self
                    .http
                    .get(url)
                    .send()
                    .await
                    .map_err(|error| ExpiryError::Source(format!("{url}: {error}")))?;
                if !response.status().is_success() {
                    return Err(ExpiryError::Source(format!(
                        "{url}: HTTP {}",
                        response.status()
                    )));
                }
                let value: serde_json::Value = response
                    .json()
                    .await
                    .map_err(|error| ExpiryError::Source(format!("{url}: {error}")))?;
                let quote = parse_settlement_quote(&value)
                    .map_err(|error| ExpiryError::Source(format!("{url}: {error}")))?;
                Ok((
                    quote.price,
                    if quote.ts_ms == 0 {
                        now_ms
                    } else {
                        quote.ts_ms
                    },
                    format!("http:{url}"),
                ))
            }
        }
    }
}

/// One contract entry in the rendered `expiry.json` (or a standalone file).
/// The supervisor mounts one file per cell, so a single expiry process drives
/// every contract with its own series timing and settlement sources.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpiryContractConfig {
    pub contract: ContractId,
    #[serde(default)]
    pub open_ts: u64,
    #[serde(default = "default_cutoff_ms")]
    pub cutoff_ms: u64,
    #[serde(default)]
    pub settlement_delay_ms: u64,
    #[serde(default)]
    pub delist_after_ms: u64,
    #[serde(default = "default_min_sources")]
    pub min_sources: usize,
    #[serde(default = "default_quorum_bps")]
    pub quorum_bps: f64,
    #[serde(default = "default_max_source_age_ms")]
    pub max_source_age_ms: u64,
    #[serde(default)]
    pub settlement_price: String,
    #[serde(default)]
    pub settlement_sources: Vec<String>,
    #[serde(default)]
    pub admin_close: bool,
    #[serde(default)]
    pub admin_close_price: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpiryConfigFile {
    #[serde(default)]
    pub contracts: Vec<ExpiryContractConfig>,
}

impl ExpiryContractConfig {
    /// Resolve one entry into the worker's per-contract config plus its
    /// settlement sources. `page_limit`/`max_positions` are process-level
    /// worker settings, not contract terms.
    pub fn into_parts(
        self,
        page_limit: usize,
        max_positions: u32,
    ) -> Result<(ExpiryConfig, Vec<SettlementSource>), ExpiryError> {
        let mut sources = Vec::new();
        if !self.settlement_price.trim().is_empty() {
            let price = self
                .settlement_price
                .trim()
                .parse::<Fixed>()
                .map_err(|error| {
                    ExpiryError::Config(format!(
                        "contract {} settlement price: {error}",
                        self.contract
                    ))
                })?;
            sources.push(SettlementSource::Static(price));
        }
        for url in self.settlement_sources {
            if !url.trim().is_empty() {
                sources.push(SettlementSource::Http(url));
            }
        }
        if sources.is_empty() && !self.admin_close {
            return Err(ExpiryError::Config(format!(
                "contract {} has no settlement source",
                self.contract
            )));
        }
        let admin_close_price = if self.admin_close_price.trim().is_empty() {
            self.settlement_price.trim().to_string()
        } else {
            self.admin_close_price.trim().to_string()
        };
        Ok((
            ExpiryConfig {
                contract: self.contract,
                open_ts: self.open_ts,
                cutoff_before_last_trade_ms: self.cutoff_ms,
                settlement_delay_ms: self.settlement_delay_ms,
                delist_after_ms: self.delist_after_ms,
                max_positions,
                min_sources: self.min_sources,
                quorum_bps: self.quorum_bps,
                max_source_age_ms: self.max_source_age_ms,
                page_limit,
                admin_close: self.admin_close,
                admin_close_price,
            },
            sources,
        ))
    }
}

fn default_cutoff_ms() -> u64 {
    300_000
}

fn default_min_sources() -> usize {
    1
}

fn default_quorum_bps() -> f64 {
    50.0
}

fn default_max_source_age_ms() -> u64 {
    5_000
}

/// How often a discovery-enabled worker set re-reads the ledger's contracts to
/// adopt near/past-expiry contracts missing from its rendered config.
const DISCOVERY_REFRESH_MS: u64 = 30_000;

/// A contract missing from the rendered expiry config still needs a driver
/// when its cutoff/expiry is near or past, or it is already in an expiry
/// lifecycle phase. Delisted contracts are terminal; settled contracts only
/// need a driver when delisting is configured.
fn expiry_contract_needs_driver(
    spec: &OptionContractSpec,
    now_ms: u64,
    template: &ExpiryConfig,
) -> bool {
    match spec.status {
        ContractStatus::Delisted => false,
        ContractStatus::CloseOnly | ContractStatus::ExpiryHalt | ContractStatus::Settling => true,
        ContractStatus::Settled => template.delist_after_ms > 0,
        ContractStatus::Draft | ContractStatus::Listed | ContractStatus::Trading => {
            let cutoff = spec
                .last_trade_ts
                .saturating_sub(template.cutoff_before_last_trade_ms);
            now_ms >= cutoff
        }
    }
}

/// One batched expiry process: every contract gets an independent phase
/// machine (settlement start, frozen price and spec cache) but shares one
/// ledger client and HTTP pool. A failing contract is reported and does not
/// block the rest of the cell.
pub struct ExpiryWorkerSet {
    workers: Vec<ExpiryWorker>,
    client: OptionLedgerClient,
    http: reqwest::Client,
    discovery_template: Option<(ExpiryConfig, Vec<SettlementSource>)>,
    discovery: bool,
    last_discovery_ms: Option<u64>,
}

impl ExpiryWorkerSet {
    /// Build a set from a template: every contract shares the same timing and
    /// settlement sources. Used by tests and the legacy one-contract CLI.
    pub fn from_template(
        client: OptionLedgerClient,
        contracts: Vec<ContractId>,
        template: ExpiryConfig,
        sources: Vec<SettlementSource>,
    ) -> Result<Self, ExpiryError> {
        if contracts.is_empty() {
            return Err(ExpiryError::Config(
                "at least one contract is required".into(),
            ));
        }
        let entries = contracts
            .into_iter()
            .map(|contract| {
                (
                    ExpiryConfig {
                        contract,
                        ..template.clone()
                    },
                    sources.clone(),
                )
            })
            .collect();
        Self::new(client, entries)
    }

    /// Build a set from a rendered `expiry.json` (per-contract terms).
    pub fn from_file(
        client: OptionLedgerClient,
        file: ExpiryConfigFile,
        page_limit: usize,
        max_positions: u32,
    ) -> Result<Self, ExpiryError> {
        let entries = file
            .contracts
            .into_iter()
            .map(|entry| entry.into_parts(page_limit, max_positions))
            .collect::<Result<Vec<_>, _>>()?;
        Self::new(client, entries)
    }

    pub fn new(
        client: OptionLedgerClient,
        entries: Vec<(ExpiryConfig, Vec<SettlementSource>)>,
    ) -> Result<Self, ExpiryError> {
        if entries.is_empty() {
            return Err(ExpiryError::Config(
                "at least one contract is required".into(),
            ));
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(3))
            .build()
            .map_err(|error| ExpiryError::Config(format!("http client: {error}")))?;
        let discovery_template = entries
            .first()
            .map(|(config, sources)| (config.clone(), sources.clone()));
        let mut seen = BTreeSet::new();
        let mut workers = Vec::with_capacity(entries.len());
        for (config, sources) in entries {
            if !seen.insert(config.contract) {
                return Err(ExpiryError::Config(format!(
                    "duplicate contract {}",
                    config.contract
                )));
            }
            workers.push(ExpiryWorker::new_with_http(
                client.clone(),
                config,
                sources,
                http.clone(),
            )?);
        }
        Ok(Self {
            workers,
            client,
            http,
            discovery_template,
            discovery: false,
            last_discovery_ms: None,
        })
    }

    /// Enables ledger-driven discovery of near/past-expiry contracts that are
    /// missing from the rendered worker config (for example after a target or
    /// worker rotation drops an expired chain). Discovered contracts reuse the
    /// first configured contract's timing and settlement sources.
    pub fn with_discovery(mut self) -> Self {
        self.discovery = self.discovery_template.is_some();
        self
    }

    /// Re-read the ledger's contract catalog and add workers for any
    /// near/past-expiry contract not already configured. Returns the number of
    /// newly adopted contracts; ledger failures keep the existing workers
    /// running and are retried on the next discovery interval.
    pub async fn discover(&mut self, now_ms: u64) -> usize {
        let Some((template, sources)) = self.discovery_template.clone() else {
            return 0;
        };
        let specs = match self.client.contracts().await {
            Ok(specs) => specs,
            Err(error) => {
                tracing::warn!(%error, "expiry contract discovery failed");
                return 0;
            }
        };
        let mut known: BTreeSet<ContractId> =
            self.workers.iter().map(ExpiryWorker::contract).collect();
        let mut added = 0;
        for spec in specs {
            if known.contains(&spec.contract_id)
                || !expiry_contract_needs_driver(&spec, now_ms, &template)
            {
                continue;
            }
            let config = ExpiryConfig {
                contract: spec.contract_id,
                ..template.clone()
            };
            match ExpiryWorker::new_with_http(
                self.client.clone(),
                config,
                sources.clone(),
                self.http.clone(),
            ) {
                Ok(worker) => {
                    tracing::info!(
                        contract = spec.contract_id,
                        "expiry worker adopted unconfigured near/past-expiry contract"
                    );
                    known.insert(spec.contract_id);
                    self.workers.push(worker);
                    added += 1;
                }
                Err(error) => {
                    tracing::warn!(
                        contract = spec.contract_id,
                        %error,
                        "expiry contract discovery skipped"
                    );
                }
            }
        }
        added
    }

    pub fn contracts(&self) -> Vec<ContractId> {
        self.workers.iter().map(ExpiryWorker::contract).collect()
    }

    pub fn len(&self) -> usize {
        self.workers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.workers.is_empty()
    }

    /// Advance every contract once. Results are returned per contract so the
    /// caller can log only phase changes and isolate a failing series.
    pub async fn tick(
        &mut self,
        now_ms: u64,
    ) -> Vec<(ContractId, Result<ExpiryStats, ExpiryError>)> {
        self.tick_concurrent(now_ms, 1).await
    }

    /// Advance contracts with bounded concurrency. An expiry group shares its
    /// settlement sources, and a stalled source would otherwise delay every
    /// later contract in the same cell; `concurrency` bounds that tail while
    /// keeping the result in configured-contract order.
    pub async fn tick_concurrent(
        &mut self,
        now_ms: u64,
        concurrency: usize,
    ) -> Vec<(ContractId, Result<ExpiryStats, ExpiryError>)> {
        use futures::StreamExt;

        if self.discovery
            && self
                .last_discovery_ms
                .is_none_or(|last| now_ms.saturating_sub(last) >= DISCOVERY_REFRESH_MS)
        {
            self.discover(now_ms).await;
            self.last_discovery_ms = Some(now_ms);
        }

        let mut rows: Vec<(usize, ContractId, Result<ExpiryStats, ExpiryError>)> =
            futures::stream::iter(self.workers.iter_mut().enumerate())
                .map(|(index, worker)| async move {
                    let contract = worker.contract();
                    (index, contract, worker.tick(now_ms).await)
                })
                .buffer_unordered(concurrency.max(1))
                .collect()
                .await;
        rows.sort_by_key(|(index, _, _)| *index);
        rows.into_iter()
            .map(|(_, contract, result)| (contract, result))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn expiry_file_resolves_per_contract_terms_and_rejects_duplicates() {
        let file: ExpiryConfigFile = serde_json::from_value(serde_json::json!({
            "contracts": [
                {
                    "contract": 7,
                    "cutoffMs": 1234,
                    "settlementPrice": "600",
                    "minSources": 1
                },
                {
                    "contract": 8,
                    "settlementSources": ["https://index.example/qqq"]
                }
            ]
        }))
        .unwrap();
        let client = OptionLedgerClient::connect_lazy_uri("http://127.0.0.1:1").unwrap();
        let set = ExpiryWorkerSet::from_file(client.clone(), file, 64, 500).unwrap();
        assert_eq!(set.contracts(), vec![7, 8]);
        assert_eq!(set.len(), 2);

        let duplicate: ExpiryConfigFile = serde_json::from_value(serde_json::json!({
            "contracts": [
                {"contract": 7, "settlementPrice": "600"},
                {"contract": 7, "settlementPrice": "601"}
            ]
        }))
        .unwrap();
        assert!(ExpiryWorkerSet::from_file(client.clone(), duplicate, 64, 500).is_err());

        let missing_source: ExpiryConfigFile = serde_json::from_value(serde_json::json!({
            "contracts": [{"contract": 9}]
        }))
        .unwrap();
        assert!(ExpiryWorkerSet::from_file(client.clone(), missing_source, 64, 500).is_err());

        // Administrative close may delegate pricing to the ledger checkpoint,
        // so it is accepted without a static/HTTP settlement source.
        let admin_close: ExpiryConfigFile = serde_json::from_value(serde_json::json!({
            "contracts": [{"contract": 10, "adminClose": true}]
        }))
        .unwrap();
        let set = ExpiryWorkerSet::from_file(client, admin_close, 64, 500).unwrap();
        assert_eq!(set.contracts(), vec![10]);
    }

    #[test]
    fn settlement_sources_parse_the_shared_quote_shape() {
        let quote: SettlementQuote =
            serde_json::from_str(r#"{"price":"500.25","tsMs":7}"#).unwrap();
        assert_eq!(
            quote.price,
            Fixed::from_units(500) + Fixed::from_units(1) / Fixed::from_units(4)
        );
        assert_eq!(quote.ts_ms, 7);
        let quote: SettlementQuote = serde_json::from_str(r#"{"price":"1"}"#).unwrap();
        assert_eq!(quote.ts_ms, 0);
    }

    #[test]
    fn settlement_adapter_accepts_close_objects_and_kline_arrays() {
        let quote = parse_settlement_quote(&serde_json::json!({
            "close": "650.12",
            "closeTime": 1_797_022_800_000u64
        }))
        .unwrap();
        assert_eq!(quote.price.to_string(), "650.12");
        assert_eq!(quote.ts_ms, 1_797_022_800_000);

        let quote = parse_settlement_quote(&serde_json::json!([
            [
                1_797_000_000_000u64,
                "640",
                "655",
                "638",
                "649.75",
                "10",
                1_797_022_800_000u64
            ],
            [
                1_797_022_800_000u64,
                "649",
                "662",
                "648",
                "651.5",
                "12",
                1_797_045_600_000u64
            ]
        ]))
        .unwrap();
        assert_eq!(quote.price.to_string(), "651.5");
        assert_eq!(quote.ts_ms, 1_797_045_600_000);

        let quote = parse_settlement_quote(&serde_json::json!([
            {"close": "1", "tsMs": 1},
            {"close": "2", "tsMs": 2}
        ]))
        .unwrap();
        assert_eq!(quote.price.to_string(), "2");
        assert_eq!(quote.ts_ms, 2);
        assert!(parse_settlement_quote(&serde_json::json!({"other": "1"})).is_err());
        assert!(parse_settlement_quote(&serde_json::json!([])).is_err());
    }
}
