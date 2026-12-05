//! Ordered perp event ingestor.
//!
//! Consumes the engine's replicated `MatchEvent` log over the gRPC
//! `MatchEngineApi.Events` RPC and appends `ApplyPerpEvents` pages to the perp
//! ledger. The ledger's `(target, log_index, ordinal)` dedupe and the
//! persisted engine cursor make a restart/retry safe.
//!
//! One process can run a single target or a [`PerpIngestorSet`] of many
//! targets. Each target keeps its own persisted cursor; the set bounds the
//! number of concurrent long-poll loops. The event page is retried while a
//! just-placed sequence is waiting for the dispatcher's bind, then the page
//! advances only after the ledger accepts it.

use std::fmt;
use std::time::Duration;

use futures::Future;
use matchengine_raft::match_result::EventId;
use matchengine_raft::match_result::MatchEvent;
use matchengine_raft::match_result::MatchEventKind;
use matchengine_raft::network::api::EventsResponse;
use matchengine_raft::network::api::EventsStatus;
use matchengine_raft::network::grpc::MAX_MESSAGE_SIZE;
use matchengine_raft::network::grpc::pb::Empty;
use matchengine_raft::network::grpc::pb::EventsQuery;
use matchengine_raft::network::grpc::pb::match_engine_api_client::MatchEngineApiClient;
use matchengine_raft::network::raft_addr_from_http;
use matchengine_raft::order_book::OrderSide;
use tokio::time::sleep;
use tonic::transport::Channel;
use tonic::transport::Endpoint;
use tracing::warn;

use crate::client::ClientError;
use crate::client::PerpLedgerClient;
use crate::types::PerpErrorCode;
use crate::types::PerpEvent;
use crate::types::PerpEventKind;
use crate::types::PerpOutcome;
use crate::types::TargetId;

const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const UNBOUND_RETRY: Duration = Duration::from_millis(10);
const UNBOUND_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub enum IngestError {
    Config(String),
    Engine(String),
    Ledger(ClientError),
}

impl fmt::Display for IngestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(message) => write!(f, "config: {message}"),
            Self::Engine(message) => write!(f, "engine: {message}"),
            Self::Ledger(error) => write!(f, "ledger: {error}"),
        }
    }
}

impl std::error::Error for IngestError {}

impl From<ClientError> for IngestError {
    fn from(error: ClientError) -> Self {
        Self::Ledger(error)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct IngestStats {
    pub pages: u64,
    pub events: u64,
    pub applied: u64,
    pub skipped: u64,
    pub failures: u64,
    pub unbound_retries: u64,
}

#[derive(Clone)]
pub struct EngineEvents {
    client: MatchEngineApiClient<Channel>,
}

impl EngineEvents {
    pub fn connect(http_addr: &str) -> Result<Self, IngestError> {
        let grpc_addr = raft_addr_from_http(http_addr)
            .map_err(|error| IngestError::Config(error.to_string()))?;
        let endpoint = Endpoint::from_shared(format!("http://{grpc_addr}"))
            .map_err(|error| IngestError::Config(error.to_string()))?
            .timeout(RPC_TIMEOUT)
            .connect_timeout(RPC_TIMEOUT)
            .tcp_nodelay(true);
        Ok(Self {
            client: MatchEngineApiClient::new(endpoint.connect_lazy())
                .max_decoding_message_size(MAX_MESSAGE_SIZE)
                .max_encoding_message_size(MAX_MESSAGE_SIZE),
        })
    }

    pub async fn events(
        &self,
        after: Option<EventId>,
        limit: usize,
        wait_ms: u64,
    ) -> Result<EventsResponse, IngestError> {
        let mut client = self.client.clone();
        let response = tokio::time::timeout(
            RPC_TIMEOUT,
            client.events(EventsQuery {
                after_log_index: after.map(|event| event.log_index),
                after_ordinal: after.map(|event| event.ordinal),
                limit: Some(limit.clamp(1, 1000) as u32),
                wait_ms: Some(wait_ms.min(1000) as u32),
            }),
        )
        .await
        .map_err(|_| IngestError::Engine("engine events timed out".to_string()))?
        .map_err(|status| IngestError::Engine(status.to_string()))?
        .into_inner();
        postcard::from_bytes(&response.payload)
            .map_err(|error| IngestError::Engine(format!("decode event page: {error}")))
    }

    pub async fn status(&self) -> Result<EventsStatus, IngestError> {
        let mut client = self.client.clone();
        let response = tokio::time::timeout(RPC_TIMEOUT, client.events_status(Empty {}))
            .await
            .map_err(|_| IngestError::Engine("engine event status timed out".to_string()))?
            .map_err(|status| IngestError::Engine(status.to_string()))?
            .into_inner();
        postcard::from_bytes(&response.payload)
            .map_err(|error| IngestError::Engine(format!("decode event status: {error}")))
    }
}

pub struct PerpIngestor {
    ledger: PerpLedgerClient,
    engine: EngineEvents,
    target: TargetId,
    engine_id: u64,
    page_limit: usize,
    poll: Duration,
    cursor: Option<EventId>,
    stats: IngestStats,
}

impl PerpIngestor {
    pub fn new(
        ledger: PerpLedgerClient,
        engine: EngineEvents,
        target: TargetId,
        engine_id: u64,
        page_limit: usize,
        poll: Duration,
    ) -> Self {
        Self {
            ledger,
            engine,
            target,
            engine_id,
            page_limit: page_limit.clamp(1, 1000),
            poll,
            cursor: None,
            stats: IngestStats::default(),
        }
    }

    pub fn stats(&self) -> IngestStats {
        self.stats
    }

    pub fn cursor(&self) -> Option<EventId> {
        self.cursor
    }

    pub fn target(&self) -> TargetId {
        self.target
    }

    /// Starts at the ledger's persisted cursor, or at the engine tail when no
    /// cursor exists. A tail start is the safe default for a new perp target:
    /// old pre-intent engine orders are not applied to the perp ledger.
    pub async fn start(&mut self, at_tail_if_empty: bool) -> Result<(), IngestError> {
        self.cursor = self.ledger.cursor(self.target, self.engine_id).await?;
        if self.cursor.is_none() && at_tail_if_empty {
            self.cursor = self.engine.status().await?.last_event_id;
        }
        Ok(())
    }

    /// Sets an explicit first cursor. Useful for tests and a controlled
    /// replay from the oldest retained event.
    pub fn set_cursor(&mut self, cursor: Option<EventId>) {
        self.cursor = cursor;
    }

    pub async fn run_until(&mut self, shutdown: impl Future<Output = ()>) {
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                _ = &mut shutdown => break,
                _ = self.tick() => {}
            }
        }
    }

