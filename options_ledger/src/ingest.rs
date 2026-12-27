//! Ordered option event ingestor.
//!
//! Consumes the engine's replicated `MatchEvent` log over the gRPC
//! `MatchEngineApi.Events` RPC and appends `ApplyOptionEvents` pages to the option
//! ledger. The ledger's `(target, log_index, ordinal)` dedupe and the
//! persisted engine cursor make a restart/retry safe.
//!
//! One process can run a single target or a [`OptionIngestorSet`] of many
//! targets. Each target keeps its own persisted cursor and runs its own tick
//! loop behind a shared semaphore, so a target waiting for a dispatcher bind
//! cannot stall another target. The event page is retried while a just-placed
//! sequence is unbound, then the page advances only after the ledger accepts it.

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
use tonic::transport::Channel;
use tracing::info;
use tracing::warn;

use crate::client::ClientError;
use crate::client::OptionLedgerClient;
use crate::types::OptionCommand;
use crate::types::OptionErrorCode;
use crate::types::OptionEvent;
use crate::types::OptionEventKind;
use crate::types::OptionOutcome;
use crate::types::TargetId;

const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const UNBOUND_RETRY: Duration = Duration::from_micros(250);
const UNBOUND_RETRY_MAX: Duration = Duration::from_millis(250);
/// Default retry window for an engine page that references an order sequence
/// the dispatcher has not bound yet. A worker restart can leave the ingestor
/// racing the dispatcher's bind/outbox replay; five seconds was too tight and
/// turned that race into a spurious target close-only gate.
pub const DEFAULT_UNKNOWN_SEQUENCE_GRACE: Duration = Duration::from_secs(30);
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

struct EngineConnection {
    http_addr: String,
    client: MatchEngineApiClient<Channel>,
}

#[derive(Clone)]
pub struct EngineEvents {
    seed_http_addr: String,
    connection: Arc<Mutex<EngineConnection>>,
}

impl EngineEvents {
    pub fn connect(http_addr: &str) -> Result<Self, IngestError> {
        Ok(Self {
            seed_http_addr: http_addr.to_string(),
            connection: Arc::new(Mutex::new(Self::connection(http_addr)?)),
        })
    }

    fn connection(http_addr: &str) -> Result<EngineConnection, IngestError> {
        let grpc_addr = raft_addr_from_http(http_addr)
            .map_err(|error| IngestError::Config(format!("engine address {http_addr}: {error}")))?;
        let endpoint = GrpcClientProfile::default()
            .with_request_timeout(RPC_TIMEOUT)
            .endpoint(&grpc_addr)
            .map_err(IngestError::Config)?;
        Ok(EngineConnection {
            http_addr: http_addr.to_string(),
            client: MatchEngineApiClient::new(endpoint.connect_lazy())
                .max_decoding_message_size(MAX_MESSAGE_SIZE)
                .max_encoding_message_size(MAX_MESSAGE_SIZE),
        })
    }

    fn current(&self) -> (String, MatchEngineApiClient<Channel>) {
        let connection = self
            .connection
            .lock()
            .expect("engine events connection lock");
        (connection.http_addr.clone(), connection.client.clone())
    }

    fn set_leader(&self, http_addr: String) -> Result<(), IngestError> {
        let connection = Self::connection(&http_addr)?;
        *self
            .connection
            .lock()
            .expect("engine events connection lock") = connection;
        Ok(())
    }

