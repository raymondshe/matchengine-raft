//! Ordered delivery event ingestor.
//!
//! Consumes the engine's replicated `MatchEvent` log over the gRPC
//! `MatchEngineApi.Events` RPC and appends `ApplyDeliveryEvents` pages to the
//! delivery ledger. The ledger's `(target, log_index, ordinal)` dedupe and the
//! persisted engine cursor make a restart/retry safe.
//!
//! One process can run a single target or a [`DeliveryIngestorSet`] of many
//! targets. Each target keeps its own persisted cursor and runs its own tick
//! loop behind a shared semaphore, so a target waiting for a dispatcher bind
//! cannot stall another target. The event page is retried while a just-placed
//! sequence is unbound, then the page advances only after the ledger accepts it.

use std::fmt;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use futures::Future;
use futures::StreamExt;
use matchengine_ledger_kit::grpc_client::GrpcClientProfile;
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
use matchengine_service::Backoff;
use matchengine_service::FailureLog;
use tokio::time::sleep;
use tonic::Status;
use tonic::transport::Channel;
use tracing::info;
use tracing::warn;

use crate::client::ClientError;
use crate::client::DeliveryLedgerClient;
use crate::types::DeliveryCommand;
use crate::types::DeliveryErrorCode;
use crate::types::DeliveryEvent;
use crate::types::DeliveryEventKind;
use crate::types::DeliveryOutcome;
use crate::types::TargetId;

const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const ENGINE_CLIENT_ATTEMPTS: usize = 3;
const UNBOUND_RETRY: Duration = Duration::from_micros(250);
const UNBOUND_RETRY_MAX: Duration = Duration::from_millis(250);
const UNBOUND_GRACE: Duration = Duration::from_secs(5);
const WORKER_LOG_INTERVAL: Duration = Duration::from_secs(30);
const WORKER_RECONNECT_BACKOFF_MAX: Duration = Duration::from_secs(2);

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
    pub halted: bool,
}

struct EngineEventClient {
    http_addr: String,
    client: MatchEngineApiClient<Channel>,
}

struct EngineEventsState {
    seed_http_addr: String,
    current: EngineEventClient,
}

/// Leader-aware gRPC client for the engine event log.
///
/// A long-lived `tonic` channel stays bound to the endpoint it first reached,
/// even when the Kubernetes leader Service moves or an in-cluster Raft leader
/// changes. The client therefore follows the `leader-addr` metadata returned
/// by follower `FailedPrecondition` statuses and rebuilds the channel back to
/// its configured seed address after transport failures.
#[derive(Clone)]
pub struct EngineEvents {
    state: Arc<Mutex<EngineEventsState>>,
}

fn engine_event_client(http_addr: &str) -> Result<MatchEngineApiClient<Channel>, IngestError> {
    let grpc_addr =
        raft_addr_from_http(http_addr).map_err(|error| IngestError::Config(error.to_string()))?;
    let endpoint = GrpcClientProfile::default()
        .with_request_timeout(RPC_TIMEOUT)
        .endpoint(&grpc_addr)
        .map_err(IngestError::Config)?;
    Ok(MatchEngineApiClient::new(endpoint.connect_lazy())
        .max_decoding_message_size(MAX_MESSAGE_SIZE)
        .max_encoding_message_size(MAX_MESSAGE_SIZE))
}

fn engine_leader_hint(status: &Status) -> (Option<u64>, Option<String>) {
    let id = status
        .metadata()
        .get("leader-id")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok());
    let addr = status
        .metadata()
        .get("leader-addr")
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned);
    (id, addr)
}

fn is_transport_status(status: &Status) -> bool {
    matches!(
        status.code(),
        tonic::Code::Unavailable
            | tonic::Code::Cancelled
            | tonic::Code::Unknown
            | tonic::Code::DeadlineExceeded
    )
}

impl EngineEvents {
    pub fn connect(http_addr: &str) -> Result<Self, IngestError> {
        let client = engine_event_client(http_addr)?;
        Ok(Self {
            state: Arc::new(Mutex::new(EngineEventsState {
                seed_http_addr: http_addr.to_string(),
                current: EngineEventClient {
                    http_addr: http_addr.to_string(),
                    client,
                },
            })),
        })
    }

    fn current_client(&self) -> (String, MatchEngineApiClient<Channel>) {
        let state = self.state.lock().expect("engine events client lock");
        (
            state.current.http_addr.clone(),
            state.current.client.clone(),
        )
    }

