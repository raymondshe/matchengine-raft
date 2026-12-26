//! Ordered perp event ingestor.
//!
//! Consumes the engine's replicated `MatchEvent` log over the gRPC
//! `MatchEngineApi.Events` RPC and appends `ApplyPerpEvents` pages to the perp
//! ledger. The ledger's `(target, log_index, ordinal)` dedupe and the
//! persisted engine cursor make a restart/retry safe.
//!
//! One process can run a single target or a [`PerpIngestorSet`] of many
//! targets. Each target keeps its own persisted cursor and runs its own tick
//! loop behind a shared semaphore, so a target waiting for a dispatcher bind
//! cannot stall another target. The event page is retried while a just-placed
//! sequence is unbound, then the page advances only after the ledger accepts it.

use std::collections::BTreeMap;
use std::collections::HashMap;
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
use crate::client::PerpLedgerClient;
use crate::types::PerpCommand;
use crate::types::PerpErrorCode;
use crate::types::PerpEvent;
use crate::types::PerpEventKind;
use crate::types::PerpOutcome;
use crate::types::PerpPosting;
use crate::types::PostingRole;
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
                        "perp ingestor followed engine leader redirect"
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

pub struct PerpIngestor {
    ledger: PerpLedgerClient,
    engine: EngineEvents,
    target: TargetId,
    engine_id: u64,
    page_limit: usize,
    poll: Duration,
    cursor: Option<EventId>,
    engine_failures: FailureLog,
    ledger_failures: FailureLog,
    retry_backoff: Backoff,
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
            cursor: None,
            engine_failures: FailureLog::new(WORKER_LOG_INTERVAL),
            ledger_failures: FailureLog::new(WORKER_LOG_INTERVAL),
            retry_backoff,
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
        if self
            .ledger
            .target_status(self.target)
            .await?
            .is_some_and(|status| status.close_only)
        {
            self.stats.halted = true;
            warn!(
                target = self.target,
                "perp ingestor starts halted because the target is close-only"
            );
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
        if self.stats.halted {
            sleep(self.poll).await;
            return;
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
                        "perp ingestor engine read recovered"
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
                        "perp ingestor could not read events; retrying with backoff"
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
        let events = std::sync::Arc::new(page.events.iter().map(to_perp_event).collect::<Vec<_>>());
        // One command per page: every unbound retry reuses this shared page
        // instead of cloning the events. `submit` encodes the command once per
        // attempt and the leader retry only clones the encoded bytes.
        let command = PerpCommand::ApplyPerpEvents {
            target: self.target,
            engine_id: self.engine_id,
            events,
        };
        let mut grace = UNBOUND_GRACE;
        let mut retry = UNBOUND_RETRY;
        loop {
            match self.ledger.submit(&command).await {
                Ok(response) => match response.outcome {
                    PerpOutcome::Ingested {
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
                                "perp ingestor ledger apply recovered"
                            );
                        }
                        return;
                    }
                    PerpOutcome::Rejected {
                        code: PerpErrorCode::UnknownSequence,
                    } if !grace.is_zero() => {
                        self.stats.unbound_retries += 1;
                        let wait = retry.min(grace);
                        sleep(wait).await;
                        grace = grace.saturating_sub(wait);
                        retry = (retry * 2).min(UNBOUND_RETRY_MAX);
                    }
                    PerpOutcome::Rejected { code } => {
                        self.close_only(&format!(
                            "perp ingestor page at cursor {:?} was rejected with {code:?}",
                            self.cursor
                        ))
                        .await;
                        return;
                    }
                    other => {
                        self.close_only(&format!(
                            "perp ingestor saw an unexpected response at cursor {:?}: {other:?}",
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
                            "perp ingestor ledger apply failed; retrying with backoff"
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
            reason, "perp ingestor moved target close-only"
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
    permits: std::sync::Arc<tokio::sync::Semaphore>,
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
        // A target waiting out its unbound grace occupies one slot, not the
        // whole 256-target chunk.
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
        let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(self.max_inflight));
        let mut tasks = tokio::task::JoinSet::new();
        for mut ingestor in self.ingestors.drain(..) {
            let permits = std::sync::Arc::clone(&permits);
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
                Err(error) => warn!(%error, "perp ingestor target task panicked"),
            }
        }
    }
}

/// One perp cell the router can post into. A cell is an independent perp Raft
/// group; `cell = 0` is the one-cell deployment.
#[derive(Clone)]
pub struct RouterCell {
    pub cell: u32,
    pub ledger: PerpLedgerClient,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RouterStats {
    pub pages: u64,
    pub events: u64,
    pub events_applied: u64,
    pub postings: u64,
    pub cross_cell: u64,
    pub skipped: u64,
    pub failures: u64,
    pub unbound_retries: u64,
    pub bindings_pruned: u64,
    pub halted: bool,
}

#[derive(Debug, Clone)]
enum RouterOp {
    /// Same-cell events keep the atomic two-sided fill path.
    Events(Vec<PerpEvent>),
    /// One cell's side of a cross-cell fill or lifecycle event.
    Postings(Vec<PerpPosting>),
}

fn push_event(ops: &mut BTreeMap<u32, Vec<RouterOp>>, cell: u32, event: PerpEvent) {
    let list = ops.entry(cell).or_default();
    if let Some(RouterOp::Events(events)) = list.last_mut() {
        events.push(event);
    } else {
        list.push(RouterOp::Events(vec![event]));
    }
}

fn push_posting(ops: &mut BTreeMap<u32, Vec<RouterOp>>, cell: u32, posting: PerpPosting) {
    let list = ops.entry(cell).or_default();
    if let Some(RouterOp::Postings(postings)) = list.last_mut() {
        postings.push(posting);
    } else {
        list.push(RouterOp::Postings(vec![posting]));
    }
}

fn posting_for(
    event: &PerpEvent,
    sequence: u64,
    fee: matchengine_raft::order_book::Fixed,
    role: PostingRole,
) -> PerpPosting {
    PerpPosting {
        event_id: event.event_id,
        kind: event.kind,
        order_sequence: sequence,
        counterparty_sequence: event.counterparty_sequence,
        previous_sequence: event.previous_sequence,
        side: event.side,
        price: event.price,
        volume: event.volume,
        notional: event.notional,
        fee,
        role,
    }
}

/// Splits one engine page into per-cell work. A fill whose taker and maker
/// belong to the same cell stays an `ApplyPerpEvents` page; a cross-cell fill
/// becomes one posting in each cell. Returns the first unbound sequence so the
/// caller can wait out the dispatcher's bind race.
fn route_page(
    events: &[PerpEvent],
    bindings: &HashMap<u64, crate::types::RouterBinding>,
    overrides: &mut HashMap<u64, u32>,
) -> Result<BTreeMap<u32, Vec<RouterOp>>, u64> {
    let cell_for = |sequence: u64, overrides: &HashMap<u64, u32>| {
        overrides
            .get(&sequence)
            .copied()
            .or_else(|| bindings.get(&sequence).map(|binding| binding.cell))
    };
    let mut ops: BTreeMap<u32, Vec<RouterOp>> = BTreeMap::new();
    for event in events {
        match event.kind {
            PerpEventKind::Fill => {
                let taker =
                    cell_for(event.order_sequence, overrides).ok_or(event.order_sequence)?;
                let maker_sequence = event.counterparty_sequence.ok_or(event.order_sequence)?;
                let maker = cell_for(maker_sequence, overrides).ok_or(maker_sequence)?;
                if taker == maker {
                    push_event(&mut ops, taker, *event);
                } else {
                    let mut taker_posting = posting_for(
                        event,
                        event.order_sequence,
                        event.taker_fee,
                        PostingRole::Taker,
                    );
                    taker_posting.counterparty_sequence = Some(maker_sequence);
                    let mut maker_posting =
                        posting_for(event, maker_sequence, event.maker_fee, PostingRole::Maker);
                    maker_posting.counterparty_sequence = Some(event.order_sequence);
                    push_posting(&mut ops, taker, taker_posting);
                    push_posting(&mut ops, maker, maker_posting);
                }
            }
            PerpEventKind::Amended => {
                // The dispatcher binds the re-priced sequence immediately after
                // the engine amend. Prefer that new binding: the old sequence is
                // removed from `sequence_orders` by the same bind, so routing the
                // amendment through the old sequence would be rejected as
                // unknown. Before the bind lands, route through the old
                // binding, but keep both sequences on the posting so the cell
                // can still record the new binding when it applies the amend.
                let cell = if let Some(cell) = cell_for(event.order_sequence, overrides) {
                    cell
                } else if let Some(previous) = event
                    .previous_sequence
                    .and_then(|sequence| cell_for(sequence, overrides))
                {
                    previous
                } else {
                    // The ledger state machine ignores an amendment for an
                    // order it never bound; do not stall the target on one.
                    continue;
                };
                // A fill for the amended sequence can appear later in the same
                // page, before this amendment has updated the replicated
                // binding log. Track it for the remainder of this page.
                overrides.insert(event.order_sequence, cell);
                let posting = posting_for(
                    event,
                    event.order_sequence,
                    matchengine_raft::order_book::Fixed::ZERO,
                    PostingRole::Taker,
                );
                push_posting(&mut ops, cell, posting);
            }
            PerpEventKind::Rejected if cell_for(event.order_sequence, overrides).is_none() => {
                // Unbound rejections (an order refused at intake, or a refused
                // cancel/amend whose request sequence was never bound) have no
                // ledger state to update. The single-cell path tolerates them;
                // a multi-cell router must not stall or close the target on a
                // binding that will never appear.
            }
            _ => {
                let cell = cell_for(event.order_sequence, overrides).ok_or(event.order_sequence)?;
                let posting = posting_for(
                    event,
                    event.order_sequence,
                    matchengine_raft::order_book::Fixed::ZERO,
                    PostingRole::Taker,
                );
                push_posting(&mut ops, cell, posting);
            }
        }
    }
    Ok(ops)
}

/// Returns the cell's commands and how many non-empty postings they carry.
///
/// A non-empty `ApplyPerpPostings` advances the durable cursor only to its own
/// last posting. The final empty `ApplyPerpPostings` advances the cell to the
/// page boundary after every local op; advancing a non-empty postings batch to
/// the whole-page cursor would make a later same-cell `ApplyPerpEvents` in the
/// same batch look out-of-order and skip its fills.
fn router_commands(
    target: TargetId,
    engine_id: u64,
    cursor: EventId,
    ops: Vec<RouterOp>,
) -> (Vec<PerpCommand>, usize) {
    let mut commands = Vec::with_capacity(ops.len() + 1);
    let mut posted = 0;
    for op in ops {
        match op {
            RouterOp::Events(events) => commands.push(PerpCommand::ApplyPerpEvents {
                target,
                engine_id,
                events: std::sync::Arc::new(events),
            }),
            RouterOp::Postings(postings) => {
                posted += postings.len();
                let postings_cursor = postings.last().map_or(cursor, |posting| posting.event_id);
                commands.push(PerpCommand::ApplyPerpPostings {
                    target,
                    engine_id,
                    cursor: postings_cursor,
                    postings,
                });
            }
        }
    }
    commands.push(PerpCommand::ApplyPerpPostings {
        target,
        engine_id,
        cursor,
        postings: Vec::new(),
    });
    (commands, posted)
}

fn page_rejection(responses: &[crate::types::PerpResponse]) -> Option<PerpErrorCode> {
    for response in responses {
        match &response.outcome {
            PerpOutcome::Ingested { .. } | PerpOutcome::PostingsIngested { .. } => {}
            PerpOutcome::Rejected { code } => return Some(*code),
            _ => return Some(PerpErrorCode::InvalidOrder),
        }
    }
    None
}

/// D21 sequence→cell router. One router consumes each engine symbol stream
/// once, resolves every order sequence through the replicated binding logs of
/// all cells, and applies same-cell pages atomically or cross-cell fills as two
/// idempotent postings. The anchor cell's engine cursor is the router cursor;
/// every cell advances to the same page boundary.
pub struct PerpRouter {
    engine: EngineEvents,
    cells: Vec<RouterCell>,
    target: TargetId,
    engine_id: u64,
    page_limit: usize,
    poll: Duration,
    unbound_grace: Duration,
    unbound_retry: Duration,
    cell_concurrency: usize,
    cursor: Option<EventId>,
    cell_cursors: Vec<Option<EventId>>,
    binding_cursors: Vec<u64>,
    bindings: HashMap<u64, crate::types::RouterBinding>,
    /// Per-cell append order of retained bindings, used to prune the map by
    /// the replicated watermark without scanning every binding each tick.
    binding_log: Vec<std::collections::VecDeque<crate::types::RouterBinding>>,
    engine_failures: FailureLog,
    ledger_failures: FailureLog,
    retry_backoff: Backoff,
    stats: RouterStats,
}

impl PerpRouter {
    pub fn new(
        engine: EngineEvents,
        cells: Vec<RouterCell>,
        target: TargetId,
        engine_id: u64,
        page_limit: usize,
        poll: Duration,
    ) -> Result<Self, IngestError> {
        if cells.is_empty() {
            return Err(IngestError::Config(
                "router needs at least one perp cell".to_string(),
            ));
        }
        let mut seen = HashMap::new();
        for cell in &cells {
            if seen.insert(cell.cell, ()).is_some() {
                return Err(IngestError::Config(format!(
                    "duplicate router cell {}",
                    cell.cell
                )));
            }
        }
        let cell_count = seen.len();
        Ok(Self {
            engine,
            page_limit: page_limit.clamp(1, 1000),
            cells,
            target,
            engine_id,
            poll,
            unbound_grace: UNBOUND_GRACE,
            unbound_retry: UNBOUND_RETRY,
            cell_concurrency: 16,
            cursor: None,
            cell_cursors: vec![None; cell_count],
            binding_cursors: vec![0; cell_count],
            bindings: HashMap::new(),
            binding_log: (0..cell_count)
                .map(|_| std::collections::VecDeque::new())
                .collect(),
            engine_failures: FailureLog::new(WORKER_LOG_INTERVAL),
            ledger_failures: FailureLog::new(WORKER_LOG_INTERVAL),
            retry_backoff: Backoff::new(
                poll.max(Duration::from_millis(25)),
                WORKER_RECONNECT_BACKOFF_MAX,
            ),
            stats: RouterStats::default(),
        })
    }

    /// Bounds how long a page waits for the dispatcher's bind before the
    /// target is moved close-only. Production keeps the 5 s default; tests
    /// use a short window.
    pub fn with_unbound_grace(mut self, grace: Duration) -> Self {
        self.unbound_grace = grace.clamp(Duration::from_millis(1), Duration::from_secs(300));
        self.unbound_retry = self.unbound_retry.min(self.unbound_grace);
        self
    }

    /// Bounds how many cell writes one routed page may issue concurrently.
    pub fn with_cell_concurrency(mut self, concurrency: usize) -> Self {
        self.cell_concurrency = concurrency.clamp(1, 256);
        self
    }

    /// The effective engine page limit after clamping.
    pub fn page_limit(&self) -> usize {
        self.page_limit
    }

    pub fn stats(&self) -> RouterStats {
        self.stats
    }

    pub fn cursor(&self) -> Option<EventId> {
        self.cursor
    }

    pub async fn start(&mut self, at_tail_if_empty: bool) -> Result<(), IngestError> {
        let mut cursors = Vec::with_capacity(self.cells.len());
        for cell in &self.cells {
            cursors.push(cell.ledger.cursor(self.target, self.engine_id).await?);
        }
        // A crash can leave one cell one page ahead of the others because the
        // router applies cells sequentially. Resume from the minimum cursor
        // and skip pages a cell already applied; its cursor only advances after
        // a fully successful local apply, so skipping is safe. A newly added
        // shard with no cursor replays from the anchor cursor with empty
        // postings until it catches up.
        self.cell_cursors = cursors;
        self.cursor = self.cell_cursors.iter().flatten().min().copied();
        if self.cursor.is_none() && at_tail_if_empty {
            self.cursor = self.engine.status().await?.last_event_id;
        }
        for cell in &self.cells {
            if cell
                .ledger
                .target_status(self.target)
                .await?
                .is_some_and(|status| status.close_only)
            {
                self.stats.halted = true;
                warn!(
                    target = self.target,
                    cell = cell.cell,
                    "perp router starts halted because the target is close-only"
                );
            }
        }
        self.refresh_bindings().await?;
        Ok(())
    }

    async fn refresh_bindings(&mut self) -> Result<(), IngestError> {
        for index in 0..self.cells.len() {
            loop {
                let page = self.cells[index]
                    .ledger
                    .binding_page(self.binding_cursors[index], 8192)
                    .await?;
                let watermark = page.watermark;
                let page_len = page.bindings.len();
                for binding in page.bindings {
                    self.binding_cursors[index] = self.binding_cursors[index].max(binding.seq);
                    if binding.target == self.target {
                        self.bindings.insert(binding.engine_sequence, binding);
                        self.binding_log[index].push_back(binding);
                    }
                }
                let pruned = self.prune_bindings(index, watermark);
                self.stats.bindings_pruned =
                    self.stats.bindings_pruned.saturating_add(pruned as u64);
                // Never re-read a range the replicated ledger has evicted.
                self.binding_cursors[index] = self.binding_cursors[index].max(watermark);
                if page_len == 0 || page_len < 8192 {
                    break;
                }
            }
        }
        Ok(())
    }

    /// Drops local bindings at or below the retained window watermark. A
    /// per-cell append log keeps this O(pruned) instead of scanning the map.
    fn prune_bindings(&mut self, index: usize, watermark: u64) -> usize {
        let mut pruned = 0;
        while let Some(front) = self.binding_log[index].front().copied() {
            if front.seq > watermark {
                break;
            }
            self.binding_log[index].pop_front();
            if self
                .bindings
                .get(&front.engine_sequence)
                .is_some_and(|binding| binding.seq == front.seq)
            {
                self.bindings.remove(&front.engine_sequence);
                pruned += 1;
            }
        }
        pruned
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
            sleep(self.poll).await;
            return;
        }
        if let Err(error) = self.refresh_bindings().await {
            self.stats.failures += 1;
            if let Some(notice) = self.ledger_failures.fail() {
                warn!(
                    %error,
                    target = self.target,
                    attempts = notice.attempts,
                    elapsed_ms = notice.elapsed_ms,
                    suppressed = notice.suppressed,
                    "perp router could not read cell bindings; retrying with backoff"
                );
            }
            sleep(self.retry_backoff.next_delay()).await;
            return;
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
                        "perp router engine read recovered"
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
                        "perp router could not read events; retrying with backoff"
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
                "router cursor {cursor:?} is older than the retained event window starting at {oldest:?}"
            ))
            .await;
            return;
        }
        self.stats.pages += 1;
        self.stats.events += page.events.len() as u64;
        let Some(page_cursor) = page.next_after.or(page.last_event_id).or(self.cursor) else {
            return;
        };
        let events = std::sync::Arc::new(page.events.iter().map(to_perp_event).collect::<Vec<_>>());
        let mut grace = self.unbound_grace;
        let mut unbound_retry = self.unbound_retry;
        loop {
            let ops = if self.cells.len() == 1 {
                let mut ops = BTreeMap::new();
                for event in events.iter() {
                    push_event(&mut ops, self.cells[0].cell, *event);
                }
                Ok(ops)
            } else {
                let mut overrides = HashMap::new();
                route_page(events.as_slice(), &self.bindings, &mut overrides)
            };
            let ops = match ops {
                Ok(ops) => ops,
                Err(_) if !grace.is_zero() => {
                    self.stats.unbound_retries += 1;
                    let delay = unbound_retry.min(grace);
                    sleep(delay).await;
                    grace = grace.saturating_sub(delay);
                    unbound_retry = (unbound_retry * 2).min(UNBOUND_RETRY_MAX);
                    if let Err(error) = self.refresh_bindings().await {
                        self.stats.failures += 1;
                        if let Some(notice) = self.ledger_failures.fail() {
                            warn!(
                                %error,
                                target = self.target,
                                attempts = notice.attempts,
                                elapsed_ms = notice.elapsed_ms,
                                suppressed = notice.suppressed,
                                "perp router refresh failed"
                            );
                        }
                    }
                    continue;
                }
                Err(sequence) => {
                    self.close_only(&format!(
                        "router could not bind engine sequence {sequence} within the grace window"
                    ))
                    .await;
                    return;
                }
            };

            let mut work = Vec::with_capacity(self.cells.len());
            for (index, cell) in self.cells.iter().enumerate() {
                if self.cell_cursors[index].is_some_and(|cursor| cursor >= page_cursor) {
                    // This cell already applied the page (or is ahead of the
                    // router's replay cursor after a partial failure/restart).
                    continue;
                }
                let (commands, posted) = router_commands(
                    self.target,
                    self.engine_id,
                    page_cursor,
                    ops.get(&cell.cell).cloned().unwrap_or_default(),
                );
                work.push((index, cell.cell, commands, posted));
            }

            // Cells are independent Raft groups. Apply a page with bounded
            // concurrency instead of serializing every cell; a slow cell does
            // not delay the others. A partial success is safe because each
            // cell command is idempotent and its cursor records the page.
            let concurrency = self.cell_concurrency.min(work.len().max(1));
            let mut results = Vec::with_capacity(work.len());
            let mut stream = Box::pin(
                futures::stream::iter(work.into_iter().map(|(index, cell, commands, posted)| {
                    let ledger = self.cells[index].ledger.clone();
                    async move { (index, cell, posted, ledger.submit_batch(&commands).await) }
                }))
                .buffer_unordered(concurrency),
            );
            while let Some(result) = stream.next().await {
                results.push(result);
            }
            drop(stream);
            results.sort_by_key(|(index, _, _, _)| *index);

            let mut rejection = None;
            let mut transport_failure = None;
            for (index, cell, posted, result) in results {
                match result {
                    Ok(responses) => {
                        self.stats.postings += posted as u64;
                        for response in &responses {
                            if let PerpOutcome::Ingested { skipped, .. }
                            | PerpOutcome::PostingsIngested { skipped, .. } = &response.outcome
                            {
                                self.stats.skipped += u64::from(*skipped);
                            }
                        }
                        if let Some(code) = page_rejection(&responses) {
                            if rejection.is_none() {
                                rejection = Some((cell, code));
                            }
                            continue;
                        }
                        self.cell_cursors[index] = Some(page_cursor);
                    }
                    Err(error) => {
                        if transport_failure.is_none() {
                            transport_failure = Some((cell, error));
                        }
                    }
                }
            }
            if let Some((cell, error)) = transport_failure {
                self.stats.failures += 1;
                if let Some(notice) = self.ledger_failures.fail() {
                    warn!(
                        cell,
                        %error,
                        target = self.target,
                        attempts = notice.attempts,
                        elapsed_ms = notice.elapsed_ms,
                        suppressed = notice.suppressed,
                        "perp router cell apply failed; retrying with backoff"
                    );
                }
                sleep(self.retry_backoff.next_delay()).await;
                return;
            }
            if let Some((cell, code)) = rejection {
                if code == PerpErrorCode::UnknownSequence && !grace.is_zero() {
                    self.stats.unbound_retries += 1;
                    let delay = unbound_retry.min(grace);
                    sleep(delay).await;
                    grace = grace.saturating_sub(delay);
                    unbound_retry = (unbound_retry * 2).min(UNBOUND_RETRY_MAX);
                    if let Err(error) = self.refresh_bindings().await {
                        self.stats.failures += 1;
                        if let Some(notice) = self.ledger_failures.fail() {
                            warn!(
                                %error,
                                target = self.target,
                                attempts = notice.attempts,
                                elapsed_ms = notice.elapsed_ms,
                                suppressed = notice.suppressed,
                                "perp router refresh failed"
                            );
                        }
                    }
                    continue;
                }
                self.close_only(&format!(
                    "router cell {cell} rejected the page with {code:?}"
                ))
                .await;
                return;
            }
            if self.cells.len() > 1 {
                let cross_cell = events
                    .iter()
                    .filter(|event| event.kind == PerpEventKind::Fill)
                    .filter(|event| {
                        event.counterparty_sequence.is_some_and(|maker| {
                            self.bindings.get(&event.order_sequence) != self.bindings.get(&maker)
                        })
                    })
                    .count() as u64;
                self.stats.cross_cell += cross_cell;
            }
            self.stats.events_applied += events.len() as u64;
            self.cursor = Some(page_cursor);
            self.retry_backoff.reset();
            if let Some(recovered) = self.ledger_failures.succeed() {
                info!(
                    target = self.target,
                    attempts = recovered.attempts,
                    elapsed_ms = recovered.elapsed_ms,
                    suppressed = recovered.suppressed,
                    "perp router ledger apply recovered"
                );
            }
            return;
        }
    }

    async fn close_only(&mut self, reason: &str) {
        self.stats.halted = true;
        self.stats.failures += 1;
        warn!(
            target = self.target,
            reason, "perp router moved target close-only"
        );
        for cell in &self.cells {
            if let Err(error) = cell
                .ledger
                .set_target_status(self.target, true, reason)
                .await
            {
                warn!(cell = cell.cell, %error, "could not set close-only target status");
            }
        }
    }
}

/// Runs many per-target routers with bounded concurrency.
pub struct RouterSet {
    routers: Vec<PerpRouter>,
    max_inflight: usize,
}

impl RouterSet {
    pub fn new(routers: Vec<PerpRouter>) -> Self {
        Self {
            routers,
            max_inflight: 256,
        }
    }

