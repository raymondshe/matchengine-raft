//! Engine-event ingestion for the ledger.
//!
//! The ledger is a Raft state machine; it never reads the engine directly from
//! `apply`. This module is the bridge: it fetches ordered engine event pages,
//! converts each `MatchEvent` into the compact [`EngineEvent`] the ledger
//! replicates, and submits one `ApplyEngineEvents` command per page. The
//! ledger stores the durable cursor in the same Raft entry as the postings, so
//! a crash cannot advance the cursor without settling the fills.
//!
//! The same worker is usable in both clearing modes:
//!
//! - CL1: run it next to the ledger leader with a [`RaftLedgerSink`], so the
//!   ledger applies standard spot fills directly.
//! - CL2: run it as a stateless clearing worker with a [`LedgerClient`] sink,
//!   so clearing owns the settlement policy and submits idempotent commands.
//!
//! An unknown fill sequence, a fill whose notional/fee overflowed, or a
//! cursor older than the engine's retained window stops the worker without
//! advancing the cursor. The page is retried; it is never silently skipped.

use std::fmt;
use std::future::Future;
use std::time::Duration;
use std::time::Instant;

use async_trait::async_trait;
use matchengine_raft::MatchEngineTypeConfig;
use matchengine_raft::client::MatchEngineClient;
use matchengine_raft::match_result::EventId;
use matchengine_raft::match_result::MatchEvent;
use matchengine_raft::match_result::MatchEventKind;
use matchengine_raft::network::api::EventsRequest;
use matchengine_raft::network::api::EventsResponse;
use matchengine_raft::network::grpc::MAX_MESSAGE_SIZE;
use matchengine_raft::network::grpc::pb::StreamEventsPage;
use matchengine_raft::network::grpc::pb::StreamEventsRequest;
use matchengine_raft::network::grpc::pb::event_service_client::EventServiceClient;
use matchengine_raft::network::grpc::pb::match_engine_api_client::MatchEngineApiClient;
use matchengine_raft::order_book::FeeAsset;
use matchengine_raft::order_book::VolumeUnit;
use tokio::time::sleep;
use tonic::Streaming;
use tonic::transport::Channel;
use tonic::transport::Endpoint;
use tracing::warn;

use crate::client::ClientError;
use crate::client::LedgerClient;
use crate::types::EngineEvent;
use crate::types::EngineEventKind;
use crate::types::FeeLeg;
use crate::types::LedgerCommand;
use crate::types::LedgerErrorCode;
use crate::types::LedgerResponse;
use crate::types::OrderSide;
use crate::{LedgerRaft, LedgerStateMachine};

/// One engine-event page source.
#[async_trait]
pub trait EngineEventSource: Send {
    async fn page(
        &mut self,
        after: Option<EventId>,
        limit: usize,
        wait_ms: u64,
    ) -> Result<EventsResponse, IngestError>;
}

/// The ledger command sink used by the ingestor.
#[async_trait]
pub trait LedgerSink: Send {
    async fn submit(&mut self, command: LedgerCommand) -> Result<LedgerResponse, IngestError>;
    async fn cursor(&mut self, target: u64, engine_id: u64)
    -> Result<Option<EventId>, IngestError>;

    /// Whether this worker currently holds the per-target ingress Lease. A
    /// single-worker/local deployment has no Lease and returns `true`.
    fn owns_lease(&self) -> bool {
        true
    }

    /// Sets the replicated close-only gate for a target whose cursor fell out
    /// of the engine event window. The default is a no-op for test sinks and
    /// callers that do not support the gate.
    async fn set_close_only(&mut self, _target: u64, _reason: &str) -> Result<(), IngestError> {
        Ok(())
    }
}

#[async_trait]
impl EngineEventSource for MatchEngineClient<MatchEngineTypeConfig> {
    async fn page(
        &mut self,
        after: Option<EventId>,
        limit: usize,
        wait_ms: u64,
    ) -> Result<EventsResponse, IngestError> {
        let request = EventsRequest {
            after,
            limit: Some(limit),
            wait_ms: Some(wait_ms),
        };
        match self.events(&request).await {
            Ok(Ok(page)) => Ok(page),
            Ok(Err(error)) => Err(IngestError::Engine(error.to_string())),
            Err(error) => Err(IngestError::Engine(error.to_string())),
        }
    }
}

/// gRPC `StreamEvents` source. Payloads are postcard pages. By default it
/// opens a one-page stream per call so each page re-anchors on the current
/// node; `with_persistent_stream(true)` keeps one long-lived stream, amortizing
/// the anchor/setup at high event rates. A persistent stream is reopened when
/// the cursor jumps, when it ages past [`STREAM_MAX_AGE`], on close, or on a
/// retryable transport/leadership error; the new stream re-anchors on the
/// current node (or the leader hinted by `NodeStatus`).
pub struct GrpcEventSource {
    /// Service or pod address supplied at startup; also the fallback when the
    /// current connection dies before it can report a leader.
    bootstrap_raft_addr: String,
    raft_addr: String,
    client: EventServiceClient<Channel>,
    stream: Option<Streaming<StreamEventsPage>>,
    /// Cursor the open stream will continue after.
    stream_cursor: Option<EventId>,
    /// When the open stream was anchored; bounded so a follower that falls
    /// behind after the anchor is periodically re-resolved.
    stream_started: Instant,
    /// Keep one stream open (true) or open one stream per page (false, the
    /// default). Per-page mode re-anchors every page; persistent mode amortizes
    /// the anchor/setup at high event rates.
    persistent: bool,
}

/// Re-anchor a long-lived event stream at least this often. Each stream anchors
/// one linearizable read; the age bound keeps a follower/removed node from
/// serving a stale tail indefinitely.
const STREAM_MAX_AGE: Duration = Duration::from_secs(10);

/// Initial `EventsStatus` lookups can race an election or a rolling Service.
const TAIL_STATUS_TIMEOUT: Duration = Duration::from_secs(10);
const TAIL_RETRY_INITIAL: Duration = Duration::from_millis(100);
const TAIL_RETRY_MAX: Duration = Duration::from_secs(2);

fn event_client(raft_addr: &str) -> Result<EventServiceClient<Channel>, IngestError> {
    let endpoint = Endpoint::from_shared(format!("http://{raft_addr}"))
        .map_err(|error| IngestError::Engine(error.to_string()))?
        .timeout(Duration::from_secs(5))
        .connect_timeout(Duration::from_secs(5));
    Ok(EventServiceClient::new(endpoint.connect_lazy())
        .max_decoding_message_size(MAX_MESSAGE_SIZE)
        .max_encoding_message_size(MAX_MESSAGE_SIZE))
}

