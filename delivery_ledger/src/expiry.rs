//! Delivery expiry phase driver.
//!
//! The worker is a phase driver, not a position owner. It advances each
//! contract through the replicated lifecycle:
//!
//! ```text
//! Listed -> Trading -> CloseOnly (cutoff) -> ExpiryHalt -> Settling -> Settled
//!                                              |                         |
//!                                     cancel/force-expire         Delisted after
//!                                     working orders              delist_after_ms
//! ```
//!
//! Settlement enters through the same `SettleDeliveryBatch` command as the
//! admin path, so a restart at any phase is idempotent. The primary settlement
//! price is the `delivery-mark` rolling window at `GET /v1/settlement/{contract}`;
//! when that is unavailable/unhealthy an optional static `--settlement-price`
//! fallback can provide a lab/DR price with a synthesized sample window. If no
//! valid source exists the worker fails closed and never invents a price.

use std::fmt;

use matchengine_raft::order_book::Fixed;

use crate::client::ClientError;
use crate::client::DeliveryLedgerClient;
use crate::mark::DEFAULT_SETTLEMENT_SAMPLES;
use crate::mark::DEFAULT_SETTLEMENT_WINDOW_MS;
use crate::mark::MarkHttpClient;
use crate::types::ContractId;
use crate::types::ContractSpec;
use crate::types::DeliveryCommand;
use crate::types::DeliveryContractStatus;
use crate::types::DeliveryErrorCode;
use crate::types::DeliveryOutcome;
use crate::types::DeliverySettlement;

/// How long halted working orders get to cancel before the worker force-expires
/// them so settlement is not blocked forever by a missing engine/dispatcher.
pub const DEFAULT_CANCEL_GRACE_MS: u64 = 30_000;
/// Evidence/reason text accepted by the ledger state machine (512 bytes max).
const MAX_EVIDENCE_CHARS_BYTES: usize = 480;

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

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpiryStats {
    pub contract: ContractId,
    pub phase: String,
    pub open_orders_cancelled: u64,
    /// Stale working orders force-expired after the cancel grace elapsed.
    pub open_orders_expired: u64,
    pub pages_settled: u64,
    /// Positions settled atomically by an administrative close.
    pub positions_settled: u64,
    /// Pending conditionals cancelled by an administrative close.
    pub conditionals_cancelled: u64,
    pub settlement_price: Option<Fixed>,
    pub done: bool,
}

#[derive(Clone, Debug)]
pub struct ExpiryConfig {
    pub contract: ContractId,
    /// Optional `delivery-mark` service address for the primary settlement
    /// window endpoint.
    pub mark_addr: Option<String>,
    /// Optional static fallback settlement price (lab/DR).
    pub settlement_price: Option<Fixed>,
    /// Explicit administrative close path: bypass the expiry calendar and
    /// submit the atomic `AdminCloseContract` command.
    pub admin_close: bool,
    /// Optional explicit admin-close price; when absent the worker prefers a
    /// fresh live mark view and falls back to the ledger's replicated mark
    /// checkpoint.
    pub admin_close_price: Option<Fixed>,
    pub settlement_window_ms: u64,
    pub settlement_samples: u32,
    pub max_positions: u32,
    pub page_limit: usize,
    pub cancel_grace_ms: u64,
}