    pub fn with_max_inflight(mut self, max_inflight: usize) -> Self {
        self.max_inflight = max_inflight.clamp(1, 1024);
        self
    }

    pub fn len(&self) -> usize {
        self.routers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.routers.is_empty()
    }

    pub fn cursors(&self) -> Vec<(TargetId, Option<EventId>)> {
        self.routers
            .iter()
            .map(|router| (router.target, router.cursor()))
            .collect()
    }

    pub fn stats(&self) -> RouterStats {
        let mut total = RouterStats::default();
        for router in &self.routers {
            let stats = router.stats();
            total.pages = total.pages.saturating_add(stats.pages);
            total.events = total.events.saturating_add(stats.events);
            total.events_applied = total.events_applied.saturating_add(stats.events_applied);
            total.postings = total.postings.saturating_add(stats.postings);
            total.cross_cell = total.cross_cell.saturating_add(stats.cross_cell);
            total.skipped = total.skipped.saturating_add(stats.skipped);
            total.failures = total.failures.saturating_add(stats.failures);
            total.unbound_retries = total.unbound_retries.saturating_add(stats.unbound_retries);
            total.bindings_pruned = total.bindings_pruned.saturating_add(stats.bindings_pruned);
            total.halted |= stats.halted;
        }
        total
    }