fn engine_api_client(raft_addr: &str) -> Result<MatchEngineApiClient<Channel>, IngestError> {
    let endpoint = Endpoint::from_shared(format!("http://{raft_addr}"))
        .map_err(|error| IngestError::Engine(error.to_string()))?
        .timeout(Duration::from_secs(5))
        .connect_timeout(Duration::from_secs(5));
    Ok(MatchEngineApiClient::new(endpoint.connect_lazy())
        .max_decoding_message_size(MAX_MESSAGE_SIZE)
        .max_encoding_message_size(MAX_MESSAGE_SIZE))
}

/// Asks one engine node which node is the current Raft leader. Returns the
/// leader's derived gRPC address. Any transport or decode failure is treated as
/// "no hint" so the caller can fall back to its bootstrap Service.
async fn leader_hint(raft_addr: &str) -> Option<String> {
    let mut client = engine_api_client(raft_addr).ok()?;
    let reply = client
        .node_status(matchengine_raft::network::grpc::pb::Empty {})
        .await
        .ok()?
        .into_inner();
    if reply.leader_addr.is_empty() {
        return None;
    }
    matchengine_raft::network::raft_addr_from_http(&reply.leader_addr).ok()
}

impl GrpcEventSource {
    /// Connects to the engine's gRPC listener derived from its HTTP address.
    /// The configured address may be a leader-only Service or a follower: a
    /// current engine serves `StreamEvents` from any replica, and an older
    /// follower's `failed_precondition` triggers a leader reconnect on the
    /// first page.
    pub async fn connect(engine_http_addr: &str) -> Result<Self, IngestError> {
        let raft_addr = matchengine_raft::network::raft_addr_from_http(engine_http_addr)
            .map_err(IngestError::Engine)?;
        let client = event_client(&raft_addr)?;
        Ok(Self {
            bootstrap_raft_addr: raft_addr.clone(),
            raft_addr,
            client,
            stream: None,
            stream_cursor: None,
            stream_started: Instant::now(),
            persistent: false,
        })
    }

    /// Selects one long-lived stream (default) or a fresh one-page stream per
    /// page. The latter re-anchors on every page and exists for comparison.
    pub fn with_persistent_stream(mut self, persistent: bool) -> Self {
        self.persistent = persistent;
        self
    }

    pub fn addr(&self) -> &str {
        &self.raft_addr
    }

    /// Replaces the event channel after a leadership change. The current node is
    /// asked for a hint first; if it is unreachable, a fresh connection to the
    /// bootstrap Service lets Kubernetes route to the new leader.
    async fn reconnect(&mut self) -> Result<(), IngestError> {
        self.stream = None;
        let hinted = leader_hint(&self.raft_addr).await;
        let target = hinted.unwrap_or_else(|| self.bootstrap_raft_addr.clone());
        self.client = event_client(&target)?;
        self.raft_addr = target;
        Ok(())
    }

    async fn open_stream(
        &mut self,
        after: Option<EventId>,
        limit: usize,
        wait_ms: u64,
    ) -> Result<(), tonic::Status> {
        let request = StreamEventsRequest {
            after_log_index: after.map(|event| event.log_index),
            after_ordinal: after.map(|event| event.ordinal),
            limit: Some(limit as u32),
            wait_ms: Some(wait_ms as u32),
            // 0 keeps the stream open; the client bounds its age so a stale
            // follower is periodically re-anchored.
            max_pages: Some(0),
        };
        self.stream = Some(self.client.stream_events(request).await?.into_inner());
        self.stream_cursor = after;
        self.stream_started = Instant::now();
        Ok(())
    }

    /// One-page mode: open a fresh stream, read one page, and drop it. Each
    /// call re-anchors; kept for comparison and as a fallback.
    async fn page_once(
        &mut self,
        after: Option<EventId>,
        limit: usize,
        wait_ms: u64,
    ) -> Result<EventsResponse, IngestError> {
        let mut retried = false;
        loop {
            let request = StreamEventsRequest {
                after_log_index: after.map(|event| event.log_index),
                after_ordinal: after.map(|event| event.ordinal),
                limit: Some(limit as u32),
                wait_ms: Some(wait_ms as u32),
                max_pages: Some(1),
            };
            let read = {
                let mut stream = self
                    .client
                    .stream_events(request)
                    .await
                    .map_err(|error| IngestError::Engine(error.to_string()))?
                    .into_inner();
                let wait = Duration::from_millis(wait_ms.saturating_add(5_000));
                tokio::time::timeout(wait, stream.message()).await
            };
            match read {
                Ok(Ok(Some(page))) => {
                    return matchengine_raft::network::grpc::decode_event_page(&page.payload)
                        .map_err(|error| IngestError::Engine(error.to_string()));
                }
                Ok(Ok(None)) => {
                    if retried {
                        return Err(IngestError::Engine(
                            "event stream closed without a page".to_string(),
                        ));
                    }
                    retried = true;
                    self.reconnect().await?;
                }
                Ok(Err(status))
                    if !retried
                        && matches!(
                            status.code(),
                            tonic::Code::FailedPrecondition | tonic::Code::Unavailable
                        ) =>
                {
                    retried = true;
                    self.reconnect().await?;
                }
                Ok(Err(status)) => return Err(IngestError::Engine(status.to_string())),
                Err(_) if !retried => {
                    retried = true;
                    self.reconnect().await?;
                }
                Err(_) => {
                    return Err(IngestError::Engine(
                        "event stream timed out waiting for a page".to_string(),
                    ));
                }
            }
        }
    }

    /// Reads the engine's retained-event tail over the gRPC
    /// `MatchEngineApi.EventsStatus` RPC. The call follows the reported leader
    /// so a fresh ledger starts at the leader's applied tail.
    ///
    /// A new ledger commonly starts while an election or a rolling restart is
    /// in progress. Retry a failed status read with bounded exponential backoff
    /// instead of exiting the ingestor; the caller's timeout bounds the wait.
    pub async fn tail(engine_http_addr: &str) -> Result<Option<EventId>, IngestError> {
        Self::tail_with_timeout(engine_http_addr, TAIL_STATUS_TIMEOUT).await
    }