impl Default for ExpiryConfig {
    fn default() -> Self {
        Self {
            contract: 1,
            mark_addr: None,
            settlement_price: None,
            admin_close: false,
            admin_close_price: None,
            settlement_window_ms: DEFAULT_SETTLEMENT_WINDOW_MS,
            settlement_samples: DEFAULT_SETTLEMENT_SAMPLES,
            max_positions: 1_000,
            page_limit: 128,
            cancel_grace_ms: DEFAULT_CANCEL_GRACE_MS,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SettlementTerms {
    pub epoch: u64,
    pub price: Fixed,
    pub settlement_ts: u64,
    pub window_start_ms: u64,
    pub window_end_ms: u64,
    pub sample_count: u32,
    pub evidence: String,
}

pub struct ExpiryWorker {
    client: DeliveryLedgerClient,
    config: ExpiryConfig,
    mark: Option<MarkHttpClient>,
    /// First tick that saw working orders after halting; drives the cancel
    /// grace before force-expiring stale rows.
    halt_started_ms: Option<u64>,
    /// First tick that observed the contract as Settled; drives delist delay.
    settled_at: Option<u64>,
    settled_price: Option<Fixed>,
}

impl ExpiryWorker {
    pub fn new(
        client: DeliveryLedgerClient,
        mut config: ExpiryConfig,
    ) -> Result<Self, ExpiryError> {
        if config.contract == 0 {
            return Err(ExpiryError::Config("contract must be positive".into()));
        }
        if config
            .admin_close_price
            .is_some_and(|price| price <= Fixed::ZERO)
        {
            return Err(ExpiryError::Config(
                "admin close price must be positive".into(),
            ));
        }
        config.page_limit = config.page_limit.clamp(1, 4_096);
        config.max_positions = config.max_positions.clamp(1, 4_096);
        config.settlement_window_ms = config.settlement_window_ms.max(1);
        config.settlement_samples = config.settlement_samples.max(1);
        let mark = config
            .mark_addr
            .as_deref()
            .map(MarkHttpClient::new)
            .transpose()
            .map_err(ExpiryError::Config)?;
        Ok(Self {
            client,
            config,
            mark,
            halt_started_ms: None,
            settled_at: None,
            settled_price: None,
        })
    }

    pub fn contract(&self) -> ContractId {
        self.config.contract
    }

    pub async fn contract_spec(&self) -> Result<ContractSpec, ExpiryError> {
        self.client
            .contract(self.config.contract)
            .await?
            .ok_or_else(|| ExpiryError::Config("contract is not configured".into()))
    }

    pub async fn tick(&mut self, now_ms: u64) -> Result<ExpiryStats, ExpiryError> {
        if self.config.admin_close {
            return self.tick_admin_close(now_ms).await;
        }
        let mut spec = self.contract_spec().await?;
        let mut stats = ExpiryStats {
            contract: self.config.contract,
            phase: spec.status.as_str().to_string(),
            open_orders_cancelled: 0,
            open_orders_expired: 0,
            pages_settled: 0,
            positions_settled: 0,
            conditionals_cancelled: 0,
            settlement_price: self.settled_price,
            done: false,
        };
        if spec.status == DeliveryContractStatus::Delisted {
            stats.phase = "delisted".into();
            stats.done = true;
            return Ok(stats);
        }
        if spec.status == DeliveryContractStatus::Settled {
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
        if matches!(
            spec.status,
            DeliveryContractStatus::Listed
                | DeliveryContractStatus::Trading
                | DeliveryContractStatus::CloseOnly
        ) {
            self.halt_started_ms = None;
        }

        // 1. Promote Listed -> Trading (immediate; the spec has no open_ts).
        if spec.status == DeliveryContractStatus::Listed {
            self.set_status(DeliveryContractStatus::Trading).await?;
            spec.status = DeliveryContractStatus::Trading;
            stats.phase = "trading".into();
        }

        let cutoff = spec.expiry_ts.saturating_sub(spec.cutoff_before_expiry_ms);
        let halt_ts = halt_timestamp(&spec);

        // 2. Cutoff -> CloseOnly.
        if now_ms >= cutoff && spec.status == DeliveryContractStatus::Trading {
            self.set_status(DeliveryContractStatus::CloseOnly).await?;
            spec.status = DeliveryContractStatus::CloseOnly;
        }
        // 3. Expiry halt at last_trade_ts/expiry_ts.
        if now_ms >= halt_ts
            && matches!(
                spec.status,
                DeliveryContractStatus::Listed
                    | DeliveryContractStatus::Trading
                    | DeliveryContractStatus::CloseOnly
            )
        {
            self.set_status(DeliveryContractStatus::ExpiryHalt).await?;
            spec.status = DeliveryContractStatus::ExpiryHalt;
        }

        if spec.status == DeliveryContractStatus::Trading && now_ms < cutoff {
            stats.phase = "trading".into();
            return Ok(stats);
        }
        if spec.status == DeliveryContractStatus::CloseOnly && now_ms < halt_ts {
            stats.phase = "close_only".into();
            return Ok(stats);
        }

        // 4. ExpiryHalt: cancel working orders (with a bounded grace before
        // force-expiring stale rows) so settlement can start.
        if spec.status == DeliveryContractStatus::ExpiryHalt {
            let open = self
                .client
                .open_orders_by_contract(self.config.contract, self.config.page_limit)
                .await?;
            if !open.is_empty() {
                let started = *self.halt_started_ms.get_or_insert(now_ms);
                if now_ms.saturating_sub(started) >= self.config.cancel_grace_ms {
                    for view in open.into_iter().take(self.config.page_limit) {
                        match self
                            .client
                            .submit(&DeliveryCommand::ExpireDeliveryOrder {
                                order_id: view.order.id,
                            })
                            .await
                        {
                            Ok(response) => match response.outcome {
                                DeliveryOutcome::Applied { .. }
                                | DeliveryOutcome::Intent { .. } => {
                                    stats.open_orders_expired += 1;
                                }
                                DeliveryOutcome::Rejected { code } => {
                                    tracing::debug!(
                                        contract = self.config.contract,
                                        order = %view.order.id,
                                        code = code.as_str(),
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
                    for view in open.into_iter().take(self.config.page_limit) {
                        match self.client.cancel_intent(view.order.id).await {
                            Ok(response) => match response.outcome {
                                DeliveryOutcome::Applied { .. }
                                | DeliveryOutcome::Intent { .. } => {
                                    stats.open_orders_cancelled += 1;
                                }
                                DeliveryOutcome::Rejected { code } => {
                                    tracing::debug!(
                                        contract = self.config.contract,
                                        order = %view.order.id,
                                        code = code.as_str(),
                                        "expiry cancel rejected"
                                    );
                                }
                                other => {
                                    tracing::warn!(
                                        contract = self.config.contract,
                                        order = %view.order.id,
                                        ?other,
                                        "unexpected expiry cancel response"
                                    );
                                }
                            },
                            Err(error) => {
                                tracing::warn!(
                                    contract = self.config.contract,
                                    order = %view.order.id,
                                    %error,
                                    "expiry cancel failed"
                                );
                            }
                        }
                    }
                }
                stats.phase = "halting_orders".into();
                return Ok(stats);
            }
            self.halt_started_ms = None;
        }

        // 5. Replicated settlement is authoritative: adopt and page it.
        if let Some(existing) = self.client.settlement(self.config.contract).await? {
            return self.adopt_and_page(existing, spec, now_ms, stats).await;
        }

        if spec.status != DeliveryContractStatus::ExpiryHalt {
            // Settling without a record should be unreachable in the ledger.
            stats.phase = spec.status.as_str().to_string();
            return Err(ExpiryError::Source(format!(
                "contract {} is {} without a settlement record",
                self.config.contract,
                spec.status.as_str()
            )));
        }

        if now_ms < spec.settlement_ts {
            stats.phase = "halted".into();
            return Ok(stats);
        }

        // 6. Fetch the settlement price/window (mark primary, static fallback).
        let terms = self.resolve_terms(&spec, now_ms).await?;
        stats.settlement_price = Some(terms.price);
        let outcome = self
            .client
            .settle_delivery_batch(
                self.config.contract,
                terms.epoch,
                terms.price,
                terms.settlement_ts,
                terms.window_start_ms,
                terms.window_end_ms,
                terms.sample_count,
                clip_evidence(&terms.evidence),
                self.config.max_positions,
            )
            .await?
            .outcome;
        match outcome {
            DeliveryOutcome::Settlement {
                done, remaining, ..
            } => {
                stats.pages_settled += 1;
                self.settled_price = Some(terms.price);
                stats.settlement_price = Some(terms.price);
                if done {
                    self.settled_at.get_or_insert(now_ms);
                    stats.phase = "settled".into();
                    stats.done = true;
                    return Ok(stats);
                }
                tracing::info!(
                    contract = self.config.contract,
                    remaining,
                    price = %terms.price,
                    "delivery settlement started"
                );
                // Settlement accepted: the ledger is in Settling. Keep the
                // explicit status call idempotent before paging the rest.
                self.set_status(DeliveryContractStatus::Settling).await?;
                let done = self.settle_pages(&terms, &mut stats).await?;
                stats.done = done;
                if done {
                    self.settled_at.get_or_insert(now_ms);
                    stats.phase = "settled".into();
                } else {
                    stats.phase = "settling".into();
                }
            }
            DeliveryOutcome::Rejected { code } => {
                // Another replica may have won with a different settlement
                // price/epoch; adopt the replicated record if one exists.
                if let Some(existing) = self.client.settlement(self.config.contract).await? {
                    tracing::warn!(
                        contract = self.config.contract,
                        code = code.as_str(),
                        "delivery settlement rejected; adopting replicated record"
                    );
                    return self.adopt_and_page(existing, spec, now_ms, stats).await;
                }
                return Err(ExpiryError::Source(format!(
                    "settlement rejected: {}",
                    code.as_str()
                )));
            }
            other => {
                return Err(ExpiryError::Source(format!(
                    "unexpected settlement response: {other:?}"
                )));
            }
        }
        stats.phase = if stats.done { "settled" } else { "settling" }.into();
        Ok(stats)
    }

    async fn adopt_and_page(
        &mut self,
        existing: DeliverySettlement,
        mut spec: ContractSpec,
        now_ms: u64,
        mut stats: ExpiryStats,
    ) -> Result<ExpiryStats, ExpiryError> {
        self.settled_price = Some(existing.settlement_price);
        stats.settlement_price = Some(existing.settlement_price);
        if spec.status == DeliveryContractStatus::ExpiryHalt {
            self.set_status(DeliveryContractStatus::Settling).await?;
            spec.status = DeliveryContractStatus::Settling;
        }
        if spec.status == DeliveryContractStatus::Settled {
            stats.phase = "settled".into();
            stats.done = true;
            return self.maybe_delist(now_ms, stats).await;
        }
        let terms = SettlementTerms {
            epoch: existing.epoch,
            price: existing.settlement_price,
            settlement_ts: existing.settlement_ts,
            window_start_ms: existing.window_start_ms,
            window_end_ms: existing.window_end_ms,
            sample_count: existing.sample_count,
            evidence: existing.evidence,
        };
        let done = self.settle_pages(&terms, &mut stats).await?;
        stats.done = done;
        if done {
            self.settled_at.get_or_insert(now_ms);
            stats.phase = "settled".into();
        } else {
            stats.phase = "settling".into();
        }
        Ok(stats)
    }

    async fn settle_pages(
        &self,
        terms: &SettlementTerms,
        stats: &mut ExpiryStats,
    ) -> Result<bool, ExpiryError> {
        loop {
            match self
                .client
                .settle_delivery_batch(
                    self.config.contract,
                    terms.epoch,
                    terms.price,
                    terms.settlement_ts,
                    terms.window_start_ms,
                    terms.window_end_ms,
                    terms.sample_count,
                    clip_evidence(&terms.evidence),
                    self.config.max_positions,
                )
                .await?
                .outcome
            {
                DeliveryOutcome::Settlement { done, .. } => {
                    stats.pages_settled += 1;
                    stats.settlement_price = Some(terms.price);
                    if done {
                        return Ok(true);
                    }
                }
                DeliveryOutcome::Rejected { code } => {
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

    async fn resolve_terms(
        &self,
        spec: &ContractSpec,
        now_ms: u64,
    ) -> Result<SettlementTerms, ExpiryError> {
        if let Some(mark) = &self.mark {
            match mark.settlement(self.config.contract).await {
                Ok(Some(view)) => {
                    let required = spec.min_settlement_samples.max(1);
                    if view.healthy
                        && view.price > Fixed::ZERO
                        && view.sample_count >= required
                        && view.window_end_ms > view.window_start_ms
                    {
                        return Ok(SettlementTerms {
                            epoch: 1,
                            price: view.price,
                            settlement_ts: spec.settlement_ts,
                            window_start_ms: view.window_start_ms,
                            window_end_ms: view.window_end_ms,
                            sample_count: view.sample_count,
                            evidence: view.evidence,
                        });
                    }
                    tracing::warn!(
                        contract = self.config.contract,
                        healthy = view.healthy,
                        samples = view.sample_count,
                        required,
                        window_start_ms = view.window_start_ms,
                        window_end_ms = view.window_end_ms,
                        "delivery mark settlement window not usable"
                    );
                }
                Ok(None) => {
                    tracing::warn!(
                        contract = self.config.contract,
                        "delivery mark has no settlement view for contract"
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        contract = self.config.contract,
                        %error,
                        "delivery mark settlement request failed"
                    );
                }
            }
        }
        let Some(price) = self.config.settlement_price else {
            return Err(ExpiryError::Source(
                "mark settlement unavailable and no --settlement-price fallback".into(),
            ));
        };
        let window_ms = self.config.settlement_window_ms.max(1);
        let sample_count = spec
            .min_settlement_samples
            .max(self.config.settlement_samples)
            .max(1);
        fallback_terms(spec, price, window_ms, sample_count, now_ms)
    }

    async fn maybe_delist(
        &mut self,
        now_ms: u64,
        mut stats: ExpiryStats,
    ) -> Result<ExpiryStats, ExpiryError> {
        let spec = self.contract_spec().await?;
        match spec.status {
            DeliveryContractStatus::Delisted => {
                stats.phase = "delisted".into();
                stats.done = true;
                Ok(stats)
            }
            DeliveryContractStatus::Settled => {
                let started = *self.settled_at.get_or_insert(now_ms);
                if now_ms.saturating_sub(started) >= spec.delist_after_ms {
                    self.set_status(DeliveryContractStatus::Delisted).await?;
                    stats.phase = "delisted".into();
                    stats.done = true;
                } else {
                    stats.phase = "settled".into();
                    stats.done = true;
                }
                Ok(stats)
            }
            _ => {
                stats.phase = spec.status.as_str().to_string();
                Ok(stats)
            }
        }
    }

    /// Administrative contract close: expire working orders/conditionals,
    /// settle all open positions, release holds/margin and delist in one
    /// replicated command. Already-delisted or archived contracts are
    /// terminal no-ops. A supplied `admin_close_price` wins; otherwise a fresh
    /// live mark view is used, and if unavailable the ledger may consume its
    /// fresh replicated mark checkpoint (zero price).
    async fn tick_admin_close(&mut self, now_ms: u64) -> Result<ExpiryStats, ExpiryError> {
        let mut stats = ExpiryStats {
            contract: self.config.contract,
            phase: "admin_close".to_string(),
            open_orders_cancelled: 0,
            open_orders_expired: 0,
            pages_settled: 0,
            positions_settled: 0,
            conditionals_cancelled: 0,
            settlement_price: None,
            done: false,
        };
        let Some(spec) = self.client.contract(self.config.contract).await? else {
            stats.phase = "delisted".into();
            stats.done = true;
            return Ok(stats);
        };
        if spec.status == DeliveryContractStatus::Delisted {
            stats.phase = "delisted".into();
            stats.done = true;
            if let Some(settlement) = self.client.settlement(self.config.contract).await? {
                stats.settlement_price = Some(settlement.settlement_price);
            }
            return Ok(stats);
        }
        let mut price = self.config.admin_close_price.unwrap_or(Fixed::ZERO);
        if price <= Fixed::ZERO
            && let Some(mark) = &self.mark
        {
            match mark.view(self.config.contract).await {
                Ok(Some(view))
                    if view.fresh_at(now_ms, spec.max_mark_age_ms) && view.mark > Fixed::ZERO =>
                {
                    price = view.mark;
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(
                        contract = self.config.contract,
                        %error,
                        "admin close mark view unavailable; using ledger checkpoint"
                    );
                }
            }
        }
        let response = self
            .client
            .admin_close_contract(self.config.contract, price, now_ms, "admin contract close")
            .await?;
        match response.outcome {
            DeliveryOutcome::AdminClosed {
                orders_expired,
                conditionals_cancelled,
                positions_settled,
                settlement_price,
                status,
                ..
            } => {
                stats.phase = status.as_str().to_string();
                stats.done = status == DeliveryContractStatus::Delisted;
                stats.open_orders_expired = u64::from(orders_expired);
                stats.conditionals_cancelled = u64::from(conditionals_cancelled);
                stats.positions_settled = u64::from(positions_settled);
                stats.settlement_price = Some(settlement_price);
                Ok(stats)
            }
            DeliveryOutcome::Rejected {
                code: DeliveryErrorCode::UnknownContract,
            } => {
                stats.phase = "delisted".into();
                stats.done = true;
                Ok(stats)
            }
            DeliveryOutcome::Rejected { code } => Err(ExpiryError::Source(format!(
                "admin close rejected: {}",
                code.as_str()
            ))),
            other => Err(ExpiryError::Source(format!(
                "unexpected admin close response: {other:?}"
            ))),
        }
    }

    async fn set_status(&mut self, status: DeliveryContractStatus) -> Result<(), ExpiryError> {
        match self
            .client
            .set_contract_status(self.config.contract, status)
            .await?
            .outcome
        {
            DeliveryOutcome::ContractStatus { .. } => Ok(()),
            DeliveryOutcome::Rejected { code } => Err(ExpiryError::Source(format!(
                "status {} rejected: {}",
                status.as_str(),
                code.as_str()
            ))),
            other => Err(ExpiryError::Source(format!(
                "unexpected status response: {other:?}"
            ))),
        }
    }
}

/// One batched expiry process: every contract has an independent phase state
/// but shares one ledger client. A failing contract is reported per row and
/// does not block the rest of the cell.
pub struct ExpiryWorkerSet {
    workers: Vec<ExpiryWorker>,
}

impl ExpiryWorkerSet {
    pub fn new(
        client: DeliveryLedgerClient,
        configs: Vec<ExpiryConfig>,
    ) -> Result<Self, ExpiryError> {
        if configs.is_empty() {
            return Err(ExpiryError::Config(
                "at least one contract is required".into(),
            ));
        }
        let mut seen = std::collections::BTreeSet::new();
        let mut workers = Vec::with_capacity(configs.len());
        for config in configs {
            if !seen.insert(config.contract) {
                return Err(ExpiryError::Config(format!(
                    "duplicate contract {}",
                    config.contract
                )));
            }
            workers.push(ExpiryWorker::new(client.clone(), config)?);
        }
        Ok(Self { workers })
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

    pub async fn tick(
        &mut self,
        now_ms: u64,
    ) -> Vec<(ContractId, Result<ExpiryStats, ExpiryError>)> {
        self.tick_concurrent(now_ms, 1).await
    }

    pub async fn tick_concurrent(
        &mut self,
        now_ms: u64,
        concurrency: usize,
    ) -> Vec<(ContractId, Result<ExpiryStats, ExpiryError>)> {
        use futures::StreamExt;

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

/// Expiry halt timestamp: use `last_trade_ts` when configured, bounded by
/// `expiry_ts`; otherwise halt at `expiry_ts`.
pub fn halt_timestamp(spec: &ContractSpec) -> u64 {
    if spec.last_trade_ts > 0 {
        spec.last_trade_ts.min(spec.expiry_ts)
    } else {
        spec.expiry_ts
    }
}

/// Synthesizes a settlement window for a static fallback price. The ledger
/// validates a non-empty window and the contract's minimum sample count.
pub fn fallback_terms(
    spec: &ContractSpec,
    price: Fixed,
    window_ms: u64,
    sample_count: u32,
    now_ms: u64,
) -> Result<SettlementTerms, ExpiryError> {
    if price <= Fixed::ZERO {
        return Err(ExpiryError::Source(
            "static fallback settlement price must be positive".into(),
        ));
    }
    if sample_count == 0 {
        return Err(ExpiryError::Config(
            "settlement sample count must be positive".into(),
        ));
    }
    let window_ms = window_ms.max(1);
    let window_end_ms = now_ms.max(spec.settlement_ts).max(1);
    let mut window_start_ms = window_end_ms.saturating_sub(window_ms);
    if window_start_ms >= window_end_ms {
        window_start_ms = window_end_ms.saturating_sub(1);
    }
    let evidence = clip_evidence(&format!(
        "static_settlement_fallback:price={price};window_ms={window_ms};samples={sample_count}"
    ));
    Ok(SettlementTerms {
        epoch: 1,
        price,
        settlement_ts: spec.settlement_ts,
        window_start_ms,
        window_end_ms,
        sample_count: sample_count.max(spec.min_settlement_samples),
        evidence,
    })
}

fn clip_evidence(evidence: &str) -> String {
    if evidence.len() <= MAX_EVIDENCE_CHARS_BYTES {
        return evidence.to_string();
    }
    let mut clipped = String::new();
    for character in evidence.chars() {
        if clipped.len() + character.len_utf8() > MAX_EVIDENCE_CHARS_BYTES {
            break;
        }
        clipped.push(character);
    }
    clipped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::DeliveryContractType;
    use crate::types::DeliveryMarginTier;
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
            qty_step: Fixed::from_units(1),
            min_order: Fixed::from_units(1),
            max_position: Fixed::from_units(1_000_000),
            max_order: Fixed::from_units(1_000),
            max_leverage: 20,
            margin_tiers: vec![DeliveryMarginTier {
                max_notional_base: Fixed::from_units(1_000_000_000),
                max_leverage: 20,
                maintenance_margin_rate: "0.005".parse().unwrap(),
                maintenance_amount_base: Fixed::ZERO,
            }],
            liquidation_fee_rate: "0.01".parse().unwrap(),
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: "0.0005".parse().unwrap(),
            settlement_fee_rate: "0.0005".parse().unwrap(),
            price_band_bps: 500,
            insurance_pool: 1,
            max_mark_age_ms: 5_000,
            max_mark_deviation_bps: 500,
            expiry_ts: 4_102_444_800_000,
            last_trade_ts: 4_102_444_800_000,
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

    #[test]
    fn halt_timestamp_prefers_last_trade_ts_and_caps_at_expiry() {
        let mut contract = spec();
        contract.expiry_ts = 10_000;
        contract.last_trade_ts = 8_000;
        assert_eq!(halt_timestamp(&contract), 8_000);
        contract.last_trade_ts = 0;
        assert_eq!(halt_timestamp(&contract), 10_000);
        contract.last_trade_ts = 12_000;
        assert_eq!(halt_timestamp(&contract), 10_000);
    }

    #[test]
    fn fallback_terms_synthesize_valid_window_and_samples() {
        let mut contract = spec();
        contract.settlement_ts = 5_000;
        contract.min_settlement_samples = 1_800;
        let terms = fallback_terms(
            &contract,
            "60000".parse().unwrap(),
            30 * 60 * 1000,
            1_800,
            6_000,
        )
        .unwrap();
        assert_eq!(terms.epoch, 1);
        assert_eq!(terms.price, "60000".parse::<Fixed>().unwrap());
        assert_eq!(terms.settlement_ts, 5_000);
        assert!(terms.window_end_ms > terms.window_start_ms);
        assert_eq!(terms.sample_count, 1_800);
        assert!(terms.evidence.len() <= MAX_EVIDENCE_CHARS_BYTES);
        assert!(fallback_terms(&contract, Fixed::ZERO, 1_000, 1, 6_000).is_err());
        assert!(fallback_terms(&contract, Fixed::from_units(1), 1_000, 0, 6_000).is_err());
    }

    #[test]
    fn evidence_is_clipped_to_the_ledger_text_limit() {
        let long = "x".repeat(1_000);
        assert_eq!(clip_evidence(&long).len(), MAX_EVIDENCE_CHARS_BYTES);
        let unicode = "é".repeat(1_000);
        let clipped = clip_evidence(&unicode);
        assert!(clipped.len() <= MAX_EVIDENCE_CHARS_BYTES);
        assert!(clipped.is_char_boundary(clipped.len()));
    }
}