    pub async fn start(&mut self, at_tail_if_empty: bool) -> Result<(), IngestError> {
        for router in &mut self.routers {
            router.start(at_tail_if_empty).await?;
        }
        Ok(())
    }

    pub async fn tick_all(&mut self) {
        // Same slot-refill contract as the single-cell ingestor set.
        run_bounded(
            self.routers.iter_mut().map(|router| router.tick()),
            self.max_inflight,
        )
        .await;
    }

    pub async fn run_until<F>(&mut self, shutdown: F)
    where
        F: Future<Output = ()>,
    {
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(self.max_inflight));
        let mut tasks = tokio::task::JoinSet::new();
        for mut router in self.routers.drain(..) {
            let permits = std::sync::Arc::clone(&permits);
            let stop = stop_rx.clone();
            tasks.spawn(async move {
                run_slot_loop(&mut router, permits, stop, |router| Box::pin(router.tick())).await;
                router
            });
        }
        shutdown.await;
        let _ = stop_tx.send(true);
        while let Some(result) = tasks.join_next().await {
            match result {
                Ok(router) => self.routers.push(router),
                Err(error) => warn!(%error, "perp router target task panicked"),
            }
        }
    }
}

/// The ingestor verifies that the configured target matches the replicated
/// instrument before consuming events.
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