    /// [`Self::tail`] with an explicit retry window. `timeout` is the total
    /// time spent retrying; the first attempt always runs.
    pub async fn tail_with_timeout(
        engine_http_addr: &str,
        timeout: Duration,
    ) -> Result<Option<EventId>, IngestError> {
        let addr = engine_http_addr.to_string();
        retry_with_timeout(
            move || {
                let addr = addr.clone();
                async move { Self::tail_once(&addr).await }
            },
            timeout,
            TAIL_RETRY_INITIAL,
            TAIL_RETRY_MAX,
        )
        .await
    }

    async fn tail_once(engine_http_addr: &str) -> Result<Option<EventId>, IngestError> {
        let bootstrap = matchengine_raft::network::raft_addr_from_http(engine_http_addr)
            .map_err(IngestError::Engine)?;
        let raft_addr = leader_hint(&bootstrap)
            .await
            .unwrap_or_else(|| bootstrap.clone());
        let mut client = engine_api_client(&raft_addr)?;
        let reply = client
            .events_status(matchengine_raft::network::grpc::pb::Empty {})
            .await
            .map_err(|error| IngestError::Engine(error.to_string()))?
            .into_inner();
        let status: matchengine_raft::network::api::EventsStatus =
            postcard::from_bytes(&reply.payload)
                .map_err(|error| IngestError::Engine(error.to_string()))?;
        Ok(status.last_event_id)
    }
}

/// Runs `operation` until it succeeds or `timeout` elapses, doubling the delay
/// between attempts from `initial` up to `max`.
async fn retry_with_timeout<T, F, Fut>(
    mut operation: F,
    timeout: Duration,
    initial: Duration,
    max: Duration,
) -> Result<T, IngestError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, IngestError>>,
{
    let deadline = Instant::now() + timeout;
    let mut delay = initial;
    let mut attempt = 0u32;
    loop {
        attempt += 1;
        match operation().await {
            Ok(value) => return Ok(value),
            Err(error) => {
                if Instant::now() >= deadline {
                    return Err(error);
                }
                warn!(attempt, %error, "engine EventsStatus unavailable; retrying");
                sleep(delay).await;
                delay = (delay * 2).min(max);
            }
        }
    }
}

#[async_trait]
impl EngineEventSource for GrpcEventSource {
    async fn page(
        &mut self,
        after: Option<EventId>,
        limit: usize,
        wait_ms: u64,
    ) -> Result<EventsResponse, IngestError> {
        if !self.persistent {
            return self.page_once(after, limit, wait_ms).await;
        }
        if self.stream_cursor != after || self.stream_started.elapsed() >= STREAM_MAX_AGE {
            self.stream = None;
        }

        let mut retried = false;
        loop {
            if self.stream.is_none() {
                self.open_stream(after, limit, wait_ms)
                    .await
                    .map_err(|error| IngestError::Engine(error.to_string()))?;
            }

            let wait = Duration::from_millis(wait_ms.saturating_add(5_000));
            let read = {
                let stream = self.stream.as_mut().expect("stream opened above");
                tokio::time::timeout(wait, stream.message()).await
            };
            match read {
                Ok(Ok(Some(page))) => {
                    let decoded =
                        match matchengine_raft::network::grpc::decode_event_page(&page.payload) {
                            Ok(decoded) => decoded,
                            Err(error) => {
                                self.stream = None;
                                return Err(IngestError::Engine(error.to_string()));
                            }
                        };
                    self.stream_cursor = decoded.next_after;
                    return Ok(decoded);
                }
                Ok(Ok(None)) => {
                    self.stream = None;
                    if retried {
                        return Err(IngestError::Engine(
                            "event stream closed without a page".to_string(),
                        ));
                    }
                    retried = true;
                    self.reconnect().await?;
                }
                Ok(Err(status))
                    if !retried
                        && matches!(
                            status.code(),
                            tonic::Code::FailedPrecondition | tonic::Code::Unavailable
                        ) =>
                {
                    self.stream = None;
                    retried = true;
                    self.reconnect().await?;
                }
                Ok(Err(status)) => {
                    self.stream = None;
                    return Err(IngestError::Engine(status.to_string()));
                }
                Err(_) => {
                    self.stream = None;
                    if retried {
                        return Err(IngestError::Engine(
                            "event stream timed out waiting for a page".to_string(),
                        ));
                    }
                    retried = true;
                    self.reconnect().await?;
                }
            }
        }
    }
}

#[async_trait]
impl LedgerSink for LedgerClient {
    async fn submit(&mut self, command: LedgerCommand) -> Result<LedgerResponse, IngestError> {
        LedgerClient::submit(self, &command)
            .await
            .map_err(IngestError::from_client)
    }

    async fn cursor(
        &mut self,
        target: u64,
        engine_id: u64,
    ) -> Result<Option<EventId>, IngestError> {
        self.cursor(target, engine_id)
            .await
            .map_err(IngestError::from_client)
    }

    async fn set_close_only(&mut self, target: u64, reason: &str) -> Result<(), IngestError> {
        LedgerClient::submit(
            self,
            &LedgerCommand::SetTargetStatus {
                target,
                close_only: true,
                reason: reason.to_string(),
            },
        )
        .await
        .map(|_| ())
        .map_err(IngestError::from_client)
    }
}

/// In-process sink for CL1: submit directly to the ledger Raft handle.
pub struct RaftLedgerSink {
    pub raft: LedgerRaft,
    pub state_machine: LedgerStateMachine,
}

#[async_trait]
impl LedgerSink for RaftLedgerSink {
    async fn submit(&mut self, command: LedgerCommand) -> Result<LedgerResponse, IngestError> {
        self.raft
            .client_write(command)
            .await
            .map(|response| response.data)
            .map_err(|error| IngestError::Ledger(error.to_string()))
    }

    async fn cursor(
        &mut self,
        target: u64,
        engine_id: u64,
    ) -> Result<Option<EventId>, IngestError> {
        Ok(self.state_machine.engine_cursor(target, engine_id).await)
    }

    async fn set_close_only(&mut self, target: u64, reason: &str) -> Result<(), IngestError> {
        self.submit(LedgerCommand::SetTargetStatus {
            target,
            close_only: true,
            reason: reason.to_string(),
        })
        .await
        .map(|_| ())
    }
}

/// Runtime configuration for one engine target.
#[derive(Debug, Clone, Copy)]
pub struct IngestConfig {
    pub target: u64,
    pub engine_id: u64,
    pub page_limit: usize,
    pub idle_wait_ms: u64,
    pub retry_initial: Duration,
    pub retry_max: Duration,
    /// How long a transient page rejection (`UnknownSequence` or
    /// `AmendPending`) may be retried before the target is closed. The inline
    /// BFF binds/confirms in a separate ledger entry immediately after the
    /// engine write, so the ingestor can observe a fill before that entry
    /// lands. A short grace turns the normal race into a retry instead of a
    /// close-only incident; a genuinely stuck page still closes the target once
    /// the grace expires.
    pub unknown_sequence_grace: Duration,
}