    fn set_client(&self, http_addr: &str) -> Result<(), IngestError> {
        let client = engine_event_client(http_addr)?;
        let mut state = self.state.lock().expect("engine events client lock");
        state.current = EngineEventClient {
            http_addr: http_addr.to_string(),
            client,
        };
        Ok(())
    }

    fn reset_to_seed(&self) {
        let seed = {
            let state = self.state.lock().expect("engine events client lock");
            state.seed_http_addr.clone()
        };
        if let Err(error) = self.set_client(&seed) {
            warn!(%error, seed = %seed, "could not recreate engine event client");
        }
    }

    pub async fn events(
        &self,
        after: Option<EventId>,
        limit: usize,
        wait_ms: u64,
    ) -> Result<EventsResponse, IngestError> {
        let query = EventsQuery {
            after_log_index: after.map(|event| event.log_index),
            after_ordinal: after.map(|event| event.ordinal),
            limit: Some(limit.clamp(1, 1000) as u32),
            wait_ms: Some(wait_ms.min(1000) as u32),
        };
        let mut last_error = None;
        for _ in 0..ENGINE_CLIENT_ATTEMPTS {
            let (http_addr, mut client) = self.current_client();
            let status = match tokio::time::timeout(RPC_TIMEOUT, client.events(query)).await {
                Err(_) => {
                    self.reset_to_seed();
                    return Err(IngestError::Engine("engine events timed out".to_string()));
                }
                Ok(Ok(response)) => {
                    let response = response.into_inner();
                    return postcard::from_bytes(&response.payload).map_err(|error| {
                        IngestError::Engine(format!("decode event page: {error}"))
                    });
                }
                Ok(Err(status)) => status,
            };
            if status.code() == tonic::Code::FailedPrecondition {
                let (leader_id, leader_addr) = engine_leader_hint(&status);
                if let Some(leader_addr) = leader_addr
                    && leader_addr != http_addr
                {
                    self.set_client(&leader_addr)?;
                    info!(
                        from = %http_addr,
                        to = %leader_addr,
                        leader_id = ?leader_id,
                        "delivery ingestor followed engine leader redirect"
                    );
                    last_error = Some(IngestError::Engine(status.to_string()));
                    continue;
                }
                return Err(IngestError::Engine(status.to_string()));
            }
            if is_transport_status(&status) {
                last_error = Some(IngestError::Engine(status.to_string()));
                self.reset_to_seed();
                continue;
            }
            return Err(IngestError::Engine(status.to_string()));
        }
        Err(last_error.unwrap_or_else(|| {
            IngestError::Engine("engine event client could not follow the leader".to_string())
        }))
    }

    pub async fn status(&self) -> Result<EventsStatus, IngestError> {
        let (_, mut client) = self.current_client();
        let response = tokio::time::timeout(RPC_TIMEOUT, client.events_status(Empty {}))
            .await
            .map_err(|_| IngestError::Engine("engine event status timed out".to_string()))?
            .map_err(|status| IngestError::Engine(status.to_string()))?
            .into_inner();
        postcard::from_bytes(&response.payload)
            .map_err(|error| IngestError::Engine(format!("decode event status: {error}")))
    }
}

pub struct DeliveryIngestor {
    ledger: DeliveryLedgerClient,
    engine: EngineEvents,
    target: TargetId,
    engine_id: u64,
    page_limit: usize,
    poll: Duration,
    unbound_grace: Duration,
    cursor: Option<EventId>,
    engine_failures: FailureLog,
    ledger_failures: FailureLog,
    retry_backoff: Backoff,
    stats: IngestStats,
}

impl DeliveryIngestor {
    pub fn new(
        ledger: DeliveryLedgerClient,
        engine: EngineEvents,
        target: TargetId,
        engine_id: u64,
        page_limit: usize,
        poll: Duration,
    ) -> Self {
        let retry_backoff = Backoff::new(
            poll.max(Duration::from_millis(25)),
            WORKER_RECONNECT_BACKOFF_MAX,
        );
        Self {
            ledger,
            engine,
            target,
            engine_id,
            page_limit: page_limit.clamp(1, 1000),
            poll,
            unbound_grace: UNBOUND_GRACE,
            cursor: None,
            engine_failures: FailureLog::new(WORKER_LOG_INTERVAL),
            ledger_failures: FailureLog::new(WORKER_LOG_INTERVAL),
            retry_backoff,
            stats: IngestStats::default(),
        }
    }