    fn leader_from_message(status: &tonic::Status) -> Option<String> {
        // The engine's Events RPC currently carries the forward target only in
        // the status message (`... addr: "pod:port" ...`). Keep this fallback
        // next to the metadata path until that RPC attaches the same metadata
        // as writes and linearizable reads.
        status
            .message()
            .split("addr: \"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .map(ToOwned::to_owned)
    }

    /// Asks any reachable member for the current leader. `NodeStatus` is
    /// served by followers too, so this repairs the connection after a
    /// leader change even when the failed RPC had no leader metadata.
    async fn discover_leader(&self) -> Result<(), IngestError> {
        let seed = Self::connection(&self.seed_http_addr)?;
        let mut client = seed.client;
        let reply = tokio::time::timeout(RPC_TIMEOUT, client.node_status(Empty {}))
            .await
            .map_err(|_| IngestError::Engine("engine status timed out".to_string()))?
            .map_err(|status| IngestError::Engine(status.to_string()))?
            .into_inner();
        if reply.leader_addr.is_empty() {
            return Err(IngestError::Engine(
                "engine has no known leader".to_string(),
            ));
        }
        self.set_leader(reply.leader_addr)
    }

    fn leader_addr(status: &tonic::Status) -> Option<String> {
        status
            .metadata()
            .get("leader-addr")
            .and_then(|value| value.to_str().ok())
            .map(ToOwned::to_owned)
    }

    pub async fn events(
        &self,
        after: Option<EventId>,
        limit: usize,
        wait_ms: u64,
    ) -> Result<EventsResponse, IngestError> {
        let mut last = None;
        for _ in 0..3 {
            let (_, client) = self.current();
            let mut client = client;
            match tokio::time::timeout(
                RPC_TIMEOUT,
                client.events(EventsQuery {
                    after_log_index: after.map(|event| event.log_index),
                    after_ordinal: after.map(|event| event.ordinal),
                    limit: Some(limit.clamp(1, 1000) as u32),
                    wait_ms: Some(wait_ms.min(1000) as u32),
                }),
            )
            .await
            {
                Ok(Ok(response)) => {
                    let response = response.into_inner();
                    return postcard::from_bytes(&response.payload).map_err(|error| {
                        IngestError::Engine(format!("decode event page: {error}"))
                    });
                }
                Ok(Err(status)) => {
                    if let Some(addr) =
                        Self::leader_addr(&status).or_else(|| Self::leader_from_message(&status))
                    {
                        self.set_leader(addr)?;
                    } else {
                        let _ = self.discover_leader().await;
                    }
                    last = Some(IngestError::Engine(status.to_string()));
                }
                Err(_) => {
                    let _ = self.discover_leader().await;
                    last = Some(IngestError::Engine("engine events timed out".to_string()));
                }
            }
        }
        Err(last.unwrap_or_else(|| IngestError::Engine("engine events unavailable".to_string())))
    }

    pub async fn status(&self) -> Result<EventsStatus, IngestError> {
        let mut last = None;
        for _ in 0..3 {
            let (_, client) = self.current();
            let mut client = client;
            match tokio::time::timeout(RPC_TIMEOUT, client.events_status(Empty {})).await {
                Ok(Ok(response)) => {
                    let response = response.into_inner();
                    return postcard::from_bytes(&response.payload).map_err(|error| {
                        IngestError::Engine(format!("decode event status: {error}"))
                    });
                }
                Ok(Err(status)) => {
                    if let Some(addr) =
                        Self::leader_addr(&status).or_else(|| Self::leader_from_message(&status))
                    {
                        self.set_leader(addr)?;
                    } else {
                        let _ = self.discover_leader().await;
                    }
                    last = Some(IngestError::Engine(status.to_string()));
                }
                Err(_) => {
                    let _ = self.discover_leader().await;
                    last = Some(IngestError::Engine(
                        "engine event status timed out".to_string(),
                    ));
                }
            }
        }
        Err(last.unwrap_or_else(|| IngestError::Engine("engine status unavailable".to_string())))
    }
}

pub struct OptionIngestor {
    ledger: OptionLedgerClient,
    engine: EngineEvents,
    target: TargetId,
    engine_id: u64,
    page_limit: usize,
    poll: Duration,
    unknown_sequence_grace: Duration,
    cursor: Option<EventId>,
    engine_failures: FailureLog,
    ledger_failures: FailureLog,
    retry_backoff: Backoff,
    stats: IngestStats,
}

impl OptionIngestor {
    pub fn new(
        ledger: OptionLedgerClient,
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
            unknown_sequence_grace: DEFAULT_UNKNOWN_SEQUENCE_GRACE,
            cursor: None,
            engine_failures: FailureLog::new(WORKER_LOG_INTERVAL),
            ledger_failures: FailureLog::new(WORKER_LOG_INTERVAL),
            retry_backoff,
            stats: IngestStats::default(),
        }
    }