impl IngestConfig {
    pub fn new(target: u64, engine_id: u64) -> Self {
        Self {
            target,
            engine_id,
            page_limit: 500,
            idle_wait_ms: 250,
            // The first retry is usually the normal engine-write/ledger-bind
            // race: a fill can be visible before the dispatcher's bind lands.
            // Keep the first retry short so that race does not add a 100 ms
            // tail; transport failures still back off exponentially.
            retry_initial: Duration::from_millis(10),
            retry_max: Duration::from_secs(2),
            unknown_sequence_grace: Duration::from_secs(5),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IngestStats {
    pub pages: u64,
    pub events: u64,
    pub applied: u64,
    pub skipped: u64,
    pub failures: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IngestReport {
    pub fetched: usize,
    pub applied: u32,
    pub skipped: u32,
    pub cursor: Option<EventId>,
}

pub struct Ingestor<S, L> {
    source: S,
    ledger: L,
    config: IngestConfig,
    cursor: Option<EventId>,
    stats: IngestStats,
    /// Last time this worker successfully published the close-only gate. A
    /// retry cadence re-publishes it if an operator reopens the target before
    /// the cursor is restored.
    close_only_marked_at: Option<Instant>,
    /// Page anchor and start time for a retryable `UnknownSequence` rejection.
    /// The anchor is the cursor the failed page was fetched after; a late BFF
    /// bind makes the next retry succeed before the grace expires.
    unknown_sequence_anchor: Option<Option<EventId>>,
    unknown_sequence_since: Option<Instant>,
    /// The same page-retry state for a transient `AmendPending` rejection. A
    /// fill can race the dispatcher/BFF `ConfirmAmend`; the page must be retried
    /// instead of closing the target on the first observation.
    amend_pending_anchor: Option<Option<EventId>>,
    amend_pending_since: Option<Instant>,
}

impl<S, L> Ingestor<S, L>
where
    S: EngineEventSource,
    L: LedgerSink,
{
    /// Builds an ingestor and restores the replicated cursor from the ledger.
    pub async fn new(source: S, mut ledger: L, config: IngestConfig) -> Result<Self, IngestError> {
        let cursor = ledger.cursor(config.target, config.engine_id).await?;
        Ok(Self {
            source,
            ledger,
            config,
            cursor,
            stats: IngestStats::default(),
            close_only_marked_at: None,
            unknown_sequence_anchor: None,
            unknown_sequence_since: None,
            amend_pending_anchor: None,
            amend_pending_since: None,
        })
    }

    pub fn stats(&self) -> IngestStats {
        self.stats
    }

    pub fn cursor(&self) -> Option<EventId> {
        self.cursor
    }

    /// Overrides the cursor restored from the ledger, for a controlled
    /// bootstrap or replay. The next successful page advances it again.
    pub fn set_cursor(&mut self, cursor: Option<EventId>) {
        self.cursor = cursor;
    }

    /// Publishes the close-only gate for a fatal page error. Transport and
    /// ledger-availability errors are not fatal data errors and do not call
    /// this. Re-publishing is throttled so a retry loop does not add a Raft
    /// entry on every backoff tick.
    async fn mark_close_only(&mut self, reason: &str) {
        let recheck = self
            .close_only_marked_at
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(30));
        if !recheck {
            return;
        }
        match self.ledger.set_close_only(self.config.target, reason).await {
            Ok(()) => self.close_only_marked_at = Some(Instant::now()),
            Err(mark_error) => {
                warn!(
                    target = self.config.target,
                    %mark_error,
                    "failed to publish close-only gate for a stalled ingest"
                );
            }
        }
    }

    /// Fetches and applies at most one page.
    pub async fn run_once(&mut self) -> Result<IngestReport, IngestError> {
        if !self.ledger.owns_lease() {
            // A standby replica waits for the Kubernetes Lease. It must not
            // read pages or submit cursor writes while another worker owns the
            // target. Sleep here: returning immediately makes `run_until`
            // busy-spin a core on every standby replica.
            sleep(Duration::from_millis(self.config.idle_wait_ms.max(50))).await;
            return Ok(IngestReport {
                fetched: 0,
                applied: 0,
                skipped: 0,
                cursor: self.cursor,
            });
        }
        let after = self.cursor;
        let page = match self
            .source
            .page(after, self.config.page_limit, self.config.idle_wait_ms)
            .await
        {
            Ok(page) => page,
            Err(error) => {
                self.stats.failures = self.stats.failures.saturating_add(1);
                return Err(error);
            }
        };

        if let (Some(cursor), Some(oldest)) = (after, page.oldest_event_id)
            && oldest > cursor
        {
            self.stats.failures = self.stats.failures.saturating_add(1);
            let error = IngestError::CursorExpired { cursor, oldest };
            self.mark_close_only(&error.to_string()).await;
            return Err(error);
        }
        self.close_only_marked_at = None;

        if page.events.is_empty() {
            self.stats.pages = self.stats.pages.saturating_add(1);
            self.unknown_sequence_anchor = None;
            self.unknown_sequence_since = None;
            self.amend_pending_anchor = None;
            self.amend_pending_since = None;
            if let Some(next) = page.next_after
                && self.cursor.is_none_or(|cursor| next > cursor)
            {
                self.cursor = Some(next);
            }
            return Ok(IngestReport {
                fetched: 0,
                applied: 0,
                skipped: 0,
                cursor: self.cursor,
            });
        }

        let mut events = Vec::with_capacity(page.events.len());
        for event in &page.events {
            match engine_event_from_match(event) {
                Ok(event) => events.push(event),
                Err(error) => {
                    self.stats.failures = self.stats.failures.saturating_add(1);
                    self.mark_close_only(&error.to_string()).await;
                    return Err(error);
                }
            }
        }

        let response = match self
            .ledger
            .submit(LedgerCommand::ApplyEngineEvents {
                target: self.config.target,
                engine_id: self.config.engine_id,
                events,
            })
            .await
        {
            Ok(response) => response,
            Err(error) => {
                self.stats.failures = self.stats.failures.saturating_add(1);
                return Err(error);
            }
        };

        let (applied, skipped, cursor) = match response.outcome {
            crate::types::LedgerOutcome::Ingested {
                applied,
                skipped,
                cursor,
            } => (applied, skipped, cursor),
            crate::types::LedgerOutcome::Rejected { code } => {
                self.stats.failures = self.stats.failures.saturating_add(1);
                let error = IngestError::Rejected(code);
                if code == LedgerErrorCode::UnknownSequence {
                    // The BFF binds the engine sequence in a separate ledger
                    // entry immediately after the engine write. Retry the same
                    // page for a short grace so that normal bind/ingest race is
                    // not escalated to a close-only incident. A genuinely
                    // unbound fill still closes the target when the grace
                    // expires.
                    let now = Instant::now();
                    let expired = if self.unknown_sequence_anchor == Some(after) {
                        self.unknown_sequence_since.is_some_and(|since| {
                            since.elapsed() >= self.config.unknown_sequence_grace
                        })
                    } else {
                        self.unknown_sequence_anchor = Some(after);
                        self.unknown_sequence_since = Some(now);
                        false
                    };
                    if expired || self.config.unknown_sequence_grace.is_zero() {
                        self.mark_close_only(&error.to_string()).await;
                    }
                } else if code == LedgerErrorCode::AmendPending {
                    // A fill can arrive while an amend is pending. The ledger
                    // rejects that page until the dispatcher/BFF confirms the
                    // amend; retry the same page for the same grace instead of
                    // closing a healthy target on the first race.
                    let now = Instant::now();
                    let expired = if self.amend_pending_anchor == Some(after) {
                        self.amend_pending_since.is_some_and(|since| {
                            since.elapsed() >= self.config.unknown_sequence_grace
                        })
                    } else {
                        self.amend_pending_anchor = Some(after);
                        self.amend_pending_since = Some(now);
                        false
                    };
                    if expired || self.config.unknown_sequence_grace.is_zero() {
                        self.mark_close_only(&error.to_string()).await;
                    }
                } else {
                    self.unknown_sequence_anchor = None;
                    self.unknown_sequence_since = None;
                    self.amend_pending_anchor = None;
                    self.amend_pending_since = None;
                    self.mark_close_only(&error.to_string()).await;
                }
                return Err(error);
            }
            other => {
                self.stats.failures = self.stats.failures.saturating_add(1);
                let error = IngestError::Ledger(format!("unexpected ledger response: {other:?}"));
                self.mark_close_only(&error.to_string()).await;
                return Err(error);
            }
        };

        self.cursor = Some(cursor);
        self.unknown_sequence_anchor = None;
        self.unknown_sequence_since = None;
        self.amend_pending_anchor = None;
        self.amend_pending_since = None;
        self.stats.pages = self.stats.pages.saturating_add(1);
        self.stats.events = self.stats.events.saturating_add(page.events.len() as u64);
        self.stats.applied = self.stats.applied.saturating_add(u64::from(applied));
        self.stats.skipped = self.stats.skipped.saturating_add(u64::from(skipped));
        Ok(IngestReport {
            fetched: page.events.len(),
            applied,
            skipped,
            cursor: self.cursor,
        })
    }

    /// Runs until `shutdown` resolves, retrying the same page after a
    /// transient/blocked failure.
    pub async fn run_until<F>(&mut self, shutdown: F)
    where
        F: std::future::Future<Output = ()> + Send,
    {
        tokio::pin!(shutdown);
        let mut backoff = self.config.retry_initial;
        loop {
            tokio::select! {
                () = &mut shutdown => break,
                result = self.run_once() => match result {
                    Ok(report) => {
                        backoff = self.config.retry_initial;
                        // The source's `page` already waited `idle_wait_ms`
                        // (long-poll, persistent stream, or HTTP wait). Sleeping
                        // again would add a second idle interval before the next
                        // read and delay a freshly committed event.
                        let _ = report;
                    }
                    Err(error) => {
                        warn!(?error, target = self.config.target, engine = self.config.engine_id, "ledger ingest stalled");
                        sleep(backoff).await;
                        backoff = (backoff * 2).min(self.config.retry_max);
                    }
                }
            }
        }
    }
}

/// Converts one engine event after validating every accounting field.
pub fn engine_event_from_match(event: &MatchEvent) -> Result<EngineEvent, IngestError> {
    let event_id = event.event_id;
    let kind = match event.kind {
        MatchEventKind::Fill => EngineEventKind::Fill,
        MatchEventKind::Rested => EngineEventKind::Rested,
        MatchEventKind::Cancelled => EngineEventKind::Cancelled,
        MatchEventKind::Triggered => EngineEventKind::Triggered,
        MatchEventKind::Expired => EngineEventKind::Expired,
        MatchEventKind::Rejected => EngineEventKind::Rejected,
        MatchEventKind::Amended => EngineEventKind::Amended,
    };
    let side = match event.side {
        matchengine_raft::order_book::OrderSide::Buy => OrderSide::Buy,
        matchengine_raft::order_book::OrderSide::Sell => OrderSide::Sell,
    };
    if event.kind == MatchEventKind::Fill {
        if event.volume_unit != VolumeUnit::Base {
            return Err(IngestError::InvalidEvent {
                event_id,
                reason: "fill volume is not in base units".to_string(),
            });
        }
        let counterparty_sequence =
            event
                .counterparty_sequence
                .ok_or_else(|| IngestError::InvalidEvent {
                    event_id,
                    reason: "fill has no counterparty sequence".to_string(),
                })?;
        let notional = event
            .exact_quote_volume()
            .ok_or(IngestError::MatchDataUnavailable {
                event_id,
                field: "notional_overflow",
            })?;
        let taker_fee = event
            .exact_taker_fee()
            .ok_or(IngestError::MatchDataUnavailable {
                event_id,
                field: "taker_fee_overflow",
            })?;
        let maker_fee = event
            .exact_maker_fee()
            .ok_or(IngestError::MatchDataUnavailable {
                event_id,
                field: "maker_fee_overflow",
            })?;
        if notional <= matchengine_raft::order_book::Fixed::ZERO
            || event.volume <= matchengine_raft::order_book::Fixed::ZERO
        {
            return Err(IngestError::InvalidEvent {
                event_id,
                reason: "fill notional/volume is not positive".to_string(),
            });
        }
        let taker_fee_leg = fee_leg(event.taker_fee_asset, event_id)?;
        let maker_fee_leg = fee_leg(event.maker_fee_asset, event_id)?;
        return Ok(EngineEvent {
            event_id,
            kind,
            order_sequence: event.order_sequence,
            counterparty_sequence: Some(counterparty_sequence),
            previous_sequence: None,
            side,
            price: event.price,
            volume: event.volume,
            notional,
            taker_fee,
            taker_fee_leg,
            maker_fee,
            maker_fee_leg,
        });
    }

    if event.kind == MatchEventKind::Amended && event.previous_sequence.is_none() {
        return Err(IngestError::InvalidEvent {
            event_id,
            reason: "amended event has no previous sequence".to_string(),
        });
    }
    Ok(EngineEvent {
        event_id,
        kind,
        order_sequence: event.order_sequence,
        counterparty_sequence: event.counterparty_sequence,
        previous_sequence: event.previous_sequence,
        side,
        price: event.price,
        volume: event.volume,
        notional: matchengine_raft::order_book::Fixed::ZERO,
        taker_fee: matchengine_raft::order_book::Fixed::ZERO,
        taker_fee_leg: FeeLeg::Quote,
        maker_fee: matchengine_raft::order_book::Fixed::ZERO,
        maker_fee_leg: FeeLeg::Quote,
    })
}

fn fee_leg(value: Option<FeeAsset>, event_id: EventId) -> Result<FeeLeg, IngestError> {
    value
        .map(|asset| match asset {
            FeeAsset::Base => FeeLeg::Base,
            FeeAsset::Quote => FeeLeg::Quote,
        })
        .ok_or_else(|| IngestError::InvalidEvent {
            event_id,
            reason: "fill has no fee asset".to_string(),
        })
}

#[derive(Debug)]
pub enum IngestError {
    Engine(String),
    Ledger(String),
    LeaseLost,
    Rejected(LedgerErrorCode),
    CursorExpired {
        cursor: EventId,
        oldest: EventId,
    },
    MatchDataUnavailable {
        event_id: EventId,
        field: &'static str,
    },
    InvalidEvent {
        event_id: EventId,
        reason: String,
    },
}

impl IngestError {
    fn from_client(error: ClientError) -> Self {
        match error {
            ClientError::Status(status) => Self::Ledger(status.to_string()),
            other => Self::Ledger(other.to_string()),
        }
    }
}

impl fmt::Display for IngestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Engine(message) => write!(f, "engine event source: {message}"),
            Self::Ledger(message) => write!(f, "ledger sink: {message}"),
            Self::LeaseLost => write!(f, "ingestor lease is held by another worker"),
            Self::Rejected(code) => write!(f, "ledger rejected ingest: {}", code.as_str()),
            Self::CursorExpired { cursor, oldest } => write!(
                f,
                "ledger cursor {}:{} is older than retained engine event {}:{}",
                cursor.log_index, cursor.ordinal, oldest.log_index, oldest.ordinal
            ),
            Self::MatchDataUnavailable { event_id, field } => write!(
                f,
                "engine event {}:{} has unavailable {field}",
                event_id.log_index, event_id.ordinal
            ),
            Self::InvalidEvent { event_id, reason } => write!(
                f,
                "invalid engine event {}:{}: {reason}",
                event_id.log_index, event_id.ordinal
            ),
        }
    }
}