#[cfg(test)]
mod tests {
    use super::*;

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

    use crate::state::PerpState;
    use crate::types::FundingNotional;
    use crate::types::InstrumentSpec;
    use crate::types::MarginTier;
    use crate::types::OrderSide as PerpSide;
    use crate::types::OrderState;

    fn event(
        kind: PerpEventKind,
        order_sequence: u64,
        counterparty_sequence: Option<u64>,
        side: PerpSide,
        taker_fee: i128,
        maker_fee: i128,
    ) -> PerpEvent {
        PerpEvent {
            event_id: EventId {
                log_index: 7,
                ordinal: 0,
            },
            kind,
            order_sequence,
            counterparty_sequence,
            previous_sequence: None,
            side,
            price: matchengine_raft::order_book::Fixed::from_units(100),
            volume: matchengine_raft::order_book::Fixed::from_units(1),
            notional: matchengine_raft::order_book::Fixed::from_units(100),
            taker_fee: matchengine_raft::order_book::Fixed::from_units(taker_fee),
            maker_fee: matchengine_raft::order_book::Fixed::from_units(maker_fee),
        }
    }

    fn route_test(
        events: &[PerpEvent],
        bindings: &HashMap<u64, crate::types::RouterBinding>,
    ) -> Result<BTreeMap<u32, Vec<RouterOp>>, u64> {
        let mut overrides = HashMap::new();
        route_page(events, bindings, &mut overrides)
    }