    pub async fn tick(&mut self) {
        let page = match self
            .engine
            .events(self.cursor, self.page_limit, self.poll.as_millis() as u64)
            .await
        {
            Ok(page) => page,
            Err(error) => {
                self.stats.failures += 1;
                warn!(%error, target = self.target, "perp ingestor could not read events");
                sleep(self.poll).await;
                return;
            }
        };
        if page.events.is_empty() {
            if self.cursor.is_none() {
                self.cursor = page.last_event_id;
            }
            return;
        }
        self.stats.pages += 1;
        self.stats.events += page.events.len() as u64;
        let events: Vec<PerpEvent> = page.events.iter().map(to_perp_event).collect();
        let mut grace = UNBOUND_GRACE;
        loop {
            match self
                .ledger
                .apply_events(self.target, self.engine_id, events.clone())
                .await
            {
                Ok(response) => match response.outcome {
                    PerpOutcome::Ingested {
                        applied, skipped, ..
                    } => {
                        self.stats.applied += u64::from(applied);
                        self.stats.skipped += u64::from(skipped);
                        self.cursor = page.next_after.or(page.last_event_id).or(self.cursor);
                        return;
                    }
                    PerpOutcome::Rejected {
                        code: PerpErrorCode::UnknownSequence,
                    } if !grace.is_zero() => {
                        self.stats.unbound_retries += 1;
                        sleep(UNBOUND_RETRY).await;
                        grace = grace.saturating_sub(UNBOUND_RETRY);
                    }
                    PerpOutcome::Rejected { code } => {
                        self.stats.failures += 1;
                        warn!(
                            target = self.target,
                            cursor = ?self.cursor,
                            ?code,
                            "perp ingestor page rejected"
                        );
                        return;
                    }
                    other => {
                        self.stats.failures += 1;
                        warn!(
                            target = self.target,
                            ?other,
                            "unexpected perp ingestor response"
                        );
                        return;
                    }
                },
                Err(error) => {
                    self.stats.failures += 1;
                    warn!(%error, target = self.target, "perp ingestor ledger apply failed");
                    sleep(self.poll).await;
                    return;
                }
            }
        }
    }
}