impl std::error::Error for IngestError {}

#[cfg(test)]
mod tests {
    use super::*;
    use matchengine_raft::order_book::FeeAsset;
    use matchengine_raft::order_book::Fixed;
    use matchengine_raft::order_book::MatchErrors;
    use matchengine_raft::order_book::OrderSide as EngineSide;
    use matchengine_raft::order_book::VolumeUnit;

    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;

    use crate::LedgerState;
    use crate::types::AssetId;
    use crate::types::LedgerCommand;
    use crate::types::OrderSide;

    const BASE: AssetId = 1;
    const QUOTE: AssetId = 2;

    #[tokio::test]
    async fn retry_with_timeout_retries_then_succeeds() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = attempts.clone();
        let value = retry_with_timeout(
            move || {
                let attempt = counter.fetch_add(1, Ordering::Relaxed);
                async move {
                    if attempt < 2 {
                        Err(IngestError::Engine("election in progress".to_string()))
                    } else {
                        Ok(7)
                    }
                }
            },
            Duration::from_secs(5),
            Duration::from_millis(1),
            Duration::from_millis(2),
        )
        .await
        .unwrap();
        assert_eq!(7, value);
        assert_eq!(3, attempts.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn retry_with_timeout_stops_at_the_deadline() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = attempts.clone();
        let error = retry_with_timeout(
            move || {
                counter.fetch_add(1, Ordering::Relaxed);
                async { Err::<(), _>(IngestError::Engine("still leaderless".to_string())) }
            },
            Duration::ZERO,
            Duration::from_millis(1),
            Duration::from_millis(1),
        )
        .await
        .unwrap_err();
        assert_eq!("engine event source: still leaderless", error.to_string());
        assert_eq!(1, attempts.load(Ordering::Relaxed));
    }

