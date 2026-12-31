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

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::time::Duration;
use std::time::Instant;

use async_trait::async_trait;
use matchengine_ledger_kit::grpc_client::GrpcClientProfile;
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
use matchengine_service::Backoff;
use matchengine_service::FailureLog;
use tokio::time::sleep;
use tonic::Streaming;
use tonic::transport::Channel;
use tracing::info;
use tracing::warn;

use crate::ingest_status::IngestSnapshot;
use crate::ingest_status::SharedIngestSnapshot;

use crate::client::ClientError;
use crate::client::LedgerClient;
use crate::types::EngineEvent;
use crate::types::EngineEventKind;
use crate::types::FeeLeg;
use crate::types::LedgerCommand;
use crate::types::LedgerErrorCode;
use crate::types::LedgerOutcome;
use crate::types::LedgerResponse;
use crate::types::OrderSide;
use crate::types::PostingRole;
use crate::types::SpotPosting;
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
const ROUTER_LOG_INTERVAL: Duration = Duration::from_secs(30);
const ROUTER_RECONNECT_BACKOFF_MAX: Duration = Duration::from_secs(2);
const UNBOUND_RETRY_INITIAL: Duration = Duration::from_micros(250);
const UNBOUND_RETRY_MAX: Duration = Duration::from_millis(250);

/// Initial `EventsStatus` lookups can race an election or a rolling Service.
const TAIL_STATUS_TIMEOUT: Duration = Duration::from_secs(10);
const TAIL_RETRY_INITIAL: Duration = Duration::from_millis(100);
const TAIL_RETRY_MAX: Duration = Duration::from_secs(2);

fn event_client(raft_addr: &str) -> Result<EventServiceClient<Channel>, IngestError> {
    let endpoint = GrpcClientProfile::default()
        .endpoint(raft_addr)
        .map_err(IngestError::Engine)?;
    Ok(EventServiceClient::new(endpoint.connect_lazy())
        .max_decoding_message_size(MAX_MESSAGE_SIZE)
        .max_encoding_message_size(MAX_MESSAGE_SIZE))
}