fn to_perp_event(event: &MatchEvent) -> PerpEvent {
    PerpEvent {
        event_id: event.event_id,
        kind: match event.kind {
            MatchEventKind::Fill => PerpEventKind::Fill,
            MatchEventKind::Rested => PerpEventKind::Rested,
            MatchEventKind::Cancelled => PerpEventKind::Cancelled,
            MatchEventKind::Triggered => PerpEventKind::Triggered,
            MatchEventKind::Expired => PerpEventKind::Expired,
            MatchEventKind::Rejected => PerpEventKind::Rejected,
            MatchEventKind::Amended => PerpEventKind::Amended,
        },
        order_sequence: event.order_sequence,
        counterparty_sequence: event.counterparty_sequence,
        side: match event.side {
            OrderSide::Buy => crate::types::OrderSide::Buy,
            OrderSide::Sell => crate::types::OrderSide::Sell,
        },
        price: event.price,
        volume: event.volume,
        notional: event.quote_volume,
        taker_fee: event.taker_fee,
        maker_fee: event.maker_fee,
    }
}

/// Parses `target=engine_id=instrument` style ingestor arguments.
pub fn parse_target(value: &str) -> Result<(TargetId, u64, u32), String> {
    let mut parts = value.split('=');
    let target = parts
        .next()
        .ok_or_else(|| "target must be target=engine_id=instrument".to_string())?
        .parse::<u64>()
        .map_err(|error| format!("invalid target: {error}"))?;
    let engine_id = parts
        .next()
        .ok_or_else(|| "target must be target=engine_id=instrument".to_string())?
        .parse::<u64>()
        .map_err(|error| format!("invalid engine id: {error}"))?;
    let instrument = parts
        .next()
        .ok_or_else(|| "target must be target=engine_id=instrument".to_string())?
        .parse::<u32>()
        .map_err(|error| format!("invalid instrument: {error}"))?;
    if parts.next().is_some() {
        return Err("target must be target=engine_id=instrument".to_string());
    }
    Ok((target, engine_id, instrument))
}

/// The ingestor verifies that the configured target matches the replicated
/// instrument before consuming events.
/// Runs many per-target ingestors in one process. Each target keeps its own
/// persisted cursor and engine connection; ticks are bounded so a 1,000-target
/// process does not open 1,000 simultaneous long-poll calls in one burst.
pub struct PerpIngestorSet {
    ingestors: Vec<PerpIngestor>,
    max_inflight: usize,
}

impl PerpIngestorSet {
    pub fn new(ingestors: Vec<PerpIngestor>) -> Self {
        Self {
            ingestors,
            max_inflight: 256,
        }
    }

    pub fn with_max_inflight(mut self, max_inflight: usize) -> Self {
        self.max_inflight = max_inflight.clamp(1, 4096);
        self
    }

    pub fn len(&self) -> usize {
        self.ingestors.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ingestors.is_empty()
    }

    pub fn cursors(&self) -> Vec<(TargetId, Option<EventId>)> {
        self.ingestors
            .iter()
            .map(|ingestor| (ingestor.target(), ingestor.cursor()))
            .collect()
    }

    pub fn stats(&self) -> IngestStats {
        let mut total = IngestStats::default();
        for ingestor in &self.ingestors {
            let stats = ingestor.stats();
            total.pages = total.pages.saturating_add(stats.pages);
            total.events = total.events.saturating_add(stats.events);
            total.applied = total.applied.saturating_add(stats.applied);
            total.skipped = total.skipped.saturating_add(stats.skipped);
            total.failures = total.failures.saturating_add(stats.failures);
            total.unbound_retries = total.unbound_retries.saturating_add(stats.unbound_retries);
        }
        total
    }

    pub async fn start(&mut self, at_tail_if_empty: bool) -> Result<(), IngestError> {
        for ingestor in &mut self.ingestors {
            ingestor.start(at_tail_if_empty).await?;
        }
        Ok(())
    }

    pub async fn tick_all(&mut self) {
        let max_inflight = self.max_inflight;
        for chunk in self.ingestors.chunks_mut(max_inflight) {
            futures::future::join_all(chunk.iter_mut().map(|ingestor| ingestor.tick())).await;
        }
    }

    pub async fn run_until<F>(&mut self, shutdown: F)
    where
        F: Future<Output = ()>,
    {
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                _ = &mut shutdown => break,
                _ = self.tick_all() => {}
            }
        }
    }
}

pub async fn verify_instrument(
    ledger: &PerpLedgerClient,
    instrument: u32,
    target: TargetId,
) -> Result<(), IngestError> {
    let Some(spec) = ledger
        .instrument(instrument)
        .await
        .map_err(IngestError::Ledger)?
    else {
        return Err(IngestError::Config(format!(
            "instrument {instrument} is not configured"
        )));
    };
    if spec.target != target {
        return Err(IngestError::Config(format!(
            "instrument {instrument} targets {} but the ingestor is configured for {target}",
            spec.target
        )));
    }
    Ok(())
}