    struct FakeSource {
        page: EventsResponse,
        last_after: Option<EventId>,
    }

    #[async_trait]
    impl EngineEventSource for FakeSource {
        async fn page(
            &mut self,
            after: Option<EventId>,
            _limit: usize,
            _wait_ms: u64,
        ) -> Result<EventsResponse, IngestError> {
            self.last_after = after;
            Ok(self.page.clone())
        }
    }

    struct FakeSink {
        state: LedgerState,
    }

    #[async_trait]
    impl LedgerSink for FakeSink {
        async fn submit(&mut self, command: LedgerCommand) -> Result<LedgerResponse, IngestError> {
            Ok(self.state.apply(&command))
        }

        async fn cursor(
            &mut self,
            target: u64,
            engine_id: u64,
        ) -> Result<Option<EventId>, IngestError> {
            Ok(self.state.engine_cursor(target, engine_id))
        }

        async fn set_close_only(&mut self, target: u64, reason: &str) -> Result<(), IngestError> {
            let response = self.state.apply(&LedgerCommand::SetTargetStatus {
                target,
                close_only: true,
                reason: reason.to_string(),
            });
            assert!(response.is_ok(), "{response}");
            Ok(())
        }
    }

    fn event_id(log_index: u64, ordinal: u32) -> EventId {
        EventId { log_index, ordinal }
    }

    fn fill_event(log_index: u64, ordinal: u32, taker: u64, maker: u64) -> MatchEvent {
        MatchEvent {
            event_id: event_id(log_index, ordinal),
            kind: MatchEventKind::Fill,
            order_sequence: taker,
            side: EngineSide::Buy,
            counterparty_sequence: Some(maker),
            previous_sequence: None,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(4),
            quote_volume: Fixed::from_units(400),
            volume_unit: VolumeUnit::Base,
            taker_fee_asset: Some(FeeAsset::Quote),
            maker_fee_asset: Some(FeeAsset::Quote),
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
            error: MatchErrors::NONE,
            reason: None,
        }
    }