    pub fn with_unbound_grace(mut self, grace: Duration) -> Self {
        self.unbound_grace = grace;
        self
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
    /// cursor exists. A tail start is the safe default for a new target: old
    /// pre-intent engine orders are not applied to the delivery ledger.
    pub async fn start(&mut self, at_tail_if_empty: bool) -> Result<(), IngestError> {
        self.cursor = self.ledger.cursor(self.target, self.engine_id).await?;
        if self.cursor.is_none() && at_tail_if_empty {
            self.cursor = self.engine.status().await?.last_event_id;
        }
        if self
            .ledger
            .target_status(self.target)
            .await?
            .is_some_and(|status| status.close_only)
        {
            self.stats.halted = true;
            warn!(
                target = self.target,
                "delivery ingestor starts halted because the target is close-only"
            );
        }
        Ok(())
    }

    /// Sets an explicit first cursor. Useful for tests and a controlled replay
    /// from the oldest retained event.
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
        if self.stats.halted {
            match self.ledger.target_status(self.target).await {
                Ok(status) => {
                    if status.is_some_and(|status| status.close_only) {
                        sleep(self.poll).await;
                        return;
                    }
                    self.stats.halted = false;
                    warn!(
                        target = self.target,
                        "delivery ingestor resuming after target close-only was cleared"
                    );
                }
                Err(_) => {
                    sleep(self.poll).await;
                    return;
                }
            }
        }
        let page = match self
            .engine
            .events(self.cursor, self.page_limit, self.poll.as_millis() as u64)
            .await
        {
            Ok(page) => {
                if let Some(recovered) = self.engine_failures.succeed() {
                    info!(
                        target = self.target,
                        attempts = recovered.attempts,
                        elapsed_ms = recovered.elapsed_ms,
                        suppressed = recovered.suppressed,
                        "delivery ingestor engine read recovered"
                    );
                }
                page
            }
            Err(error) => {
                self.stats.failures += 1;
                if let Some(notice) = self.engine_failures.fail() {
                    warn!(
                        %error,
                        target = self.target,
                        attempts = notice.attempts,
                        elapsed_ms = notice.elapsed_ms,
                        suppressed = notice.suppressed,
                        "delivery ingestor could not read events; retrying with backoff"
                    );
                }
                sleep(self.retry_backoff.next_delay()).await;
                return;
            }
        };
        if page.events.is_empty() {
            self.retry_backoff.reset();
            if self.cursor.is_none() {
                self.cursor = page.last_event_id;
            }
            return;
        }
        if let (Some(cursor), Some(oldest)) = (self.cursor, page.oldest_event_id)
            && oldest > cursor
        {
            self.close_only(&format!(
                "ingestor cursor {cursor:?} is older than the retained event window starting at {oldest:?}"
            ))
            .await;
            return;
        }
        self.stats.pages += 1;
        self.stats.events += page.events.len() as u64;
        let events = Arc::new(
            page.events
                .iter()
                .map(to_delivery_event)
                .collect::<Vec<_>>(),
        );
        // One command per page: every unbound retry reuses this shared page
        // instead of cloning the events. `submit` encodes the command once per
        // attempt and the leader retry only clones the encoded bytes.
        let command = DeliveryCommand::ApplyDeliveryEvents {
            target: self.target,
            engine_id: self.engine_id,
            events,
        };
        let mut grace = self.unbound_grace;
        let mut retry = UNBOUND_RETRY;
        loop {
            match self.ledger.submit(&command).await {
                Ok(response) => match response.outcome {
                    DeliveryOutcome::Ingested {
                        applied, skipped, ..
                    } => {
                        self.stats.applied += u64::from(applied);
                        self.stats.skipped += u64::from(skipped);
                        self.cursor = page.next_after.or(page.last_event_id).or(self.cursor);
                        self.retry_backoff.reset();
                        if let Some(recovered) = self.ledger_failures.succeed() {
                            info!(
                                target = self.target,
                                attempts = recovered.attempts,
                                elapsed_ms = recovered.elapsed_ms,
                                suppressed = recovered.suppressed,
                                "delivery ingestor ledger apply recovered"
                            );
                        }
                        return;
                    }
                    DeliveryOutcome::Rejected {
                        code: DeliveryErrorCode::UnknownSequence,
                    } if !grace.is_zero() => {
                        self.stats.unbound_retries += 1;
                        let wait = retry.min(grace);
                        sleep(wait).await;
                        grace = grace.saturating_sub(wait);
                        retry = (retry * 2).min(UNBOUND_RETRY_MAX);
                    }
                    DeliveryOutcome::Rejected { code } => {
                        self.close_only(&format!(
                            "delivery ingestor page at cursor {:?} was rejected with {code:?}",
                            self.cursor
                        ))
                        .await;
                        return;
                    }
                    other => {
                        self.close_only(&format!(
                            "delivery ingestor saw an unexpected response at cursor {:?}: {other:?}",
                            self.cursor
                        ))
                        .await;
                        return;
                    }
                },
                Err(error) => {
                    self.stats.failures += 1;
                    if let Some(notice) = self.ledger_failures.fail() {
                        warn!(
                            %error,
                            target = self.target,
                            attempts = notice.attempts,
                            elapsed_ms = notice.elapsed_ms,
                            suppressed = notice.suppressed,
                            "delivery ingestor ledger apply failed; retrying with backoff"
                        );
                    }
                    sleep(self.retry_backoff.next_delay()).await;
                    return;
                }
            }
        }
    }