    fn binding(engine_sequence: u64, cell: u32) -> crate::types::RouterBinding {
        crate::types::RouterBinding {
            target: 1,
            engine_sequence,
            order_id: u128::from(engine_sequence),
            user: 7,
            cell,
            seq: engine_sequence,
        }
    }

    #[tokio::test]
    async fn bounded_slots_refill_around_a_stalled_target() {
        use std::sync::Arc;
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

    #[test]
    fn ten_cells_hundred_targets_keep_page_routing_flat() {
        use std::time::Instant;

        const TARGETS: usize = 100;
        const EVENTS: usize = 500;
        const PAGES: usize = 10;

        fn measure(cells: u32) -> Duration {
            let mut targets = Vec::with_capacity(TARGETS);
            for _ in 0..TARGETS {
                let mut bindings = HashMap::new();
                for sequence in 1..=EVENTS as u64 {
                    bindings.insert(sequence, binding(sequence, (sequence as u32 - 1) % cells));
                }
                targets.push(bindings);
            }
            let events: Vec<PerpEvent> = (1..=EVENTS as u64)
                .map(|sequence| {
                    event(
                        PerpEventKind::Cancelled,
                        sequence,
                        None,
                        PerpSide::Sell,
                        0,
                        0,
                    )
                })
                .collect();

            // Warm the BTreeMap/allocator path before timing either shape.
            for bindings in &targets {
                let _ = route_test(&events, bindings).unwrap();
            }
            let mut durations = Vec::with_capacity(TARGETS * PAGES);
            for _ in 0..PAGES {
                for bindings in &targets {
                    let start = Instant::now();
                    let ops = route_test(&events, bindings).unwrap();
                    assert_eq!(ops.len(), cells as usize);
                    durations.push(start.elapsed());
                }
            }
            durations.sort_unstable();
            durations[(durations.len() as f64 * 0.99) as usize - 1]
        }

        let one_cell = measure(1);
        let ten_cells = measure(10);
        println!(
            "router_scale targets={TARGETS} events={EVENTS} pages={} one_cell_p99={one_cell:?} ten_cells_p99={ten_cells:?}",
            TARGETS * PAGES
        );
        assert!(
            ten_cells < Duration::from_millis(5),
            "10-cell/100-target page routing p99 was {ten_cells:?}"
        );
        assert!(
            ten_cells <= one_cell * 5 + Duration::from_millis(1),
            "10-cell routing grew from {one_cell:?} to {ten_cells:?}"
        );
    }

    #[tokio::test]
    async fn router_raises_the_page_limit_to_the_engine_cap() {
        let engine = EngineEvents::connect("127.0.0.1:1").unwrap();
        let ledger = PerpLedgerClient::connect_lazy_uri("http://127.0.0.1:1").unwrap();
        let router = PerpRouter::new(
            engine,
            vec![RouterCell { cell: 10, ledger }],
            1,
            1,
            500,
            Duration::from_millis(1),
        )
        .unwrap();
        assert_eq!(router.page_limit(), 500);
        assert_eq!(router.with_cell_concurrency(0).cell_concurrency, 1);
    }

    #[tokio::test]
    async fn router_prunes_bindings_at_or_below_the_replicated_watermark() {
        let engine = EngineEvents::connect("127.0.0.1:1").unwrap();
        let ledger = PerpLedgerClient::connect_lazy_uri("http://127.0.0.1:1").unwrap();
        let mut router = PerpRouter::new(
            engine,
            vec![RouterCell { cell: 10, ledger }],
            1,
            1,
            500,
            Duration::from_millis(1),
        )
        .unwrap();
        let mut old = binding(1, 10);
        old.seq = 1;
        let mut new = binding(2, 10);
        new.seq = 2;
        router.bindings.insert(1, old);
        router.bindings.insert(2, new);
        router.binding_log[0].push_back(old);
        router.binding_log[0].push_back(new);

        assert_eq!(router.prune_bindings(0, 1), 1);
        assert!(!router.bindings.contains_key(&1));
        assert!(router.bindings.contains_key(&2));
        assert_eq!(router.binding_log[0].len(), 1);
    }

    #[test]
    fn same_cell_fill_stays_an_atomic_event_page() {
        let bindings = HashMap::from([(1, binding(1, 10)), (2, binding(2, 10))]);
        let ops = route_test(
            &[event(PerpEventKind::Fill, 1, Some(2), PerpSide::Buy, 1, 2)],
            &bindings,
        )
        .unwrap();
        assert_eq!(ops.len(), 1);
        match &ops[&10][0] {
            RouterOp::Events(events) => assert_eq!(events.len(), 1),
            other => panic!("expected same-cell events, got {other:?}"),
        }
    }

    #[test]
    fn cross_cell_fill_becomes_one_posting_per_cell() {
        let bindings = HashMap::from([(1, binding(1, 10)), (2, binding(2, 20))]);
        let ops = route_test(
            &[event(PerpEventKind::Fill, 1, Some(2), PerpSide::Buy, 1, 2)],
            &bindings,
        )
        .unwrap();
        assert_eq!(ops.len(), 2);
        let taker = match &ops[&10][0] {
            RouterOp::Postings(postings) => &postings[0],
            other => panic!("expected taker posting, got {other:?}"),
        };
        assert_eq!(taker.role, PostingRole::Taker);
        assert_eq!(
            taker.fee,
            matchengine_raft::order_book::Fixed::from_units(1)
        );
        assert_eq!(taker.order_sequence, 1);
        assert_eq!(taker.side, PerpSide::Buy);
        let maker = match &ops[&20][0] {
            RouterOp::Postings(postings) => &postings[0],
            other => panic!("expected maker posting, got {other:?}"),
        };
        assert_eq!(maker.role, PostingRole::Maker);
        assert_eq!(
            maker.fee,
            matchengine_raft::order_book::Fixed::from_units(2)
        );
        assert_eq!(maker.order_sequence, 2);
        assert_eq!(maker.side, PerpSide::Buy);
    }

    #[test]
    fn amend_prefers_the_new_bound_sequence() {
        // The dispatcher records the re-priced sequence after the engine write
        // and `bind_order` removes the old mapping. The router must use the new
        // sequence once it is visible, otherwise the cell rejects the posting as
        // an unknown sequence.
        let bindings = HashMap::from([(1, binding(1, 10)), (2, binding(2, 10))]);
        let mut amended = event(PerpEventKind::Amended, 2, None, PerpSide::Buy, 0, 0);
        amended.previous_sequence = Some(1);
        let ops = route_test(&[amended], &bindings).unwrap();
        match &ops[&10][0] {
            RouterOp::Postings(postings) => {
                assert_eq!(postings[0].order_sequence, 2);
                assert_eq!(postings[0].previous_sequence, Some(1));
            }
            other => panic!("expected amend posting, got {other:?}"),
        }
    }

    #[test]
    fn amend_falls_back_to_the_old_sequence_before_the_rebind() {
        let bindings = HashMap::from([(1, binding(1, 10))]);
        let mut amended = event(PerpEventKind::Amended, 2, None, PerpSide::Buy, 0, 0);
        amended.previous_sequence = Some(1);
        let ops = route_test(&[amended], &bindings).unwrap();
        match &ops[&10][0] {
            RouterOp::Postings(postings) => {
                assert_eq!(postings[0].order_sequence, 2);
                assert_eq!(postings[0].previous_sequence, Some(1));
            }
            other => panic!("expected amend posting, got {other:?}"),
        }
    }

    #[test]
    fn unbound_fill_reports_the_missing_sequence() {
        let bindings = HashMap::from([(1, binding(1, 10))]);
        let error = route_test(
            &[event(PerpEventKind::Fill, 1, Some(2), PerpSide::Buy, 0, 0)],
            &bindings,
        )
        .unwrap_err();
        assert_eq!(error, 2);
    }

    #[test]
    fn unbound_rejection_is_skipped() {
        // An order rejected at intake never receives a dispatcher binding. The
        // multi-cell router must skip it like the single-cell ingestor instead
        // of closing the target after the grace window.
        let bindings = HashMap::from([(1, binding(1, 10))]);
        let ops = route_test(
            &[
                event(PerpEventKind::Rejected, 2, None, PerpSide::Buy, 0, 0),
                event(PerpEventKind::Cancelled, 1, None, PerpSide::Buy, 0, 0),
            ],
            &bindings,
        )
        .unwrap();
        assert_eq!(ops.len(), 1);
        match &ops[&10][0] {
            RouterOp::Postings(postings) => {
                assert_eq!(postings.len(), 1);
                assert_eq!(postings[0].kind, PerpEventKind::Cancelled);
            }
            other => panic!("expected lifecycle posting, got {other:?}"),
        }
    }

    #[test]
    fn amended_sequence_can_be_filled_later_in_the_same_page() {
        // The engine can amend an order and fill the new sequence in one page
        // before the replicated binding log has the new sequence. The router
        // tracks the new sequence locally so the page does not stall.
        let bindings = HashMap::from([(1, binding(1, 10)), (3, binding(3, 20))]);
        let mut amended = event(PerpEventKind::Amended, 2, None, PerpSide::Buy, 0, 0);
        amended.previous_sequence = Some(1);
        let fill = event(PerpEventKind::Fill, 3, Some(2), PerpSide::Sell, 1, 2);
        let ops = route_test(&[amended, fill], &bindings).unwrap();
        assert_eq!(ops.len(), 2);
        match &ops[&10][0] {
            RouterOp::Postings(postings) => {
                assert_eq!(postings.len(), 2);
                assert_eq!(postings[0].order_sequence, 2);
                assert_eq!(postings[0].previous_sequence, Some(1));
                assert_eq!(postings[1].order_sequence, 2);
                assert_eq!(postings[1].role, PostingRole::Maker);
            }
            other => panic!("expected amend and maker postings, got {other:?}"),
        }
        match &ops[&20][0] {
            RouterOp::Postings(postings) => {
                assert_eq!(postings.len(), 1);
                assert_eq!(postings[0].order_sequence, 3);
                assert_eq!(postings[0].role, PostingRole::Taker);
            }
            other => panic!("expected taker posting, got {other:?}"),
        }
    }

    #[test]
    fn lifecycle_event_routes_to_the_owning_cell() {
        let bindings = HashMap::from([(9, binding(9, 20))]);
        let ops = route_test(
            &[event(
                PerpEventKind::Cancelled,
                9,
                None,
                PerpSide::Sell,
                0,
                0,
            )],
            &bindings,
        )
        .unwrap();
        assert_eq!(ops.len(), 1);
        match &ops[&20][0] {
            RouterOp::Postings(postings) => {
                assert_eq!(postings[0].kind, PerpEventKind::Cancelled);
                assert_eq!(postings[0].role, PostingRole::Taker);
            }
            other => panic!("expected lifecycle posting, got {other:?}"),
        }
    }

    fn router_test_state(orders: &[(u128, u64, PerpSide, u64, u64, u64)]) -> PerpState {
        let mut state = PerpState::default();
        let spec = InstrumentSpec {
            instrument_id: 1,
            target: 1,
            symbol_id: 1,
            base_asset: 1,
            quote_asset: 2,
            settlement_asset: 2,
            price_tick: matchengine_raft::order_book::Fixed::from_units(1),
            qty_step: matchengine_raft::order_book::Fixed::from_units(1),
            max_leverage: 20,
            margin_tiers: vec![MarginTier {
                max_notional: matchengine_raft::order_book::Fixed::from_units(1_000_000),
                max_leverage: 20,
                maintenance_margin_rate: matchengine_raft::order_book::Fixed::from_units(1)
                    / matchengine_raft::order_book::Fixed::from_units(100),
            }],
            funding_interval_ms: 8 * 60 * 60 * 1000,
            funding_notional: FundingNotional::Mark,
            funding_rate_cap: matchengine_raft::order_book::Fixed::from_units(1)
                / matchengine_raft::order_book::Fixed::from_units(100),
            interest_rate: matchengine_raft::order_book::Fixed::ZERO,
            liquidation_fee_rate: matchengine_raft::order_book::Fixed::ZERO,
            maker_fee_rate: matchengine_raft::order_book::Fixed::ZERO,
            taker_fee_rate: matchengine_raft::order_book::Fixed::ZERO,
            max_position: matchengine_raft::order_book::Fixed::from_units(1_000),
            max_order: matchengine_raft::order_book::Fixed::from_units(1_000),
            price_band_bps: 500,
            insurance_pool: 1,
            max_mark_age_ms: 5_000,
            max_mark_deviation_bps: 500,
        };
        assert!(
            state
                .apply(&PerpCommand::ConfigureInstrument { spec })
                .is_ok()
        );
        for (index, user) in [7u64, 8u64].into_iter().enumerate() {
            assert!(
                state
                    .apply(&PerpCommand::CreditCollateral {
                        transfer_id: index as u128 + 1,
                        user,
                        asset: 2,
                        amount: matchengine_raft::order_book::Fixed::from_units(100_000),
                    })
                    .is_ok()
            );
        }
        for (order_id, user, side, price, volume, sequence) in orders {
            let price = matchengine_raft::order_book::Fixed::from_units(i128::from(*price));
            let volume = matchengine_raft::order_book::Fixed::from_units(i128::from(*volume));
            let mut engine_order = matchengine_raft::order_book::Order::new(
                match side {
                    PerpSide::Buy => OrderSide::Buy,
                    PerpSide::Sell => OrderSide::Sell,
                },
                price,
                volume,
                0,
            );
            engine_order.symbol_id = 1;
            let notional = price * volume;
            let hold_amount = notional / matchengine_raft::order_book::Fixed::from_units(10);
            let response = state.apply(&PerpCommand::PlacePerpIntent {
                order_id: *order_id,
                client_key: *order_id,
                user: *user,
                instrument: 1,
                side: *side,
                price,
                volume,
                leverage: 10,
                reduce_only: false,
                hold_id: *order_id + 1_000,
                hold_amount,
                engine_order,
            });
            assert!(response.is_ok(), "{response:?}");
            let response = state.apply(&PerpCommand::BindPerpOrder {
                order_id: *order_id,
                engine_id: 1,
                engine_sequence: *sequence,
                cell: 0,
            });
            assert!(response.is_ok(), "{response:?}");
        }
        state
    }

    fn apply_router_commands(state: &mut PerpState, commands: Vec<PerpCommand>) {
        for command in commands {
            let response = state.apply(&command);
            assert!(response.is_ok(), "{response:?}");
        }
    }

    fn assert_router_command_cursors(commands: &[PerpCommand], expected: &[EventId]) {
        assert_eq!(commands.len(), expected.len(), "{commands:?}");
        for (command, expected) in commands.iter().zip(expected) {
            match command {
                PerpCommand::ApplyPerpPostings { cursor, .. } => assert_eq!(cursor, expected),
                PerpCommand::ApplyPerpEvents { events, .. } => {
                    assert_eq!(events.last().map(|event| event.event_id), Some(*expected));
                }
                other => panic!("unexpected router command: {other:?}"),
            }
        }
    }

    #[test]
    fn same_cell_rested_then_fill_does_not_skip_the_fill() {
        let mut state = router_test_state(&[
            (10, 7, PerpSide::Buy, 100, 1, 1),
            (20, 8, PerpSide::Sell, 100, 1, 2),
        ]);
        let bindings = HashMap::from([(1, binding(1, 10)), (2, binding(2, 10))]);
        let mut rested = event(PerpEventKind::Rested, 1, None, PerpSide::Buy, 0, 0);
        rested.event_id = EventId {
            log_index: 10,
            ordinal: 0,
        };
        let mut fill = event(PerpEventKind::Fill, 2, Some(1), PerpSide::Sell, 0, 0);
        fill.event_id = EventId {
            log_index: 10,
            ordinal: 1,
        };
        let ops = route_test(&[rested, fill], &bindings).unwrap();
        let (commands, posted) = router_commands(
            1,
            1,
            fill.event_id,
            ops.get(&10).cloned().unwrap_or_default(),
        );
        assert_eq!(posted, 1);
        assert_router_command_cursors(&commands, &[rested.event_id, fill.event_id, fill.event_id]);
        apply_router_commands(&mut state, commands);
        assert!(state.posting_applied(1, 10, 0));
        assert!(state.posting_applied(1, 10, 1));
        assert_eq!(state.order(10).unwrap().state, OrderState::Filled);
        assert_eq!(state.order(20).unwrap().state, OrderState::Filled);
        assert_eq!(state.engine_cursor(1, 1), Some(fill.event_id));
    }

    #[test]
    fn same_cell_amend_then_fill_does_not_skip_the_fill() {
        let mut state = router_test_state(&[
            (10, 7, PerpSide::Buy, 100, 2, 1),
            (20, 8, PerpSide::Sell, 100, 1, 3),
        ]);
        assert!(
            state
                .apply(&PerpCommand::AmendPerpIntent {
                    order_id: 10,
                    new_price: matchengine_raft::order_book::Fixed::from_units(100),
                    new_volume: matchengine_raft::order_book::Fixed::from_units(1),
                    new_hold_amount: matchengine_raft::order_book::Fixed::from_units(10),
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::AckAmendDispatch { order_id: 10 })
                .is_ok()
        );
        let bindings = HashMap::from([(1, binding(1, 10)), (3, binding(3, 10))]);
        let mut amended = event(PerpEventKind::Amended, 2, None, PerpSide::Buy, 0, 0);
        amended.previous_sequence = Some(1);
        amended.event_id = EventId {
            log_index: 11,
            ordinal: 0,
        };
        let mut fill = event(PerpEventKind::Fill, 3, Some(2), PerpSide::Sell, 0, 0);
        fill.event_id = EventId {
            log_index: 11,
            ordinal: 1,
        };
        let ops = route_test(&[amended, fill], &bindings).unwrap();
        let (commands, posted) = router_commands(
            1,
            1,
            fill.event_id,
            ops.get(&10).cloned().unwrap_or_default(),
        );
        assert_eq!(posted, 1);
        assert_router_command_cursors(&commands, &[amended.event_id, fill.event_id, fill.event_id]);
        apply_router_commands(&mut state, commands);
        assert!(state.posting_applied(1, 11, 0));
        assert!(state.posting_applied(1, 11, 1));
        let order = state.order(10).unwrap();
        assert_eq!(
            order.volume,
            matchengine_raft::order_book::Fixed::from_units(1)
        );
        assert_eq!(order.state, OrderState::Filled);
        assert_eq!(state.order(20).unwrap().state, OrderState::Filled);
        assert_eq!(state.engine_cursor(1, 1), Some(fill.event_id));
    }

    #[test]
    fn cross_cell_page_with_same_cell_fills_in_both_orders_keeps_every_fill() {
        let mut cell10 = router_test_state(&[
            (10, 7, PerpSide::Buy, 100, 1, 1),
            (30, 7, PerpSide::Buy, 100, 1, 3),
            (40, 8, PerpSide::Sell, 100, 1, 4),
            (60, 8, PerpSide::Sell, 100, 1, 6),
        ]);
        let mut cell20 = router_test_state(&[
            (20, 8, PerpSide::Sell, 100, 1, 2),
            (50, 7, PerpSide::Buy, 100, 1, 5),
        ]);
        let bindings = HashMap::from([
            (1, binding(1, 10)),
            (2, binding(2, 20)),
            (3, binding(3, 10)),
            (4, binding(4, 10)),
            (5, binding(5, 20)),
            (6, binding(6, 10)),
        ]);
        let mut first = event(PerpEventKind::Fill, 1, Some(2), PerpSide::Buy, 0, 0);
        first.event_id = EventId {
            log_index: 20,
            ordinal: 0,
        };
        let mut middle = event(PerpEventKind::Fill, 3, Some(4), PerpSide::Buy, 0, 0);
        middle.event_id = EventId {
            log_index: 20,
            ordinal: 1,
        };
        let mut last = event(PerpEventKind::Fill, 5, Some(6), PerpSide::Buy, 0, 0);
        last.event_id = EventId {
            log_index: 20,
            ordinal: 2,
        };
        let ops = route_test(&[first, middle, last], &bindings).unwrap();
        let (cell10_commands, cell10_posted) = router_commands(
            1,
            1,
            last.event_id,
            ops.get(&10).cloned().unwrap_or_default(),
        );
        assert_eq!(cell10_posted, 2);
        assert_router_command_cursors(
            &cell10_commands,
            &[
                first.event_id,
                middle.event_id,
                last.event_id,
                last.event_id,
            ],
        );
        apply_router_commands(&mut cell10, cell10_commands);
        for (log_index, ordinal) in [(20, 0), (20, 1), (20, 2)] {
            assert!(cell10.posting_applied(1, log_index, ordinal));
        }
        for order_id in [10, 30, 40, 60] {
            assert_eq!(cell10.order(order_id).unwrap().state, OrderState::Filled);
        }
        assert_eq!(cell10.engine_cursor(1, 1), Some(last.event_id));

        let (cell20_commands, cell20_posted) = router_commands(
            1,
            1,
            last.event_id,
            ops.get(&20).cloned().unwrap_or_default(),
        );
        assert_eq!(cell20_posted, 2);
        assert_router_command_cursors(&cell20_commands, &[last.event_id, last.event_id]);
        apply_router_commands(&mut cell20, cell20_commands);
        assert!(cell20.posting_applied(1, 20, 0));
        assert!(cell20.posting_applied(1, 20, 2));
        for order_id in [20, 50] {
            assert_eq!(cell20.order(order_id).unwrap().state, OrderState::Filled);
        }
        assert_eq!(cell20.engine_cursor(1, 1), Some(last.event_id));
    }
}