    fn page(events: Vec<MatchEvent>) -> EventsResponse {
        let last = events.last().map(|event| event.event_id);
        EventsResponse {
            events,
            next_after: last,
            oldest_event_id: Some(event_id(1, 0)),
            last_event_id: last,
            has_more: false,
        }
    }

    fn engine_order(
        side: OrderSide,
        price: i128,
        volume: i128,
    ) -> matchengine_raft::order_book::Order {
        let side = match side {
            OrderSide::Buy => matchengine_raft::order_book::OrderSide::Buy,
            OrderSide::Sell => matchengine_raft::order_book::OrderSide::Sell,
        };
        let mut order = matchengine_raft::order_book::Order::new(
            side,
            Fixed::from_units(price),
            Fixed::from_units(volume),
            0,
        );
        order.symbol_id = 1;
        order
    }

    fn seeded_state() -> LedgerState {
        let mut state = LedgerState::default();
        let mut apply = |command| {
            let response = state.apply(&command);
            assert!(response.is_ok(), "{response}");
        };
        apply(LedgerCommand::Deposit {
            user: 7,
            asset: QUOTE,
            amount: Fixed::from_units(10_000),
            external_ref: 1,
        });
        apply(LedgerCommand::Deposit {
            user: 8,
            asset: BASE,
            amount: Fixed::from_units(10),
            external_ref: 2,
        });
        apply(LedgerCommand::PlaceIntent {
            order_id: 100,
            client_key: 900,
            user: 7,
            target: 1,
            side: OrderSide::Buy,
            base_asset: BASE,
            quote_asset: QUOTE,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(10),
            hold_id: 1_100,
            hold_asset: QUOTE,
            hold_amount: Fixed::from_units(1_000),
            engine_order: engine_order(OrderSide::Buy, 100, 10),
        });
        apply(LedgerCommand::PlaceIntent {
            order_id: 200,
            client_key: 901,
            user: 8,
            target: 1,
            side: OrderSide::Sell,
            base_asset: BASE,
            quote_asset: QUOTE,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(10),
            hold_id: 1_200,
            hold_asset: BASE,
            hold_amount: Fixed::from_units(10),
            engine_order: engine_order(OrderSide::Sell, 100, 10),
        });
        apply(LedgerCommand::BindOrder {
            order_id: 100,
            engine_id: 7,
            engine_sequence: 10,
        });
        apply(LedgerCommand::BindOrder {
            order_id: 200,
            engine_id: 7,
            engine_sequence: 20,
        });
        state
    }

    #[tokio::test]
    async fn ingests_a_fill_page_and_advances_the_cursor() {
        let sink = FakeSink {
            state: seeded_state(),
        };
        let source = FakeSource {
            page: page(vec![fill_event(1, 0, 10, 20)]),
            last_after: None,
        };
        let mut ingestor = Ingestor::new(source, sink, IngestConfig::new(1, 7))
            .await
            .unwrap();
        let report = ingestor.run_once().await.unwrap();
        assert_eq!(report.fetched, 1);
        assert_eq!(report.applied, 1);
        assert_eq!(report.skipped, 0);
        assert_eq!(report.cursor, Some(event_id(1, 0)));
        let state = ingestor.ledger.state.clone();
        assert_eq!(
            state.order(100).unwrap().filled_volume,
            Fixed::from_units(4)
        );
        assert_eq!(
            state.order(100).unwrap().state,
            crate::types::OrderState::PartiallyFilled
        );
        state.validate().unwrap();
    }

    #[tokio::test]
    async fn overflowed_notional_stops_without_advancing() {
        let sink = FakeSink {
            state: seeded_state(),
        };
        let mut event = fill_event(1, 0, 10, 20);
        event.error = MatchErrors::NOTIONAL_OVERFLOW;
        let source = FakeSource {
            page: page(vec![event]),
            last_after: None,
        };
        let mut ingestor = Ingestor::new(source, sink, IngestConfig::new(1, 7))
            .await
            .unwrap();
        let error = ingestor.run_once().await.unwrap_err();
        assert!(matches!(
            error,
            IngestError::MatchDataUnavailable {
                field: "notional_overflow",
                ..
            }
        ));
        assert_eq!(ingestor.cursor(), None);
        assert_eq!(
            ingestor.ledger.state.order(100).unwrap().filled_volume,
            Fixed::ZERO
        );
        let status = ingestor
            .ledger
            .state
            .target_status()
            .get(&1)
            .expect("fatal ingest errors close the target");
        assert!(status.close_only);
        assert!(status.reason.contains("notional_overflow"));
    }

    #[tokio::test]
    async fn unknown_sequence_waits_for_the_bind_grace_then_closes() {
        let sink = FakeSink {
            state: seeded_state(),
        };
        let source = FakeSource {
            page: page(vec![fill_event(1, 0, 10, 999)]),
            last_after: None,
        };
        let mut config = IngestConfig::new(1, 7);
        config.unknown_sequence_grace = Duration::from_millis(50);
        let mut ingestor = Ingestor::new(source, sink, config).await.unwrap();

        // The inline BFF binds just after the engine write; the first rejection
        // must not close the target.
        let error = ingestor.run_once().await.unwrap_err();
        assert!(matches!(
            error,
            IngestError::Rejected(LedgerErrorCode::UnknownSequence)
        ));
        assert_eq!(ingestor.cursor(), None);
        assert_eq!(
            ingestor.ledger.state.held(7, QUOTE),
            Fixed::from_units(1_000)
        );
        assert!(
            !ingestor
                .ledger
                .state
                .target_status()
                .get(&1)
                .is_some_and(|status| status.close_only),
            "the grace must keep the target open"
        );

        // A genuinely unbound fill still closes after the grace expires.
        sleep(Duration::from_millis(80)).await;
        let error = ingestor.run_once().await.unwrap_err();
        assert!(matches!(
            error,
            IngestError::Rejected(LedgerErrorCode::UnknownSequence)
        ));
        let status = ingestor
            .ledger
            .state
            .target_status()
            .get(&1)
            .expect("an expired grace closes the target");
        assert!(status.close_only);
        assert!(status.reason.contains("unknown_sequence"));
    }