    /// Overrides how long an `UnknownSequence` page rejection is retried
    /// before the target is moved close-only.
    pub fn with_unknown_sequence_grace(mut self, grace: Duration) -> Self {
        self.unknown_sequence_grace = grace;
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
    /// cursor exists. A tail start is the safe default for a new option target:
    /// old pre-intent engine orders are not applied to the option ledger.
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
                "option ingestor starts halted because the target is close-only"
            );
        }
        Ok(())
    }

    /// Sets an explicit first cursor. Useful for tests and a controlled
    /// replay from the oldest retained event.
    pub fn set_cursor(&mut self, cursor: Option<EventId>) {
        self.cursor = cursor;
    }

    /// Applies up to `max_pages` already-pending engine pages before a target
    /// is retired. The idle poll is temporarily zero so an empty page returns
    /// immediately; the first empty or failed page ends the bounded drain.
    /// The cursor stays replicated, so a future re-add can resume safely.
    pub async fn drain_bounded(&mut self, max_pages: usize) -> usize {
        if max_pages == 0 {
            return 0;
        }
        let saved_poll = self.poll;
        self.poll = Duration::ZERO;
        let mut drained = 0;
        for _ in 0..max_pages {
            let pages_before = self.stats.pages;
            self.tick().await;
            if self.stats.pages == pages_before {
                break;
            }
            drained += 1;
        }
        self.poll = saved_poll;
        drained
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
            // An operator `open-target` clears the replicated gate. Resume
            // without requiring a worker pod restart so a recovered cursor can
            // replay the page that previously failed.
            match self.ledger.target_status(self.target).await {
                Ok(status) => {
                    if status.is_some_and(|status| status.close_only) {
                        sleep(self.poll).await;
                        return;
                    }
                    self.stats.halted = false;
                    warn!(
                        target = self.target,
                        "option ingestor resuming after target close-only was cleared"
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
                        "option ingestor engine read recovered"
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
                        "option ingestor could not read events; retrying with backoff"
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
        let events =
            std::sync::Arc::new(page.events.iter().map(to_options_event).collect::<Vec<_>>());
        // One command per page: every unbound retry reuses this shared page
        // instead of cloning the events. `submit` encodes the command once per
        // attempt and the leader retry only clones the encoded bytes.
        let command = OptionCommand::ApplyOptionEvents {
            target: self.target,
            engine_id: self.engine_id,
            events,
        };
        let mut grace = self.unknown_sequence_grace;
        let mut retry = UNBOUND_RETRY;
        loop {
            match self.ledger.submit(&command).await {
                Ok(response) => match response.outcome {
                    OptionOutcome::Ingested {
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
                                "option ingestor ledger apply recovered"
                            );
                        }
                        return;
                    }
                    OptionOutcome::Rejected {
                        code: OptionErrorCode::UnknownSequence,
                    } if !grace.is_zero() => {
                        self.stats.unbound_retries += 1;
                        let wait = retry.min(grace);
                        sleep(wait).await;
                        grace = grace.saturating_sub(wait);
                        retry = (retry * 2).min(UNBOUND_RETRY_MAX);
                    }
                    OptionOutcome::Rejected { code } => {
                        self.close_only(&format!(
                            "option ingestor page at cursor {:?} was rejected with {code:?}",
                            self.cursor
                        ))
                        .await;
                        return;
                    }
                    other => {
                        self.close_only(&format!(
                            "option ingestor saw an unexpected response at cursor {:?}: {other:?}",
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
                            "option ingestor ledger apply failed; retrying with backoff"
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
            reason, "option ingestor moved target close-only"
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

fn to_options_event(event: &MatchEvent) -> OptionEvent {
    OptionEvent {
        event_id: event.event_id,
        kind: match event.kind {
            MatchEventKind::Fill => OptionEventKind::Fill,
            MatchEventKind::Rested => OptionEventKind::Rested,
            MatchEventKind::Cancelled => OptionEventKind::Cancelled,
            MatchEventKind::Triggered => OptionEventKind::Triggered,
            MatchEventKind::Expired => OptionEventKind::Expired,
            MatchEventKind::Rejected => OptionEventKind::Rejected,
            MatchEventKind::Amended => OptionEventKind::Amended,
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

/// Independently running per-target ingestor tasks. Unlike [`OptionIngestorSet::tick_all`],
/// each target has its own long-poll loop, so one target's idle wait cannot
/// delay another target's event wakeup; a loader can stop one target (or all)
/// while retaining its cursor and stats.
pub struct OptionIngestorTasks {
    permits: Arc<tokio::sync::Semaphore>,
    tasks: HashMap<
        TargetId,
        (
            tokio::sync::watch::Sender<bool>,
            tokio::task::JoinHandle<OptionIngestor>,
        ),
    >,
}

impl OptionIngestorTasks {
    pub fn new(max_inflight: usize) -> Self {
        let max_inflight = max_inflight.clamp(1, 4096);
        Self {
            permits: Arc::new(tokio::sync::Semaphore::new(max_inflight)),
            tasks: HashMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.tasks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    pub fn targets(&self) -> Vec<TargetId> {
        self.tasks.keys().copied().collect()
    }

    pub fn insert(&mut self, mut ingestor: OptionIngestor) {
        let target = ingestor.target();
        if self.tasks.contains_key(&target) {
            return;
        }
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let permits = Arc::clone(&self.permits);
        let handle = tokio::spawn(async move {
            run_slot_loop(&mut ingestor, permits, stop_rx, |ingestor| {
                Box::pin(ingestor.tick())
            })
            .await;
            ingestor
        });
        self.tasks.insert(target, (stop_tx, handle));
    }

    /// Signals one target to stop at the next await point and returns its
    /// ingestor (with cursor and stats intact) after the task exits.
    pub async fn stop_target(&mut self, target: TargetId) -> Option<OptionIngestor> {
        let (stop, handle) = self.tasks.remove(&target)?;
        let _ = stop.send(true);
        handle.await.ok()
    }

    pub async fn stop_all(&mut self) -> Vec<OptionIngestor> {
        let tasks: Vec<_> = self.tasks.drain().collect();
        let mut stopped = Vec::with_capacity(tasks.len());
        for (_, (stop, handle)) in tasks {
            let _ = stop.send(true);
            if let Ok(ingestor) = handle.await {
                stopped.push(ingestor);
            }
        }
        stopped
    }
}

/// Runs many per-target ingestors in one process. Each target keeps its own
/// persisted cursor and engine connection; ticks are bounded so a 1,000-target
/// process does not open 1,000 simultaneous long-poll calls in one burst.
pub struct OptionIngestorSet {
    ingestors: Vec<OptionIngestor>,
    max_inflight: usize,
}

impl OptionIngestorSet {
    pub fn new(ingestors: Vec<OptionIngestor>) -> Self {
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

    /// Drains pending engine events for one target while it is still active
    /// in this set. Used by target-file reloads before `remove`; bounded so an
    /// unreachable engine cannot hold the reload indefinitely.
    pub async fn drain_target(&mut self, target: TargetId, max_pages: usize) -> usize {
        if let Some(ingestor) = self
            .ingestors
            .iter_mut()
            .find(|ingestor| ingestor.target() == target)
        {
            ingestor.drain_bounded(max_pages).await
        } else {
            0
        }
    }

    /// Removes a retired target. Its ledger cursor is already persisted, so a
    /// later re-add resumes from the same sequence. An in-flight tick is
    /// awaited before the reload runs.
    pub fn remove(&mut self, target: TargetId) -> bool {
        let before = self.ingestors.len();
        self.ingestors
            .retain(|ingestor| ingestor.target() != target);
        self.ingestors.len() != before
    }

    pub fn insert(&mut self, ingestor: OptionIngestor) {
        if !self
            .ingestors
            .iter()
            .any(|existing| existing.target() == ingestor.target())
        {
            self.ingestors.push(ingestor);
        }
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
                Err(error) => warn!(%error, "option ingestor target task panicked"),
            }
        }
    }
}

/// The ingestor verifies that the configured target matches the replicated
/// contract before consuming events.
pub async fn verify_contract(
    ledger: &OptionLedgerClient,
    contract: u32,
    target: TargetId,
) -> Result<(), IngestError> {
    let Some(spec) = ledger
        .contract(contract)
        .await
        .map_err(IngestError::Ledger)?
    else {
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
}