    async fn close_only(&mut self, reason: &str) {
        self.stats.halted = true;
        self.stats.failures += 1;
        warn!(
            target = self.target,
            reason, "delivery ingestor moved target close-only"
        );
        if let Err(error) = self
            .ledger
            .set_target_status(self.target, true, reason)
            .await
        {
            warn!(%error, "could not set close-only target status");
        }
    }
}

fn to_delivery_event(event: &MatchEvent) -> DeliveryEvent {
    DeliveryEvent {
        event_id: event.event_id,
        kind: match event.kind {
            MatchEventKind::Fill => DeliveryEventKind::Fill,
            MatchEventKind::Rested => DeliveryEventKind::Rested,
            MatchEventKind::Cancelled => DeliveryEventKind::Cancelled,
            MatchEventKind::Triggered => DeliveryEventKind::Triggered,
            MatchEventKind::Expired => DeliveryEventKind::Expired,
            MatchEventKind::Rejected => DeliveryEventKind::Rejected,
            MatchEventKind::Amended => DeliveryEventKind::Amended,
        },
        order_sequence: event.order_sequence,
        counterparty_sequence: event.counterparty_sequence,
        previous_sequence: event.previous_sequence,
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

/// Runs an iterator of futures with at most `max_inflight` pending at once,
/// refilling a slot whenever one completes. Unlike chunked `join_all`, a future
/// that waits (for example a target in its unbound grace window) does not hold
/// back futures behind it.
async fn run_bounded<I, F, T>(mut items: I, max_inflight: usize)
where
    I: Iterator<Item = F>,
    F: Future<Output = T>,
{
    let max_inflight = max_inflight.max(1);
    let mut pending = futures::stream::FuturesUnordered::new();
    for _ in 0..max_inflight {
        let Some(item) = items.next() else {
            break;
        };
        pending.push(item);
    }
    while pending.next().await.is_some() {
        if let Some(item) = items.next() {
            pending.push(item);
        }
    }
}

/// Runs one target's tick loop with a shared permit budget. Each target has
/// its own loop, so a target sleeping in its unbound grace never blocks another
/// target's next tick; the semaphore still bounds long-poll calls in flight.
async fn run_slot_loop<T, F>(
    item: &mut T,
    permits: Arc<tokio::sync::Semaphore>,
    mut stop: tokio::sync::watch::Receiver<bool>,
    work: F,
) where
    F: for<'a> Fn(&'a mut T) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + 'a>>,
{
    loop {
        let permit = tokio::select! {
            _ = stop.wait_for(|stop| *stop) => break,
            permit = permits.clone().acquire_owned() => match permit {
                Ok(permit) => permit,
                Err(_) => break,
            },
        };
        tokio::select! {
            _ = stop.wait_for(|stop| *stop) => break,
            _ = work(item) => {}
        }
        drop(permit);
    }
}

/// Runs many per-target ingestors in one process. Each target keeps its own
/// persisted cursor and engine connection; ticks are bounded so a large target
/// set does not open one long-poll call per target in a burst.
pub struct DeliveryIngestorSet {
    ingestors: Vec<DeliveryIngestor>,
    max_inflight: usize,
}

impl DeliveryIngestorSet {
    pub fn new(ingestors: Vec<DeliveryIngestor>) -> Self {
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

    pub fn targets(&self) -> Vec<TargetId> {
        self.ingestors
            .iter()
            .map(|ingestor| ingestor.target())
            .collect()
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
            total.halted |= stats.halted;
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
        run_bounded(
            self.ingestors.iter_mut().map(|ingestor| ingestor.tick()),
            self.max_inflight,
        )
        .await;
    }

    pub async fn run_until<F>(&mut self, shutdown: F)
    where
        F: Future<Output = ()>,
    {
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let permits = Arc::new(tokio::sync::Semaphore::new(self.max_inflight));
        let mut tasks = tokio::task::JoinSet::new();
        for mut ingestor in self.ingestors.drain(..) {
            let permits = Arc::clone(&permits);
            let stop = stop_rx.clone();
            tasks.spawn(async move {
                run_slot_loop(&mut ingestor, permits, stop, |ingestor| {
                    Box::pin(ingestor.tick())
                })
                .await;
                ingestor
            });
        }
        shutdown.await;
        let _ = stop_tx.send(true);
        while let Some(result) = tasks.join_next().await {
            match result {
                Ok(ingestor) => self.ingestors.push(ingestor),
                Err(error) => warn!(%error, "delivery ingestor target task panicked"),
            }
        }
    }
}

/// The ingestor verifies that the configured target matches the replicated
/// contract before consuming events.
pub async fn verify_contract(
    ledger: &DeliveryLedgerClient,
    contract: u32,
    target: TargetId,
) -> Result<(), IngestError> {
    let Some(spec) = ledger.contract(contract).await? else {
        return Err(IngestError::Config(format!(
            "contract {contract} is not configured"
        )));
    };
    if spec.target != target {
        return Err(IngestError::Config(format!(
            "contract {contract} targets {} but the ingestor is configured for {target}",
            spec.target
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use matchengine_raft::order_book::Fixed;

    #[test]
    fn engine_leader_hint_reads_redirect_metadata() {
        let mut status = Status::failed_precondition("not leader");
        status
            .metadata_mut()
            .insert("leader-id", "7".parse().unwrap());
        status
            .metadata_mut()
            .insert("leader-addr", "127.0.0.1:21001".parse().unwrap());
        assert_eq!(
            engine_leader_hint(&status),
            (Some(7), Some("127.0.0.1:21001".to_string()))
        );
        assert!(is_transport_status(&Status::unavailable("transport")));
    }

    #[test]
    fn match_events_map_to_delivery_events() {
        let event = MatchEvent {
            event_id: EventId {
                log_index: 3,
                ordinal: 1,
            },
            kind: MatchEventKind::Fill,
            order_sequence: 7,
            side: OrderSide::Sell,
            counterparty_sequence: Some(8),
            previous_sequence: None,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(2),
            quote_volume: Fixed::from_units(200),
            volume_unit: matchengine_raft::order_book::VolumeUnit::Base,
            taker_fee_asset: None,
            maker_fee_asset: None,
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
            error: Default::default(),
            reason: None,
        };
        let mapped = to_delivery_event(&event);
        assert_eq!(mapped.event_id, event.event_id);
        assert_eq!(mapped.kind, DeliveryEventKind::Fill);
        assert_eq!(mapped.order_sequence, 7);
        assert_eq!(mapped.counterparty_sequence, Some(8));
        assert_eq!(mapped.side, crate::types::OrderSide::Sell);
        assert_eq!(mapped.notional, Fixed::from_units(200));
        assert_eq!(mapped.price, Fixed::from_units(100));
        assert_eq!(mapped.volume, Fixed::from_units(2));
    }

    #[tokio::test]
    async fn bounded_slots_refill_around_a_stalled_target() {
        use std::sync::Mutex;
        use std::time::Instant;

        let permits = Arc::new(tokio::sync::Semaphore::new(2));
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let start = Instant::now();
        let completions = Arc::new(Mutex::new(Vec::new()));
        let mut tasks = tokio::task::JoinSet::new();
        for index in 0..4 {
            let permits = Arc::clone(&permits);
            let stop = stop_rx.clone();
            let completions = Arc::clone(&completions);
            tasks.spawn(async move {
                let mut value = index;
                run_slot_loop(&mut value, permits, stop, move |_: &mut usize| {
                    let completions = Arc::clone(&completions);
                    Box::pin(async move {
                        if index == 0 {
                            tokio::time::sleep(Duration::from_millis(250)).await;
                        } else {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                        completions
                            .lock()
                            .unwrap()
                            .push((index, start.elapsed().as_millis()));
                    })
                })
                .await;
            });
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
        let observed = completions.lock().unwrap().clone();
        assert!(
            observed
                .iter()
                .any(|(index, elapsed)| *index != 0 && *elapsed < 200),
            "later targets waited for the stalled target: {observed:?}"
        );
        let _ = stop_tx.send(true);
        while tasks.join_next().await.is_some() {}
    }
}