    #[tokio::test]
    async fn amend_pending_waits_for_confirm_grace_then_closes() {
        let mut state = seeded_state();
        let amend = state.apply(&LedgerCommand::AmendIntent {
            order_id: 100,
            new_price: Fixed::from_units(101),
            new_volume: Fixed::from_units(10),
            new_hold_amount: Fixed::from_units(1_010),
        });
        assert!(amend.is_ok(), "{amend}");
        let sink = FakeSink { state };
        let source = FakeSource {
            page: page(vec![fill_event(1, 0, 10, 20)]),
            last_after: None,
        };
        let mut config = IngestConfig::new(1, 7);
        config.unknown_sequence_grace = Duration::from_millis(50);
        let mut ingestor = Ingestor::new(source, sink, config).await.unwrap();

        // A fill racing the dispatcher's ConfirmAmend is transient: the first
        // rejection must not close the target.
        let error = ingestor.run_once().await.unwrap_err();
        assert!(matches!(
            error,
            IngestError::Rejected(LedgerErrorCode::AmendPending)
        ));
        assert_eq!(ingestor.cursor(), None);
        assert!(
            !ingestor
                .ledger
                .state
                .target_status()
                .get(&1)
                .is_some_and(|status| status.close_only),
            "the amend grace must keep the target open"
        );

        // A pending amend that never confirms still closes after the grace.
        sleep(Duration::from_millis(80)).await;
        let error = ingestor.run_once().await.unwrap_err();
        assert!(matches!(
            error,
            IngestError::Rejected(LedgerErrorCode::AmendPending)
        ));
        let status = ingestor
            .ledger
            .state
            .target_status()
            .get(&1)
            .expect("an expired grace closes the target");
        assert!(status.close_only);
        assert!(status.reason.contains("amend_pending"));
    }

    #[tokio::test]
    async fn cursor_older_than_retained_events_is_fatal_until_operator_action() {
        let state = seeded_state();
        let mut sink = FakeSink { state };
        // Pretend the ledger already applied an event the engine no longer retains.
        let command = LedgerCommand::ApplyEngineEvents {
            target: 1,
            engine_id: 7,
            events: vec![EngineEvent {
                event_id: event_id(1, 0),
                kind: EngineEventKind::Rested,
                order_sequence: 10,
                counterparty_sequence: None,
                previous_sequence: None,
                side: OrderSide::Buy,
                price: Fixed::from_units(100),
                volume: Fixed::from_units(10),
                notional: Fixed::ZERO,
                taker_fee: Fixed::ZERO,
                taker_fee_leg: FeeLeg::Quote,
                maker_fee: Fixed::ZERO,
                maker_fee_leg: FeeLeg::Quote,
            }],
        };
        assert!(sink.state.apply(&command).is_ok());
        let mut page = page(vec![fill_event(5, 0, 10, 20)]);
        page.oldest_event_id = Some(event_id(3, 0));
        let source = FakeSource {
            page,
            last_after: None,
        };
        let mut ingestor = Ingestor::new(source, sink, IngestConfig::new(1, 7))
            .await
            .unwrap();
        let error = ingestor.run_once().await.unwrap_err();
        assert!(matches!(error, IngestError::CursorExpired { .. }));
        let status = ingestor
            .ledger
            .state
            .target_status()
            .get(&1)
            .expect("expired cursor must close the target");
        assert!(status.close_only);
        assert!(status.reason.contains("older than retained engine event"));
        // The gate is retried on a cadence, not on every backoff tick.
        let seq = ingestor.ledger.state.seq();
        let error = ingestor.run_once().await.unwrap_err();
        assert!(matches!(error, IngestError::CursorExpired { .. }));
        assert_eq!(ingestor.ledger.state.seq(), seq);
    }

    #[test]
    fn fill_conversion_preserves_exact_fields() {
        let event = engine_event_from_match(&fill_event(9, 1, 10, 20)).unwrap();
        assert_eq!(event.event_id, event_id(9, 1));
        assert_eq!(event.kind, EngineEventKind::Fill);
        assert_eq!(event.notional, Fixed::from_units(400));
        assert_eq!(event.taker_fee_leg, FeeLeg::Quote);
    }

    #[test]
    fn non_fill_conversion_keeps_lifecycle_identity() {
        let mut event = fill_event(9, 2, 10, 20);
        event.kind = MatchEventKind::Cancelled;
        event.counterparty_sequence = None;
        event.taker_fee_asset = None;
        event.maker_fee_asset = None;
        let event = engine_event_from_match(&event).unwrap();
        assert_eq!(event.kind, EngineEventKind::Cancelled);
        assert_eq!(event.order_sequence, 10);
    }

    struct CountingSource {
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        page: EventsResponse,
    }

    #[async_trait]
    impl EngineEventSource for CountingSource {
        async fn page(
            &mut self,
            _after: Option<EventId>,
            _limit: usize,
            _wait_ms: u64,
        ) -> Result<EventsResponse, IngestError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            Ok(self.page.clone())
        }
    }

    #[tokio::test]
    async fn a_standby_ingestor_does_not_fetch_or_apply() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        use std::sync::atomic::AtomicUsize;
        use std::sync::atomic::Ordering;

        use crate::lease::LeasedLedger;

        let calls = Arc::new(AtomicUsize::new(0));
        let source = CountingSource {
            calls: calls.clone(),
            page: page(vec![fill_event(1, 0, 10, 20)]),
        };
        let sink = LeasedLedger::new(
            FakeSink {
                state: seeded_state(),
            },
            Arc::new(AtomicBool::new(false)),
        );
        let mut ingestor = Ingestor::new(source, sink, IngestConfig::new(1, 7))
            .await
            .unwrap();
        let started = Instant::now();
        let report = ingestor.run_once().await.unwrap();
        assert!(started.elapsed() >= Duration::from_millis(200));
        assert_eq!(0, report.fetched);
        assert_eq!(0, report.applied);
        assert_eq!(0, calls.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn leased_ledger_blocks_writes_until_the_lease_is_held() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        use std::sync::atomic::Ordering;

        use crate::lease::LeasedLedger;

        let owned = Arc::new(AtomicBool::new(false));
        let mut sink = LeasedLedger::new(
            FakeSink {
                state: seeded_state(),
            },
            owned.clone(),
        );
        let command = LedgerCommand::Noop;
        assert!(matches!(
            sink.submit(command.clone()).await,
            Err(IngestError::LeaseLost)
        ));
        owned.store(true, Ordering::Release);
        assert!(sink.submit(command).await.is_ok());
    }
}