fn engine_api_client(raft_addr: &str) -> Result<MatchEngineApiClient<Channel>, IngestError> {
    let endpoint = GrpcClientProfile::default()
        .endpoint(raft_addr)
        .map_err(IngestError::Engine)?;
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
    /// BFF or ledger dispatcher binds/confirms in a separate ledger entry
    /// shortly after the engine write, so the ingestor can observe a fill
    /// before that entry lands. A short grace turns the normal race into a
    /// retry instead of a close-only incident; a genuinely stuck page still
    /// closes the target once the grace expires.
    pub unknown_sequence_grace: Duration,
    /// Minimum spacing between identical `ledger ingest stalled` warnings.
    /// Repeated retry races are counted and reported as `suppressed` on the
    /// next warning instead of flooding the worker log.
    pub stall_log_interval: Duration,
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
            stall_log_interval: Duration::from_secs(30),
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
    /// `UnknownSequence` rejections retried inside the bind grace (normal
    /// engine-write/ledger-bind race) and grace expirations that latched the
    /// close-only gate.
    pub unknown_sequence_retries: u64,
    pub unknown_sequence_grace_expired: u64,
    /// Same counters for the transient pending-amend rejection.
    pub amend_pending_retries: u64,
    pub amend_pending_grace_expired: u64,
    /// Close-only gate publications attempted after a fatal ingest stall.
    pub close_only_publishes: u64,
    pub close_only_publish_failures: u64,
    /// True while this worker is stalled with the close-only gate published;
    /// cleared when a page applies again (the replicated gate itself stays
    /// until an operator opens the target).
    pub close_only_active: bool,
    /// Rate-limited warning emission and suppression counters.
    pub stall_warnings: u64,
    pub suppressed_stall_logs: u64,
    pub stall_recoveries: u64,
    /// Idle polls while this replica does not own the Kubernetes Lease.
    pub standby_polls: u64,
    /// Observed engine tail log index minus the replicated consumed cursor.
    pub cursor_lag_logs: u64,
    pub has_more: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IngestReport {
    pub fetched: usize,
    pub applied: u32,
    pub skipped: u32,
    pub cursor: Option<EventId>,
}

/// Ledger operations needed by the multi-shard spot router.
#[async_trait]
pub trait SpotRouterLedger: Send + Sync {
    async fn router_cursor(
        &mut self,
        target: u64,
        engine_id: u64,
    ) -> Result<Option<EventId>, IngestError>;

    async fn router_order_by_sequence(
        &self,
        target: u64,
        sequence: u64,
    ) -> Result<Option<crate::types::OrderView>, IngestError>;

    async fn router_submit(&self, command: &LedgerCommand) -> Result<LedgerResponse, IngestError>;
}

#[async_trait]
impl SpotRouterLedger for LedgerClient {
    async fn router_cursor(
        &mut self,
        target: u64,
        engine_id: u64,
    ) -> Result<Option<EventId>, IngestError> {
        self.cursor(target, engine_id)
            .await
            .map_err(IngestError::from_client)
    }

    async fn router_order_by_sequence(
        &self,
        target: u64,
        sequence: u64,
    ) -> Result<Option<crate::types::OrderView>, IngestError> {
        self.order_by_sequence_shared(target, sequence)
            .await
            .map_err(IngestError::from_client)
    }

    async fn router_submit(&self, command: &LedgerCommand) -> Result<LedgerResponse, IngestError> {
        self.submit_shared(command)
            .await
            .map_err(IngestError::from_client)
    }
}

/// One spot shard the multi-shard router can post into.
pub struct SpotRouterCell<L = LedgerClient> {
    pub cell: u32,
    pub ledger: L,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SpotRouterStats {
    pub pages: u64,
    pub events: u64,
    pub applied: u64,
    pub postings: u64,
    pub cross_cell: u64,
    pub skipped: u64,
    pub failures: u64,
    pub unbound_retries: u64,
    pub close_only_publishes: u64,
    pub close_only_publish_failures: u64,
    pub halted: bool,
}

#[derive(Debug)]
enum SpotRouteError {
    Unbound(u64),
    Ledger(IngestError),
}

#[derive(Debug, Clone)]
enum SpotRouterOp {
    /// Same-shard fills keep the atomic two-sided settlement path.
    Events(Vec<EngineEvent>),
    /// One shard's side of a cross-shard fill or lifecycle event.
    Postings(Vec<SpotPosting>),
}

fn push_spot_event(ops: &mut BTreeMap<u32, Vec<SpotRouterOp>>, cell: u32, event: EngineEvent) {
    let list = ops.entry(cell).or_default();
    if let Some(SpotRouterOp::Events(events)) = list.last_mut() {
        events.push(event);
    } else {
        list.push(SpotRouterOp::Events(vec![event]));
    }
}

fn push_spot_posting(ops: &mut BTreeMap<u32, Vec<SpotRouterOp>>, cell: u32, posting: SpotPosting) {
    let list = ops.entry(cell).or_default();
    if let Some(SpotRouterOp::Postings(postings)) = list.last_mut() {
        postings.push(posting);
    } else {
        list.push(SpotRouterOp::Postings(vec![posting]));
    }
}

fn spot_posting_for(
    event: &EngineEvent,
    order_sequence: u64,
    fee: matchengine_raft::order_book::Fixed,
    fee_leg: FeeLeg,
    role: PostingRole,
) -> SpotPosting {
    SpotPosting {
        event_id: event.event_id,
        kind: event.kind,
        order_sequence,
        counterparty_sequence: event.counterparty_sequence,
        previous_sequence: event.previous_sequence,
        side: event.side,
        price: event.price,
        volume: event.volume,
        notional: event.notional,
        fee,
        fee_leg,
        role,
    }
}

/// Lifecycle events that carry no ledger postings when the engine sequence was
/// never bound. The ledger state machine already ignores unbound lifecycle
/// events; the multi-shard router must skip them too instead of latching
/// close-only forever while waiting for a binding that will never appear.
fn ignorable_unbound_lifecycle(kind: EngineEventKind) -> bool {
    matches!(kind, EngineEventKind::Rejected)
}

/// Spot sequence→shard router. Consumes each engine target stream once,
/// resolves sequences through the shards' replicated order tables, keeps
/// same-shard fills atomic, and splits cross-shard fills into one clearing
/// posting per shard.
pub struct SpotRouter<E: EngineEventSource, L: SpotRouterLedger = LedgerClient> {
    engine: E,
    cells: Vec<SpotRouterCell<L>>,
    target: u64,
    engine_id: u64,
    page_limit: usize,
    poll: Duration,
    cursor: Option<EventId>,
    cell_cursors: Vec<Option<EventId>>,
    bindings: std::collections::HashMap<u64, u32>,
    engine_failures: FailureLog,
    ledger_failures: FailureLog,
    close_only_failures: FailureLog,
    close_only_reason: Option<String>,
    close_only_published: Vec<bool>,
    retry_backoff: Backoff,
    stats: SpotRouterStats,
    unbound_grace: Duration,
}

impl<E: EngineEventSource, L: SpotRouterLedger> SpotRouter<E, L> {
    pub fn new(
        engine: E,
        cells: Vec<SpotRouterCell<L>>,
        target: u64,
        engine_id: u64,
        page_limit: usize,
        poll: Duration,
    ) -> Result<Self, IngestError> {
        if cells.is_empty() {
            return Err(IngestError::Ledger(
                "spot router needs at least one shard".to_string(),
            ));
        }
        let mut seen = std::collections::HashSet::new();
        for cell in &cells {
            if !seen.insert(cell.cell) {
                return Err(IngestError::Ledger(format!(
                    "duplicate spot router cell {}",
                    cell.cell
                )));
            }
        }
        let cell_count = cells.len();
        Ok(Self {
            engine,
            cells,
            target,
            engine_id,
            page_limit: page_limit.clamp(1, 1000),
            poll,
            cursor: None,
            cell_cursors: vec![None; cell_count],
            bindings: std::collections::HashMap::new(),
            engine_failures: FailureLog::new(ROUTER_LOG_INTERVAL),
            ledger_failures: FailureLog::new(ROUTER_LOG_INTERVAL),
            close_only_failures: FailureLog::new(ROUTER_LOG_INTERVAL),
            close_only_reason: None,
            close_only_published: vec![false; cell_count],
            retry_backoff: Backoff::new(
                poll.max(Duration::from_millis(25)),
                ROUTER_RECONNECT_BACKOFF_MAX,
            ),
            stats: SpotRouterStats::default(),
            unbound_grace: Duration::from_secs(5),
        })
    }

    pub fn with_unbound_grace(mut self, grace: Duration) -> Self {
        self.unbound_grace = grace;
        self
    }

    pub fn stats(&self) -> SpotRouterStats {
        self.stats
    }

    pub fn cursor(&self) -> Option<EventId> {
        self.cursor
    }

    /// Restores the router cursor. Existing shards keep their cursor; a newly
    /// added shard without a cursor replays from the anchor cursor with empty
    /// postings until it catches up.
    pub async fn start(&mut self, start_at_tail: Option<EventId>) -> Result<(), IngestError> {
        let mut cursors = Vec::with_capacity(self.cells.len());
        for cell in &mut self.cells {
            cursors.push(
                cell.ledger
                    .router_cursor(self.target, self.engine_id)
                    .await?,
            );
        }
        self.cell_cursors = cursors;
        self.cursor = self.cell_cursors.iter().flatten().min().copied();
        if self.cursor.is_none() {
            self.cursor = start_at_tail;
        }
        Ok(())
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

    async fn resolve_cell(&mut self, sequence: u64) -> Result<Option<u32>, IngestError> {
        if let Some(cell) = self.bindings.get(&sequence).copied() {
            return Ok(Some(cell));
        }
        for index in 0..self.cells.len() {
            let cell = self.cells[index].cell;
            let found = self.cells[index]
                .ledger
                .router_order_by_sequence(self.target, sequence)
                .await?;
            if found.is_some() {
                self.bindings.insert(sequence, cell);
                return Ok(Some(cell));
            }
        }
        Ok(None)
    }

    async fn route_page(
        &mut self,
        events: &[EngineEvent],
    ) -> Result<(BTreeMap<u32, Vec<SpotRouterOp>>, u64), SpotRouteError> {
        let mut ops: BTreeMap<u32, Vec<SpotRouterOp>> = BTreeMap::new();
        let mut cross_cell = 0u64;
        for event in events {
            match event.kind {
                EngineEventKind::Fill => {
                    let taker = match self.resolve_cell(event.order_sequence).await {
                        Ok(Some(cell)) => cell,
                        Ok(None) => return Err(SpotRouteError::Unbound(event.order_sequence)),
                        Err(error) => return Err(SpotRouteError::Ledger(error)),
                    };
                    let maker_sequence = match event.counterparty_sequence {
                        Some(sequence) => sequence,
                        None => return Err(SpotRouteError::Unbound(event.order_sequence)),
                    };
                    let maker = match self.resolve_cell(maker_sequence).await {
                        Ok(Some(cell)) => cell,
                        Ok(None) => return Err(SpotRouteError::Unbound(maker_sequence)),
                        Err(error) => return Err(SpotRouteError::Ledger(error)),
                    };
                    if taker == maker {
                        push_spot_event(&mut ops, taker, *event);
                    } else {
                        cross_cell += 1;
                        let taker_posting = spot_posting_for(
                            event,
                            event.order_sequence,
                            event.taker_fee,
                            event.taker_fee_leg,
                            PostingRole::Taker,
                        );
                        let maker_posting = spot_posting_for(
                            event,
                            maker_sequence,
                            event.maker_fee,
                            event.maker_fee_leg,
                            PostingRole::Maker,
                        );
                        push_spot_posting(&mut ops, taker, taker_posting);
                        push_spot_posting(&mut ops, maker, maker_posting);
                    }
                }
                EngineEventKind::Amended => {
                    let previous = event.previous_sequence.unwrap_or(event.order_sequence);
                    let sequence = if self.bindings.contains_key(&event.order_sequence) {
                        Some(event.order_sequence)
                    } else if self.bindings.contains_key(&previous) {
                        Some(previous)
                    } else {
                        match self.resolve_cell(event.order_sequence).await {
                            Ok(Some(_)) => Some(event.order_sequence),
                            Ok(None) => match self.resolve_cell(previous).await {
                                Ok(Some(_)) => Some(previous),
                                Ok(None) => None,
                                Err(error) => return Err(SpotRouteError::Ledger(error)),
                            },
                            Err(error) => return Err(SpotRouteError::Ledger(error)),
                        }
                    };
                    let Some(sequence) = sequence else {
                        // The ledger state machine ignores an amendment for an
                        // order it never bound; do not stall the target on one.
                        continue;
                    };
                    let cell = match self.bindings.get(&sequence).copied() {
                        Some(cell) => cell,
                        None => return Err(SpotRouteError::Unbound(event.order_sequence)),
                    };
                    // The engine may fill the amended order later in this same
                    // page. Remember its new sequence locally until the page
                    // applies the amendment and persists the new binding.
                    self.bindings.insert(event.order_sequence, cell);
                    let mut posting = spot_posting_for(
                        event,
                        event.order_sequence,
                        matchengine_raft::order_book::Fixed::ZERO,
                        FeeLeg::Quote,
                        PostingRole::Taker,
                    );
                    posting.previous_sequence = Some(previous);
                    push_spot_posting(&mut ops, cell, posting);
                }
                _ => {
                    let cell = match self.resolve_cell(event.order_sequence).await {
                        Ok(Some(cell)) => cell,
                        Ok(None) if ignorable_unbound_lifecycle(event.kind) => continue,
                        Ok(None) => return Err(SpotRouteError::Unbound(event.order_sequence)),
                        Err(error) => return Err(SpotRouteError::Ledger(error)),
                    };
                    let posting = spot_posting_for(
                        event,
                        event.order_sequence,
                        matchengine_raft::order_book::Fixed::ZERO,
                        FeeLeg::Quote,
                        PostingRole::Taker,
                    );
                    push_spot_posting(&mut ops, cell, posting);
                }
            }
        }
        Ok((ops, cross_cell))
    }

    pub async fn tick(&mut self) {
        if self.stats.halted {
            self.retry_close_only().await;
            sleep(self.poll).await;
            return;
        }
        let page = match self
            .engine
            .page(
                self.cursor,
                self.page_limit,
                self.poll.as_millis().min(1000) as u64,
            )
            .await
        {
            Ok(page) => {
                if let Some(recovered) = self.engine_failures.succeed() {
                    info!(
                        target = self.target,
                        attempts = recovered.attempts,
                        elapsed_ms = recovered.elapsed_ms,
                        suppressed = recovered.suppressed,
                        "spot router engine read recovered"
                    );
                }
                page
            }
            Err(error) => {
                self.stats.failures = self.stats.failures.saturating_add(1);
                if let Some(notice) = self.engine_failures.fail() {
                    warn!(
                        %error,
                        target = self.target,
                        attempts = notice.attempts,
                        elapsed_ms = notice.elapsed_ms,
                        suppressed = notice.suppressed,
                        "spot router could not read events; retrying with backoff"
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
        self.stats.pages = self.stats.pages.saturating_add(1);
        self.stats.events = self.stats.events.saturating_add(page.events.len() as u64);
        let Some(page_cursor) = page.next_after.or(page.last_event_id).or(self.cursor) else {
            return;
        };
        let mut events = Vec::with_capacity(page.events.len());
        for event in &page.events {
            match engine_event_from_match(event) {
                Ok(event) => events.push(event),
                Err(error) => {
                    self.stats.failures = self.stats.failures.saturating_add(1);
                    self.close_only(&error.to_string()).await;
                    return;
                }
            }
        }
        let mut grace = self.unbound_grace;
        let mut unbound_retry = UNBOUND_RETRY_INITIAL;
        loop {
            let routed = match self.route_page(&events).await {
                Ok(routed) => routed,
                Err(SpotRouteError::Unbound(sequence)) if !grace.is_zero() => {
                    self.stats.unbound_retries = self.stats.unbound_retries.saturating_add(1);
                    let delay = unbound_retry.min(grace);
                    sleep(delay).await;
                    grace = grace.saturating_sub(delay);
                    unbound_retry = (unbound_retry * 2).min(UNBOUND_RETRY_MAX);
                    if grace.is_zero() {
                        self.close_only(&format!(
                            "router could not resolve engine sequence {sequence} within the grace window"
                        ))
                        .await;
                        return;
                    }
                    continue;
                }
                Err(SpotRouteError::Unbound(sequence)) => {
                    self.close_only(&format!(
                        "router could not resolve engine sequence {sequence}"
                    ))
                    .await;
                    return;
                }
                Err(SpotRouteError::Ledger(error)) => {
                    self.stats.failures = self.stats.failures.saturating_add(1);
                    if let Some(notice) = self.ledger_failures.fail() {
                        warn!(
                            %error,
                            target = self.target,
                            attempts = notice.attempts,
                            elapsed_ms = notice.elapsed_ms,
                            suppressed = notice.suppressed,
                            "spot router could not read shard bindings; retrying with backoff"
                        );
                    }
                    sleep(self.retry_backoff.next_delay()).await;
                    return;
                }
            };
            let (ops, cross_cell) = routed;
            // Cells are independent Raft groups. Apply this page across them
            // concurrently so a slow or uninvolved shard does not serialize
            // the whole router; each shard still applies its own ops in order.
            let work: Vec<(usize, u32, Vec<SpotRouterOp>)> = self
                .cells
                .iter()
                .enumerate()
                .filter_map(|(index, cell)| {
                    if self.cell_cursors[index].is_some_and(|cursor| cursor >= page_cursor) {
                        // This shard already applied the page (or is ahead of
                        // the router cursor after a partial multi-shard
                        // failure or restart), so do not replay its commands.
                        return None;
                    }
                    let cell_ops = ops.get(&cell.cell).cloned().unwrap_or_default();
                    Some((index, cell.cell, cell_ops))
                })
                .collect();
            let target = self.target;
            let engine_id = self.engine_id;
            let results =
                futures::future::join_all(work.into_iter().map(|(index, cell, cell_ops)| {
                    let ledger = &self.cells[index].ledger;
                    async move {
                        let result =
                            apply_spot_cell_ops(ledger, target, engine_id, cell_ops, page_cursor)
                                .await;
                        (index, cell, result)
                    }
                }))
                .await;
            let mut errors = Vec::new();
            for (index, cell, result) in results {
                match result {
                    Ok(posted) => {
                        self.stats.postings = self.stats.postings.saturating_add(posted);
                        self.cell_cursors[index] = Some(page_cursor);
                    }
                    Err(error) => errors.push((index, cell, error)),
                }
            }
            if let Some((_, cell, error)) = errors.into_iter().next() {
                match error {
                    IngestError::Rejected(LedgerErrorCode::UnknownSequence) if !grace.is_zero() => {
                        self.bindings.clear();
                        self.stats.unbound_retries = self.stats.unbound_retries.saturating_add(1);
                        let delay = unbound_retry.min(grace);
                        sleep(delay).await;
                        grace = grace.saturating_sub(delay);
                        unbound_retry = (unbound_retry * 2).min(UNBOUND_RETRY_MAX);
                        if grace.is_zero() {
                            self.close_only(&format!(
                                "router shard rejected page {page_cursor:?} with unknown sequence"
                            ))
                            .await;
                            return;
                        }
                        continue;
                    }
                    IngestError::Rejected(code) => {
                        // A deterministic ledger rejection (for example a
                        // conflicting duplicate_event or invalid fill) will
                        // never clear by retrying the same page. Latch the
                        // target close-only with the shard/page/code visible
                        // to operators, matching the single-shard ingestor.
                        warn!(
                            cell,
                            target = self.target,
                            ?page_cursor,
                            code = code.as_str(),
                            "spot router shard rejected page; moving target close-only"
                        );
                        self.close_only(&format!(
                            "router shard {cell} rejected page {page_cursor:?} with {} (target={})",
                            code.as_str(),
                            self.target
                        ))
                        .await;
                        return;
                    }
                    error => {
                        self.stats.failures = self.stats.failures.saturating_add(1);
                        if let Some(notice) = self.ledger_failures.fail() {
                            warn!(
                                cell,
                                %error,
                                target = self.target,
                                attempts = notice.attempts,
                                elapsed_ms = notice.elapsed_ms,
                                suppressed = notice.suppressed,
                                "spot router shard apply failed; retrying with backoff"
                            );
                        }
                        sleep(self.retry_backoff.next_delay()).await;
                        return;
                    }
                }
            }
            self.stats.cross_cell = self.stats.cross_cell.saturating_add(cross_cell);
            self.stats.applied = self.stats.applied.saturating_add(events.len() as u64);
            self.cursor = Some(page_cursor);
            self.retry_backoff.reset();
            if let Some(recovered) = self.ledger_failures.succeed() {
                info!(
                    target = self.target,
                    attempts = recovered.attempts,
                    elapsed_ms = recovered.elapsed_ms,
                    suppressed = recovered.suppressed,
                    "spot router shard apply recovered"
                );
            }
            return;
        }
    }

    async fn close_only(&mut self, reason: &str) {
        if self.stats.halted {
            return;
        }
        self.stats.halted = true;
        self.stats.failures = self.stats.failures.saturating_add(1);
        self.close_only_reason = Some(reason.to_string());
        self.close_only_published.fill(false);
        self.retry_close_only().await;
    }

    /// Publishes the close-only gate to every shard, retrying failed shards
    /// while the router remains halted. A silent publish failure would leave a
    /// target trading with a stopped event router, so this state is retained
    /// until every shard has acknowledged the replicated gate.
    async fn retry_close_only(&mut self) {
        let Some(reason) = self.close_only_reason.clone() else {
            return;
        };
        let mut last_error: Option<String> = None;
        for index in 0..self.cells.len() {
            if self.close_only_published[index] {
                continue;
            }
            let cell = self.cells[index].cell;
            let command = LedgerCommand::SetTargetStatus {
                target: self.target,
                close_only: true,
                reason: reason.clone(),
            };
            match self.cells[index].ledger.router_submit(&command).await {
                Ok(response) => match response.outcome {
                    LedgerOutcome::TargetStatus {
                        target,
                        close_only: true,
                    } if target == self.target => {
                        self.close_only_published[index] = true;
                    }
                    other => {
                        last_error = Some(format!(
                            "cell {cell} returned unexpected close-only response: {other:?}"
                        ));
                    }
                },
                Err(error) => {
                    last_error = Some(format!("cell {cell}: {error}"));
                }
            }
        }
        if self.close_only_published.iter().all(|published| *published) {
            self.stats.close_only_publishes = self.stats.close_only_publishes.saturating_add(1);
            self.close_only_reason = None;
            if let Some(recovered) = self.close_only_failures.succeed() {
                info!(
                    target = self.target,
                    reason,
                    cells = self.cells.len(),
                    attempts = recovered.attempts,
                    elapsed_ms = recovered.elapsed_ms,
                    suppressed = recovered.suppressed,
                    "spot router close-only gate publish recovered"
                );
            }
            warn!(
                target = self.target,
                reason,
                cells = self.cells.len(),
                "spot router moved target close-only"
            );
        } else {
            self.stats.close_only_publish_failures =
                self.stats.close_only_publish_failures.saturating_add(1);
            if let Some(notice) = self.close_only_failures.fail() {
                warn!(
                    target = self.target,
                    reason,
                    error = last_error
                        .as_deref()
                        .unwrap_or("unknown close-only publish error"),
                    attempts = notice.attempts,
                    elapsed_ms = notice.elapsed_ms,
                    suppressed = notice.suppressed,
                    "spot router could not publish close-only gate; retrying"
                );
            }
        }
    }
}

/// Applies one shard's ordered page commands and advances its replicated
/// cursor to `page_cursor`. Ops stay sequential within the shard so a rejected
/// page never advances past the failed command; the final cursor write is
/// omitted when the last op already reached the page boundary.
async fn apply_spot_cell_ops<L: SpotRouterLedger + ?Sized>(
    ledger: &L,
    target: u64,
    engine_id: u64,
    ops: Vec<SpotRouterOp>,
    page_cursor: EventId,
) -> Result<u64, IngestError> {
    let mut posted = 0u64;
    let mut last_cursor: Option<EventId> = None;
    for op in ops {
        let (command, cursor) = match op {
            SpotRouterOp::Events(events) => {
                let cursor = events.last().map_or(page_cursor, |event| event.event_id);
                (
                    LedgerCommand::ApplyEngineEvents {
                        target,
                        engine_id,
                        events,
                    },
                    cursor,
                )
            }
            SpotRouterOp::Postings(postings) => {
                posted += postings.len() as u64;
                let cursor = postings
                    .last()
                    .map_or(page_cursor, |posting| posting.event_id);
                (
                    LedgerCommand::ApplySpotPostings {
                        target,
                        engine_id,
                        cursor,
                        postings,
                    },
                    cursor,
                )
            }
        };
        let response = ledger.router_submit(&command).await?;
        check_spot_response(response)?;
        last_cursor = Some(last_cursor.map_or(cursor, |previous| previous.max(cursor)));
    }
    if last_cursor.is_none_or(|cursor| cursor < page_cursor) {
        let response = ledger
            .router_submit(&LedgerCommand::ApplySpotPostings {
                target,
                engine_id,
                cursor: page_cursor,
                postings: Vec::new(),
            })
            .await?;
        check_spot_response(response)?;
    }
    Ok(posted)
}

fn check_spot_response(response: LedgerResponse) -> Result<(), IngestError> {
    match response.outcome {
        LedgerOutcome::Ingested { .. } | LedgerOutcome::PostingsIngested { .. } => Ok(()),
        LedgerOutcome::Rejected { code } => Err(IngestError::Rejected(code)),
        other => Err(IngestError::Ledger(format!(
            "unexpected spot router response: {other:?}"
        ))),
    }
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
    unknown_sequence_expired: bool,
    amend_pending_expired: bool,
    engine_tail: Option<EventId>,
    stall: StallTracker,
    last_close_only_warn: Option<Instant>,
    snapshot: Option<SharedIngestSnapshot>,
}

#[derive(Debug, Default)]
struct StallTracker {
    active_since: Option<Instant>,
    attempts: u64,
    last_warn: Option<(Option<&'static str>, Instant)>,
    suppressed_since_warn: u64,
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
            unknown_sequence_expired: false,
            amend_pending_expired: false,
            engine_tail: None,
            stall: StallTracker::default(),
            last_close_only_warn: None,
            snapshot: None,
        })
    }

    /// Attaches a shared status snapshot updated after every page/attempt.
    pub fn with_snapshot(mut self, snapshot: SharedIngestSnapshot) -> Self {
        self.snapshot = Some(snapshot);
        self.publish_snapshot();
        self
    }

    /// Current point-in-time status (without the external Lease flag).
    pub fn snapshot(&self) -> IngestSnapshot {
        let now = Instant::now();
        IngestSnapshot {
            target: self.config.target,
            engine_id: self.config.engine_id,
            stats: self.stats,
            cursor: self.cursor,
            engine_tail: self.engine_tail,
            stalled: self.stall.active_since.is_some(),
            stall_elapsed_ms: self.stall.active_since.map_or(0, |since| {
                saturating_ms(now.saturating_duration_since(since))
            }),
            stall_attempts: self.stall.attempts,
            grace_remaining_ms: self.grace_remaining_ms(now),
        }
    }

    /// Publishes the current snapshot to the optional status listener.
    pub fn publish_snapshot(&self) {
        if let Some(shared) = &self.snapshot {
            let mut guard = shared
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *guard = self.snapshot();
        }
    }

    fn grace_remaining_ms(&self, now: Instant) -> u64 {
        let grace = self.config.unknown_sequence_grace;
        let unknown = self
            .unknown_sequence_since
            .filter(|_| !self.unknown_sequence_expired)
            .map(|since| grace.saturating_sub(now.saturating_duration_since(since)));
        let amend = self
            .amend_pending_since
            .filter(|_| !self.amend_pending_expired)
            .map(|since| grace.saturating_sub(now.saturating_duration_since(since)));
        unknown
            .into_iter()
            .chain(amend)
            .max()
            .map_or(0, saturating_ms)
    }

    fn refresh_lag(&mut self) {
        self.stats.cursor_lag_logs = match (self.engine_tail, self.cursor) {
            (Some(tail), Some(cursor)) => tail.log_index.saturating_sub(cursor.log_index),
            _ => 0,
        };
    }

    fn observe_page_tail(&mut self, tail: Option<EventId>, has_more: bool) {
        if let Some(tail) = tail
            && self.engine_tail.is_none_or(|previous| tail > previous)
        {
            self.engine_tail = Some(tail);
        }
        self.stats.has_more = has_more;
        self.refresh_lag();
    }

    fn clear_grace_state(&mut self) {
        self.unknown_sequence_anchor = None;
        self.unknown_sequence_since = None;
        self.unknown_sequence_expired = false;
        self.amend_pending_anchor = None;
        self.amend_pending_since = None;
        self.amend_pending_expired = false;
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
            Ok(()) => {
                let first = !self.stats.close_only_active;
                self.close_only_marked_at = Some(Instant::now());
                self.stats.close_only_publishes = self.stats.close_only_publishes.saturating_add(1);
                self.stats.close_only_active = true;
                if first {
                    warn!(
                        target = self.config.target,
                        engine = self.config.engine_id,
                        cursor_log = self.cursor.map_or(0, |cursor| cursor.log_index),
                        cursor_ordinal = self.cursor.map_or(0, |cursor| cursor.ordinal),
                        reason,
                        "ledger ingest moved target close-only"
                    );
                }
            }
            Err(mark_error) => {
                self.stats.close_only_publish_failures =
                    self.stats.close_only_publish_failures.saturating_add(1);
                let warn_due = self
                    .last_close_only_warn
                    .is_none_or(|at| at.elapsed() >= self.config.stall_log_interval);
                if warn_due {
                    self.last_close_only_warn = Some(Instant::now());
                    warn!(
                        target = self.config.target,
                        %mark_error,
                        reason,
                        "failed to publish close-only gate for a stalled ingest"
                    );
                }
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
            self.stats.standby_polls = self.stats.standby_polls.saturating_add(1);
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
        self.observe_page_tail(page.last_event_id, page.has_more);

        if let (Some(cursor), Some(oldest)) = (after, page.oldest_event_id)
            && oldest > cursor
        {
            self.stats.failures = self.stats.failures.saturating_add(1);
            let error = IngestError::CursorExpired { cursor, oldest };
            self.mark_close_only(&error.to_string()).await;
            return Err(error);
        }

        if page.events.is_empty() {
            self.stats.pages = self.stats.pages.saturating_add(1);
            self.clear_grace_state();
            self.close_only_marked_at = None;
            self.stats.close_only_active = false;
            if let Some(next) = page.next_after
                && self.cursor.is_none_or(|cursor| next > cursor)
            {
                self.cursor = Some(next);
            }
            self.refresh_lag();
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
                let now = Instant::now();
                let grace = self.config.unknown_sequence_grace;
                if code == LedgerErrorCode::UnknownSequence {
                    // The BFF/dispatcher binds the engine sequence in a
                    // separate ledger entry shortly after the engine write.
                    // Retry the same page for a short grace so that normal
                    // bind/ingest race is not escalated to a close-only
                    // incident. A genuinely unbound fill still closes the
                    // target when the grace expires.
                    if self.unknown_sequence_anchor != Some(after) {
                        self.unknown_sequence_anchor = Some(after);
                        self.unknown_sequence_since = Some(now);
                        self.unknown_sequence_expired = false;
                    }
                    let expired = grace.is_zero()
                        || self
                            .unknown_sequence_since
                            .is_some_and(|since| now.saturating_duration_since(since) >= grace);
                    if expired {
                        if !self.unknown_sequence_expired {
                            self.unknown_sequence_expired = true;
                            self.stats.unknown_sequence_grace_expired =
                                self.stats.unknown_sequence_grace_expired.saturating_add(1);
                        }
                        self.mark_close_only(&error.to_string()).await;
                    } else {
                        self.stats.unknown_sequence_retries =
                            self.stats.unknown_sequence_retries.saturating_add(1);
                    }
                } else if code == LedgerErrorCode::AmendPending {
                    // A fill can arrive while an amend is pending. The ledger
                    // rejects that page until the dispatcher/BFF confirms the
                    // amend; retry the same page for the same grace instead of
                    // closing a healthy target on the first race.
                    if self.amend_pending_anchor != Some(after) {
                        self.amend_pending_anchor = Some(after);
                        self.amend_pending_since = Some(now);
                        self.amend_pending_expired = false;
                    }
                    let expired = grace.is_zero()
                        || self
                            .amend_pending_since
                            .is_some_and(|since| now.saturating_duration_since(since) >= grace);
                    if expired {
                        if !self.amend_pending_expired {
                            self.amend_pending_expired = true;
                            self.stats.amend_pending_grace_expired =
                                self.stats.amend_pending_grace_expired.saturating_add(1);
                        }
                        self.mark_close_only(&error.to_string()).await;
                    } else {
                        self.stats.amend_pending_retries =
                            self.stats.amend_pending_retries.saturating_add(1);
                    }
                } else {
                    self.clear_grace_state();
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
        self.clear_grace_state();
        self.close_only_marked_at = None;
        self.stats.close_only_active = false;
        self.stats.pages = self.stats.pages.saturating_add(1);
        self.stats.events = self.stats.events.saturating_add(page.events.len() as u64);
        self.stats.applied = self.stats.applied.saturating_add(u64::from(applied));
        self.stats.skipped = self.stats.skipped.saturating_add(u64::from(skipped));
        self.refresh_lag();
        Ok(IngestReport {
            fetched: page.events.len(),
            applied,
            skipped,
            cursor: self.cursor,
        })
    }

    /// Records one failed `run_once` and emits at most one warning per
    /// `stall_log_interval` per error class, carrying the suppressed count.
    fn note_stall(&mut self, error: &IngestError) {
        let now = Instant::now();
        let class = error.class();
        if self.stall.active_since.is_none() {
            self.stall.active_since = Some(now);
            self.stall.attempts = 0;
        }
        self.stall.attempts = self.stall.attempts.saturating_add(1);
        let warn_due = self.stall.last_warn.is_none_or(|(last_class, at)| {
            last_class != Some(class) || at.elapsed() >= self.config.stall_log_interval
        });
        if warn_due {
            let suppressed = std::mem::take(&mut self.stall.suppressed_since_warn);
            let stall_ms = self
                .stall
                .active_since
                .map_or(0, |since| saturating_ms(since.elapsed()));
            let grace_remaining_ms = self.grace_remaining_ms(now);
            self.stats.stall_warnings = self.stats.stall_warnings.saturating_add(1);
            warn!(
                error = %error,
                class,
                target = self.config.target,
                engine = self.config.engine_id,
                cursor_log = self.cursor.map_or(0, |cursor| cursor.log_index),
                cursor_ordinal = self.cursor.map_or(0, |cursor| cursor.ordinal),
                engine_tail_log = self.engine_tail.map_or(0, |tail| tail.log_index),
                cursor_lag_logs = self.stats.cursor_lag_logs,
                attempts = self.stall.attempts,
                stall_ms,
                grace_remaining_ms,
                suppressed,
                recoveries = self.stats.stall_recoveries,
                close_only = self.stats.close_only_active,
                "ledger ingest stalled"
            );
            self.stall.last_warn = Some((Some(class), now));
        } else {
            self.stall.suppressed_since_warn = self.stall.suppressed_since_warn.saturating_add(1);
            self.stats.suppressed_stall_logs = self.stats.suppressed_stall_logs.saturating_add(1);
        }
    }

    /// Clears the active stall and logs recovery only for a non-trivial stall
    /// (short bind races remain metric-only to keep high-rate logs quiet).
    fn note_recovered(&mut self) {
        let Some(since) = self.stall.active_since.take() else {
            return;
        };
        let attempts = std::mem::replace(&mut self.stall.attempts, 0);
        let stall_ms = saturating_ms(since.elapsed());
        self.stats.stall_recoveries = self.stats.stall_recoveries.saturating_add(1);
        if stall_ms >= 1_000 {
            info!(
                target = self.config.target,
                engine = self.config.engine_id,
                cursor_log = self.cursor.map_or(0, |cursor| cursor.log_index),
                cursor_ordinal = self.cursor.map_or(0, |cursor| cursor.ordinal),
                attempts,
                stall_ms,
                suppressed = self.stall.suppressed_since_warn,
                close_only = self.stats.close_only_active,
                "ledger ingest recovered"
            );
        }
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
                    Ok(_report) => {
                        backoff = self.config.retry_initial;
                        if !self.ledger.owns_lease() {
                            // A standby replica is paused, not recovered.
                            self.publish_snapshot();
                            continue;
                        }
                        self.note_recovered();
                        self.publish_snapshot();
                        // The source's `page` already waited `idle_wait_ms`
                        // (long-poll, persistent stream, or HTTP wait). Sleeping
                        // again would add a second idle interval before the next
                        // read and delay a freshly committed event.
                    }
                    Err(error) => {
                        self.note_stall(&error);
                        self.publish_snapshot();
                        sleep(backoff).await;
                        backoff = (backoff * 2).min(self.config.retry_max);
                    }
                }
            }
        }
    }
}

fn saturating_ms(duration: Duration) -> u64 {
    duration.as_millis().min(u128::from(u64::MAX)) as u64
}

impl IngestError {
    /// Stable short error class used for warning dedupe and metrics.
    pub fn class(&self) -> &'static str {
        match self {
            Self::Engine(_) => "engine",
            Self::Ledger(_) => "ledger",
            Self::LeaseLost => "lease_lost",
            Self::Rejected(LedgerErrorCode::UnknownSequence) => "unknown_sequence",
            Self::Rejected(LedgerErrorCode::AmendPending) => "amend_pending",
            Self::Rejected(_) => "ledger_rejected",
            Self::CursorExpired { .. } => "cursor_expired",
            Self::MatchDataUnavailable { .. } => "match_data_unavailable",
            Self::InvalidEvent { .. } => "invalid_event",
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

        let stats = ingestor.stats();
        assert_eq!(stats.unknown_sequence_retries, 1);
        assert_eq!(stats.unknown_sequence_grace_expired, 0);
        assert_eq!(stats.close_only_publishes, 0);
        assert!(ingestor.grace_remaining_ms(Instant::now()) > 0);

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
            .expect("an expired grace closes the target")
            .clone();
        assert!(status.close_only);
        assert!(status.reason.contains("unknown_sequence"));
        let stats = ingestor.stats();
        assert_eq!(stats.unknown_sequence_retries, 1);
        assert_eq!(stats.unknown_sequence_grace_expired, 1);
        assert_eq!(stats.close_only_publishes, 1);
        assert!(stats.close_only_active);
        assert_eq!(ingestor.grace_remaining_ms(Instant::now()), 0);

        // Repeated fatal attempts re-publish the gate only on the 30 s
        // cadence, not on every backoff tick.
        let error = ingestor.run_once().await.unwrap_err();
        assert!(matches!(
            error,
            IngestError::Rejected(LedgerErrorCode::UnknownSequence)
        ));
        let status_again = ingestor
            .ledger
            .state
            .target_status()
            .get(&1)
            .expect("close-only gate");
        assert_eq!(status_again.updated_seq, status.updated_seq);
        let stats = ingestor.stats();
        assert_eq!(stats.unknown_sequence_grace_expired, 1);
        assert_eq!(stats.close_only_publishes, 1);
    }

    #[tokio::test]
    async fn unknown_sequence_bind_inside_grace_recovers_and_keeps_the_target_open() {
        let sink = FakeSink {
            state: seeded_state(),
        };
        let source = FakeSource {
            page: page(vec![fill_event(1, 0, 10, 999)]),
            last_after: None,
        };
        let mut config = IngestConfig::new(1, 7);
        config.unknown_sequence_grace = Duration::from_secs(1);
        let mut ingestor = Ingestor::new(source, sink, config).await.unwrap();

        let error = ingestor.run_once().await.unwrap_err();
        assert!(matches!(
            error,
            IngestError::Rejected(LedgerErrorCode::UnknownSequence)
        ));
        assert_eq!(ingestor.stats().unknown_sequence_retries, 1);
        assert!(
            !ingestor
                .ledger
                .state
                .target_status()
                .get(&1)
                .is_some_and(|status| status.close_only)
        );

        // The dispatcher binds while the ingestor is backing off.
        let bind = ingestor.ledger.state.apply(&LedgerCommand::BindOrder {
            order_id: 200,
            engine_id: 7,
            engine_sequence: 999,
        });
        assert!(bind.is_ok(), "{bind}");
        let report = ingestor.run_once().await.unwrap();
        assert_eq!(report.applied, 1);
        assert_eq!(report.cursor, Some(event_id(1, 0)));
        let stats = ingestor.stats();
        assert_eq!(stats.unknown_sequence_retries, 1);
        assert_eq!(stats.unknown_sequence_grace_expired, 0);
        assert_eq!(stats.close_only_publishes, 0);
        assert!(!stats.close_only_active);
        assert!(
            !ingestor
                .ledger
                .state
                .target_status()
                .get(&1)
                .is_some_and(|status| status.close_only)
        );
    }

    #[tokio::test]
    async fn cursor_lag_metrics_follow_the_observed_engine_tail() {
        let sink = FakeSink {
            state: seeded_state(),
        };
        let mut response_page = page(vec![fill_event(1, 0, 10, 20)]);
        response_page.last_event_id = Some(event_id(5, 0));
        response_page.has_more = true;
        let source = FakeSource {
            page: response_page,
            last_after: None,
        };
        let mut ingestor = Ingestor::new(source, sink, IngestConfig::new(1, 7))
            .await
            .unwrap();
        let report = ingestor.run_once().await.unwrap();
        assert_eq!(report.applied, 1);
        let stats = ingestor.stats();
        assert_eq!(stats.cursor_lag_logs, 4);
        assert!(stats.has_more);
        let snapshot = ingestor.snapshot();
        assert_eq!(snapshot.engine_tail, Some(event_id(5, 0)));
        assert_eq!(snapshot.cursor, Some(event_id(1, 0)));
        let metrics = snapshot.prometheus_text(false);
        assert!(
            metrics.contains("ledger_ingest_cursor_lag_logs 4"),
            "{metrics}"
        );
        assert!(metrics.contains("ledger_ingest_has_more 1"), "{metrics}");
        assert!(metrics.contains("ledger_ingest_lease_held 0"), "{metrics}");
    }

    struct BacklogSource {
        last_page: u64,
    }

    #[async_trait]
    impl EngineEventSource for BacklogSource {
        async fn page(
            &mut self,
            after: Option<EventId>,
            _limit: usize,
            _wait_ms: u64,
        ) -> Result<EventsResponse, IngestError> {
            let next = after.map_or(1, |cursor| cursor.log_index + 1);
            if next > self.last_page {
                sleep(Duration::from_secs(30)).await;
                return Ok(EventsResponse {
                    events: Vec::new(),
                    next_after: after,
                    oldest_event_id: Some(event_id(1, 0)),
                    last_event_id: Some(event_id(self.last_page, 0)),
                    has_more: false,
                });
            }
            Ok(EventsResponse {
                events: vec![fill_event(next, 0, next * 2, next * 2 + 1)],
                next_after: Some(event_id(next, 0)),
                oldest_event_id: Some(event_id(1, 0)),
                last_event_id: Some(event_id(next, 0)),
                has_more: false,
            })
        }
    }

    struct RaceSink {
        cursor: Option<EventId>,
        page_attempts: std::collections::HashMap<u64, u32>,
        rejections_per_page: u32,
        close_only_calls: u32,
    }

    #[async_trait]
    impl LedgerSink for RaceSink {
        async fn submit(&mut self, command: LedgerCommand) -> Result<LedgerResponse, IngestError> {
            match command {
                LedgerCommand::ApplyEngineEvents { events, .. } => {
                    let Some(last) = events.last().map(|event| event.event_id) else {
                        return Ok(LedgerResponse {
                            seq: 0,
                            outcome: crate::types::LedgerOutcome::Empty,
                            records: Vec::new(),
                            batch: Vec::new(),
                        });
                    };
                    let attempts = self.page_attempts.entry(last.log_index).or_default();
                    if *attempts < self.rejections_per_page {
                        *attempts += 1;
                        return Ok(LedgerResponse {
                            seq: 0,
                            outcome: crate::types::LedgerOutcome::Rejected {
                                code: LedgerErrorCode::UnknownSequence,
                            },
                            records: Vec::new(),
                            batch: Vec::new(),
                        });
                    }
                    self.cursor = Some(last);
                    Ok(LedgerResponse {
                        seq: 0,
                        outcome: crate::types::LedgerOutcome::Ingested {
                            applied: events.len() as u32,
                            skipped: 0,
                            cursor: last,
                        },
                        records: Vec::new(),
                        batch: Vec::new(),
                    })
                }
                LedgerCommand::SetTargetStatus {
                    target, close_only, ..
                } => {
                    self.close_only_calls = self.close_only_calls.saturating_add(1);
                    Ok(LedgerResponse {
                        seq: 0,
                        outcome: crate::types::LedgerOutcome::TargetStatus { target, close_only },
                        records: Vec::new(),
                        batch: Vec::new(),
                    })
                }
                _ => Ok(LedgerResponse {
                    seq: 0,
                    outcome: crate::types::LedgerOutcome::Empty,
                    records: Vec::new(),
                    batch: Vec::new(),
                }),
            }
        }

        async fn cursor(
            &mut self,
            _target: u64,
            _engine_id: u64,
        ) -> Result<Option<EventId>, IngestError> {
            Ok(self.cursor)
        }

        async fn set_close_only(&mut self, _target: u64, _reason: &str) -> Result<(), IngestError> {
            self.close_only_calls = self.close_only_calls.saturating_add(1);
            Ok(())
        }
    }

    #[tokio::test]
    async fn high_rate_bind_race_soak_does_not_stall_or_flood_warnings() {
        const PAGES: u64 = 100;
        const REJECTIONS: u32 = 3;
        let sink = RaceSink {
            cursor: None,
            page_attempts: std::collections::HashMap::new(),
            rejections_per_page: REJECTIONS,
            close_only_calls: 0,
        };
        let source = BacklogSource { last_page: PAGES };
        let mut config = IngestConfig::new(1, 7);
        config.retry_initial = Duration::from_millis(1);
        config.retry_max = Duration::from_millis(2);
        config.unknown_sequence_grace = Duration::from_secs(5);
        config.stall_log_interval = Duration::from_secs(30);
        let snapshot = SharedIngestSnapshot::default();
        let mut ingestor = Ingestor::new(source, sink, config)
            .await
            .unwrap()
            .with_snapshot(snapshot.clone());
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            ingestor
                .run_until(async {
                    let _ = shutdown_rx.await;
                })
                .await;
            ingestor
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let state = snapshot.lock().unwrap().clone();
            if state.cursor == Some(event_id(PAGES, 0)) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "soak did not reach the final page: {state:?}"
            );
            sleep(Duration::from_millis(1)).await;
        }
        let _ = shutdown_tx.send(());
        let ingestor = task.await.unwrap();
        let stats = ingestor.stats();
        assert_eq!(stats.pages, PAGES);
        assert_eq!(stats.failures, PAGES * u64::from(REJECTIONS));
        assert_eq!(
            stats.unknown_sequence_retries,
            PAGES * u64::from(REJECTIONS)
        );
        assert_eq!(stats.unknown_sequence_grace_expired, 0);
        assert_eq!(stats.close_only_publishes, 0);
        assert!(!stats.close_only_active);
        assert_eq!(ingestor.ledger.close_only_calls, 0);
        assert_eq!(stats.cursor_lag_logs, 0);
        assert_eq!(ingestor.cursor(), Some(event_id(PAGES, 0)));
        assert_eq!(stats.stall_warnings, 1, "one warning per 30 s window");
        assert_eq!(
            stats.suppressed_stall_logs,
            PAGES * u64::from(REJECTIONS) - 1
        );
        assert_eq!(stats.stall_recoveries, PAGES);
        let snapshot = ingestor.snapshot();
        assert!(!snapshot.stalled);
        assert_eq!(snapshot.grace_remaining_ms, 0);
        let metrics = snapshot.prometheus_text(true);
        assert!(
            metrics.contains("ledger_ingest_pages_total 100"),
            "{metrics}"
        );
        assert!(
            metrics.contains("ledger_ingest_unknown_sequence_retries_total 300"),
            "{metrics}"
        );
        assert!(
            metrics.contains("ledger_ingest_stall_warnings_total 1"),
            "{metrics}"
        );
        assert!(
            metrics.contains("ledger_ingest_suppressed_stall_logs_total 299"),
            "{metrics}"
        );
        assert!(metrics.contains("ledger_ingest_close_only 0"), "{metrics}");
        assert!(metrics.contains("ledger_ingest_lease_held 1"), "{metrics}");
        assert_eq!(
            metrics
                .lines()
                .filter(|line| line.starts_with("ledger_ingest_pages_total "))
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn fill_during_pending_amend_ingests_old_terms_and_advances() {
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
        let mut ingestor = Ingestor::new(source, sink, IngestConfig::new(1, 7))
            .await
            .unwrap();
        let report = ingestor.run_once().await.unwrap();
        assert_eq!(report.applied, 1);
        assert_eq!(report.cursor, Some(event_id(1, 0)));
        let state = ingestor.ledger.state.clone();
        let order = state.order(100).unwrap();
        assert_eq!(order.filled_volume, Fixed::from_units(4));
        assert_eq!(order.volume, Fixed::from_units(10));
        assert_eq!(order.price, Fixed::from_units(100));
        assert!(order.pending_amend.is_some());
        assert!(
            !state
                .target_status()
                .get(&1)
                .is_some_and(|status| status.close_only)
        );
        state.validate().unwrap();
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
    fn unbound_rejection_is_the_only_ignorable_lifecycle_event() {
        assert!(ignorable_unbound_lifecycle(EngineEventKind::Rejected));
        assert!(!ignorable_unbound_lifecycle(EngineEventKind::Fill));
        assert!(!ignorable_unbound_lifecycle(EngineEventKind::Rested));
        assert!(!ignorable_unbound_lifecycle(EngineEventKind::Cancelled));
        assert!(!ignorable_unbound_lifecycle(EngineEventKind::Triggered));
        assert!(!ignorable_unbound_lifecycle(EngineEventKind::Expired));
        assert!(!ignorable_unbound_lifecycle(EngineEventKind::Amended));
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

    #[tokio::test]
    async fn spot_router_tracks_two_amends_in_one_page_before_a_fill() {
        let source = FakeSource {
            page: page(Vec::new()),
            last_after: None,
        };
        let ledger = LedgerClient::connect_lazy_uri("http://127.0.0.1:1").unwrap();
        let mut router = SpotRouter::new(
            source,
            vec![SpotRouterCell { cell: 1, ledger }],
            1,
            7,
            100,
            Duration::from_millis(10),
        )
        .unwrap();
        // Only the original order and the resting counterparty are bound
        // before the page; the two amended sequences become visible locally.
        router.bindings.insert(1174600, 1);
        router.bindings.insert(200, 1);
        let amended =
            |event_id: EventId, order_sequence: u64, previous_sequence: u64| EngineEvent {
                event_id,
                kind: EngineEventKind::Amended,
                order_sequence,
                counterparty_sequence: None,
                previous_sequence: Some(previous_sequence),
                side: OrderSide::Sell,
                price: Fixed::from_units(1),
                volume: Fixed::from_units(1),
                notional: Fixed::ZERO,
                taker_fee: Fixed::ZERO,
                taker_fee_leg: FeeLeg::Quote,
                maker_fee: Fixed::ZERO,
                maker_fee_leg: FeeLeg::Quote,
            };
        let events = vec![
            amended(event_id(1174445, 0), 1174618, 1174600),
            amended(event_id(1174445, 1), 1174650, 1174618),
            EngineEvent {
                event_id: event_id(1174445, 2),
                kind: EngineEventKind::Fill,
                order_sequence: 1174650,
                counterparty_sequence: Some(200),
                previous_sequence: None,
                side: OrderSide::Sell,
                price: Fixed::from_units(1),
                volume: Fixed::from_units(1),
                notional: Fixed::from_units(1),
                taker_fee: Fixed::ZERO,
                taker_fee_leg: FeeLeg::Quote,
                maker_fee: Fixed::ZERO,
                maker_fee_leg: FeeLeg::Quote,
            },
        ];
        let (ops, cross_cell) = router.route_page(&events).await.unwrap();
        assert_eq!(cross_cell, 0);
        let cell_ops = &ops[&1];
        assert_eq!(cell_ops.len(), 2, "{cell_ops:?}");
        match &cell_ops[0] {
            SpotRouterOp::Postings(postings) => {
                assert_eq!(postings.len(), 2);
                assert_eq!(postings[0].order_sequence, 1174618);
                assert_eq!(postings[0].previous_sequence, Some(1174600));
                assert_eq!(postings[1].order_sequence, 1174650);
                assert_eq!(postings[1].previous_sequence, Some(1174618));
            }
            other => panic!("expected amend postings, got {other:?}"),
        }
        match &cell_ops[1] {
            SpotRouterOp::Events(events) => {
                assert_eq!(events.len(), 1);
                assert_eq!(events[0].kind, EngineEventKind::Fill);
                assert_eq!(events[0].order_sequence, 1174650);
                assert_eq!(events[0].counterparty_sequence, Some(200));
            }
            other => panic!("expected same-shard fill event, got {other:?}"),
        }
        assert_eq!(router.bindings.get(&1174618), Some(&1));
        assert_eq!(router.bindings.get(&1174650), Some(&1));
    }

    struct FakeRouterLedger {
        calls: std::sync::Arc<AtomicUsize>,
        fail_remaining: std::sync::Arc<AtomicUsize>,
        lookup_fail_remaining: std::sync::Arc<AtomicUsize>,
    }

    #[async_trait]
    impl SpotRouterLedger for FakeRouterLedger {
        async fn router_cursor(
            &mut self,
            _target: u64,
            _engine_id: u64,
        ) -> Result<Option<EventId>, IngestError> {
            Ok(None)
        }

        async fn router_order_by_sequence(
            &self,
            _target: u64,
            _sequence: u64,
        ) -> Result<Option<crate::types::OrderView>, IngestError> {
            if self
                .lookup_fail_remaining
                .try_update(Ordering::AcqRel, Ordering::Acquire, |remaining| {
                    remaining.checked_sub(1)
                })
                .is_ok()
            {
                return Err(IngestError::Ledger("shard read timed out".to_string()));
            }
            Ok(None)
        }

        async fn router_submit(
            &self,
            command: &LedgerCommand,
        ) -> Result<LedgerResponse, IngestError> {
            self.calls.fetch_add(1, Ordering::AcqRel);
            if self
                .fail_remaining
                .try_update(Ordering::AcqRel, Ordering::Acquire, |remaining| {
                    remaining.checked_sub(1)
                })
                .is_ok()
            {
                return Err(IngestError::Ledger("wire version mismatch".to_string()));
            }
            match command {
                LedgerCommand::SetTargetStatus {
                    target, close_only, ..
                } => Ok(LedgerResponse {
                    seq: 0,
                    outcome: LedgerOutcome::TargetStatus {
                        target: *target,
                        close_only: *close_only,
                    },
                    records: Vec::new(),
                    batch: Vec::new(),
                }),
                other => Err(IngestError::Ledger(format!(
                    "unexpected router command {other:?}"
                ))),
            }
        }
    }

    #[tokio::test]
    async fn spot_router_retries_close_only_until_every_shard_accepts() {
        let source = FakeSource {
            page: page(Vec::new()),
            last_after: None,
        };
        let calls_a = std::sync::Arc::new(AtomicUsize::new(0));
        let calls_b = std::sync::Arc::new(AtomicUsize::new(0));
        let mut router: SpotRouter<FakeSource, FakeRouterLedger> = SpotRouter::new(
            source,
            vec![
                SpotRouterCell {
                    cell: 1,
                    ledger: FakeRouterLedger {
                        calls: calls_a.clone(),
                        fail_remaining: std::sync::Arc::new(AtomicUsize::new(1)),
                        lookup_fail_remaining: std::sync::Arc::new(AtomicUsize::new(0)),
                    },
                },
                SpotRouterCell {
                    cell: 2,
                    ledger: FakeRouterLedger {
                        calls: calls_b.clone(),
                        fail_remaining: std::sync::Arc::new(AtomicUsize::new(0)),
                        lookup_fail_remaining: std::sync::Arc::new(AtomicUsize::new(0)),
                    },
                },
            ],
            1,
            7,
            100,
            Duration::from_millis(1),
        )
        .unwrap();
        router.close_only("unresolved engine sequence 42").await;
        assert!(router.stats.halted);
        assert_eq!(router.stats.close_only_publish_failures, 1);
        assert_eq!(router.stats.close_only_publishes, 0);
        assert_eq!(
            router.close_only_reason.as_deref(),
            Some("unresolved engine sequence 42")
        );
        assert_eq!(router.close_only_published, vec![false, true]);
        assert_eq!(calls_a.load(Ordering::Acquire), 1);
        assert_eq!(calls_b.load(Ordering::Acquire), 1);

        router.tick().await;
        assert_eq!(router.close_only_published, vec![true, true]);
        assert_eq!(router.close_only_reason, None);
        assert_eq!(router.stats.close_only_publishes, 1);
        assert_eq!(router.stats.close_only_publish_failures, 1);
        assert_eq!(calls_a.load(Ordering::Acquire), 2);
        assert_eq!(calls_b.load(Ordering::Acquire), 1);

        router.tick().await;
        assert_eq!(calls_a.load(Ordering::Acquire), 2);
        assert_eq!(calls_b.load(Ordering::Acquire), 1);
    }

    struct FatalRejectRouterLedger {
        apply_attempts: Arc<AtomicUsize>,
        close_reasons: Arc<std::sync::Mutex<Vec<String>>>,
    }

    fn test_order_view(sequence: u64) -> crate::types::OrderView {
        use crate::types::OrderIntent;
        use crate::types::OrderState;
        use crate::types::OrderView;
        use crate::types::OutboxState;
        use matchengine_raft::order_book::Order as EngineOrder;
        let mut engine_order = EngineOrder::new(
            EngineSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(1),
            sequence,
        );
        engine_order.sequence = sequence;
        OrderView {
            order: OrderIntent {
                id: u128::from(sequence),
                client_key: u128::from(sequence),
                user: 7,
                target: 1,
                side: OrderSide::Buy,
                base_asset: BASE,
                quote_asset: QUOTE,
                price: Fixed::from_units(100),
                volume: Fixed::from_units(1),
                filled_volume: Fixed::from_units(0),
                placement_price: Fixed::from_units(100),
                placement_volume: Fixed::from_units(1),
                placement_hold_amount: Fixed::from_units(100),
                hold_id: u128::from(sequence) + 1_000,
                hold_asset: QUOTE,
                hold_amount: Fixed::from_units(100),
                state: OrderState::Open,
                cancel_pending: false,
                engine_id: Some(7),
                engine_sequence: Some(sequence),
                pending_amend: None,
                engine_order,
                created_seq: 1,
                updated_seq: 1,
            },
            submit: OutboxState::Done,
            cancel: None,
            amend: None,
            client_order_id: None,
        }
    }

    #[async_trait]
    impl SpotRouterLedger for FatalRejectRouterLedger {
        async fn router_cursor(
            &mut self,
            _target: u64,
            _engine_id: u64,
        ) -> Result<Option<EventId>, IngestError> {
            Ok(None)
        }

        async fn router_order_by_sequence(
            &self,
            _target: u64,
            sequence: u64,
        ) -> Result<Option<crate::types::OrderView>, IngestError> {
            Ok(Some(test_order_view(sequence)))
        }

        async fn router_submit(
            &self,
            command: &LedgerCommand,
        ) -> Result<LedgerResponse, IngestError> {
            match command {
                LedgerCommand::ApplyEngineEvents { .. } => {
                    self.apply_attempts.fetch_add(1, Ordering::AcqRel);
                    Ok(LedgerResponse {
                        seq: 0,
                        outcome: LedgerOutcome::Rejected {
                            code: LedgerErrorCode::DuplicateEvent,
                        },
                        records: Vec::new(),
                        batch: Vec::new(),
                    })
                }
                LedgerCommand::SetTargetStatus {
                    target,
                    close_only,
                    reason,
                } => {
                    self.close_reasons.lock().unwrap().push(reason.clone());
                    Ok(LedgerResponse {
                        seq: 0,
                        outcome: LedgerOutcome::TargetStatus {
                            target: *target,
                            close_only: *close_only,
                        },
                        records: Vec::new(),
                        batch: Vec::new(),
                    })
                }
                other => Err(IngestError::Ledger(format!(
                    "unexpected router command {other:?}"
                ))),
            }
        }
    }

    #[tokio::test]
    async fn spot_router_fatal_rejection_latches_close_only_once() {
        let apply_attempts = Arc::new(AtomicUsize::new(0));
        let close_reasons = Arc::new(std::sync::Mutex::new(Vec::new()));
        let source = FakeSource {
            page: page(vec![fill_event(42, 0, 10, 20)]),
            last_after: None,
        };
        let mut router = SpotRouter::new(
            source,
            vec![SpotRouterCell {
                cell: 1,
                ledger: FatalRejectRouterLedger {
                    apply_attempts: apply_attempts.clone(),
                    close_reasons: close_reasons.clone(),
                },
            }],
            1,
            7,
            100,
            Duration::from_millis(1),
        )
        .unwrap();
        router.tick().await;
        assert!(router.stats.halted);
        assert_eq!(router.cursor(), None);
        assert_eq!(apply_attempts.load(Ordering::Acquire), 1);
        {
            let reasons = close_reasons.lock().unwrap();
            assert_eq!(reasons.len(), 1);
            assert!(reasons[0].contains("duplicate_event"), "{reasons:?}");
            assert!(reasons[0].contains("page"), "{reasons:?}");
            assert!(reasons[0].contains("target=1"), "{reasons:?}");
        }

        // A halted router only republishes the gate; it does not retry the
        // rejected page forever.
        router.tick().await;
        assert_eq!(apply_attempts.load(Ordering::Acquire), 1);
        assert_eq!(close_reasons.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn spot_router_retries_transient_shard_read_errors_without_halting() {
        let source = FakeSource {
            page: page(vec![fill_event(42, 0, 10, 20)]),
            last_after: None,
        };
        let mut router = SpotRouter::new(
            source,
            vec![SpotRouterCell {
                cell: 1,
                ledger: FakeRouterLedger {
                    calls: std::sync::Arc::new(AtomicUsize::new(0)),
                    fail_remaining: std::sync::Arc::new(AtomicUsize::new(0)),
                    lookup_fail_remaining: std::sync::Arc::new(AtomicUsize::new(1)),
                },
            }],
            1,
            7,
            100,
            Duration::from_millis(1),
        )
        .unwrap();
        router.tick().await;
        assert!(!router.stats.halted);
        assert_eq!(router.stats.failures, 1);
        assert_eq!(router.stats.close_only_publish_failures, 0);
        assert_eq!(router.stats.close_only_publishes, 0);
        assert_eq!(router.close_only_reason, None);
        assert_eq!(router.ledger_failures.attempts(), 1);
        assert_eq!(router.cursor(), None);
    }
}
