//! Outbox dispatcher for order intents.
//!
//! The BFF has an inline dispatcher for latency; this worker is the recovery
//! path when the BFF dies after `PlaceIntent`, `CancelIntent` or `AmendIntent`.
//! It reads committed `PendingOutbox` records, rebuilds the original engine
//! order from the intent payload, calls the gRPC `MatchEngineApi` with a
//! deterministic client id and appends `BindOrder`/`RejectOrder` or the amend
//! confirmation.
//!
//! Duplicate dispatchers are safe: the engine dedupes by the deterministic
//! client/request id and the ledger dedupes binds, rejects and confirms.

use std::collections::HashMap;
use std::fmt;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use futures::StreamExt;
use matchengine_ledger_kit::grpc_client::GrpcClientProfile;
use matchengine_raft::match_result::MatchEventKind;
use matchengine_raft::network::api::EventsStatus;
use matchengine_raft::network::api::OrderPage;
use matchengine_raft::network::grpc::MAX_MESSAGE_SIZE;
use matchengine_raft::network::grpc::app::EngineWriteResult;
use matchengine_raft::network::grpc::app::decode_engine_write_result;
use matchengine_raft::network::grpc::pb::Empty;
use matchengine_raft::network::grpc::pb::ReadCommand;
use matchengine_raft::network::grpc::pb::WriteCommand;
use matchengine_raft::network::grpc::pb::match_engine_api_client::MatchEngineApiClient;
use matchengine_raft::network::raft_addr_from_http;
use matchengine_raft::order_book::Order;
use matchengine_raft::store::MatchEngineRequest;
use matchengine_raft::store::MatchEngineResponse;
use matchengine_service::Backoff;
use matchengine_service::FailureLog;
use serde::Deserialize;
use tokio::time::sleep;
use tonic::transport::Channel;
use tracing::warn;

use crate::client::ClientError;
use crate::client::LedgerClient;
use crate::types::LedgerCommand;
use crate::types::LedgerErrorCode;
use crate::types::LedgerOutcome;
use crate::types::OrderId;
use crate::types::OrderIntent;
use crate::types::OrderState;
use crate::types::OrderView;
use crate::types::OutboxKind;
use crate::types::OutboxRecord;
use crate::types::OutboxState;
use crate::types::PendingAmend;
use crate::types::engine_amend_key;
use crate::types::engine_cancel_key;

const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_LEASE_MS: u64 = 30_000;
const RETENTION_REMARK: Duration = Duration::from_secs(30);
const WORKER_LOG_INTERVAL: Duration = Duration::from_secs(30);
/// Owner-indexed amend recovery walks bounded pages instead of fetching the
/// complete book. A complete walk is required before a unique match is
/// trusted; after this many pages the dispatcher waits for a later pass.
const AMEND_LOOKUP_PAGE: usize = 200;
const AMEND_LOOKUP_MAX_PAGES: usize = 16;
const WORKER_RECONNECT_BACKOFF_MAX: Duration = Duration::from_secs(5);
/// Matches the engine's `MatchEngineRequest::Batch` edge cap.
const MAX_ENGINE_BATCH: usize = 128;

/// The subset of the engine's retained submission record the dispatcher needs.
#[derive(Debug, Clone, Copy, Deserialize)]
pub(crate) struct EngineSubmission {
    pub(crate) order_sequence: u64,
    #[serde(default)]
    pub(crate) log_index: u64,
}

fn engine_intent_key(order_id: u128) -> String {
    format!("intent:{order_id}")
}

/// Stable-ish default worker id for a dispatcher process. The hostname makes
/// replicas distinct; the pid keeps two local processes apart across restarts.
pub fn default_worker_id() -> u64 {
    let hostname = std::env::var("HOSTNAME").unwrap_or_default();
    let seed = format!("{hostname}:{}", std::process::id());
    let hash = blake3::hash(seed.as_bytes());
    u64::from_le_bytes(hash.as_bytes()[..8].try_into().expect("8-byte hash")).max(1)
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

/// The identity the engine gave the order after an amendment.
///
/// `EngineWriteResult.response.sequence` is the sequence consumed by the amend
/// request; a same-price reduction keeps the resting order's sequence, and a
/// move re-inserts it under a new one. Only the `Amended` event carries the
/// order's final identity.
#[cfg(test)]
fn amended_sequence(response: &MatchEngineResponse, old_sequence: u64) -> Option<u64> {
    let mut current = old_sequence;
    let mut found = false;
    for event in &response.events {
        if event.kind != MatchEventKind::Amended {
            continue;
        }
        if event.previous_sequence == Some(current) || event.order_sequence == current {
            current = event.order_sequence;
            found = true;
        }
    }
    found.then_some(current)
}

/// A placement is rejected when the engine assigns it a sequence and emits a
/// `Rejected` event for that same sequence. The response `error` field is not
/// set for an application-level rejection (FOK, post-only, stop would trigger),
/// so both checks are required before binding.
fn place_rejected(response: &MatchEngineResponse) -> bool {
    response.sequence.is_some_and(|sequence| {
        response
            .events
            .iter()
            .any(|event| event.kind == MatchEventKind::Rejected && event.order_sequence == sequence)
    })
}

/// An amendment rejection carries a `Rejected` event without setting
/// `response.error`; the event is the authority.
fn amend_rejected(response: &MatchEngineResponse) -> bool {
    response
        .events
        .iter()
        .any(|event| event.kind == MatchEventKind::Rejected)
}

/// Surface the engine's rejection reason in the dispatcher log. The ledger
/// intent only records the terminal state, so the reason would otherwise be
/// lost to operators.
fn log_engine_rejection(intent: &OrderIntent, response: &MatchEngineResponse) {
    let event = response
        .events
        .iter()
        .find(|event| event.kind == MatchEventKind::Rejected);
    warn!(
        order_id = %intent.id,
        reason = ?event.and_then(|event| event.reason),
        error = response.error.as_deref(),
        price = %event.map_or(intent.engine_order.price, |event| event.price),
        volume = %event.map_or(intent.engine_order.volume, |event| event.volume),
        "engine rejected the order"
    );
}

/// A no-fill market/IOC placement is cancelled or expired inside the same
/// engine entry. The ingestor ignores terminal events for an unbound sequence,
/// so binding it separately can leave an open order with a retained hold; bind
/// and finish in one ledger entry instead. A terminal event with a fill still
/// takes the normal bind path so the ingestor can settle it.
fn terminal_without_fill(response: &MatchEngineResponse, sequence: u64) -> Option<OrderState> {
    let mut terminal = None;
    let mut filled = false;
    for event in &response.events {
        if event.order_sequence != sequence {
            continue;
        }
        match event.kind {
            MatchEventKind::Fill => filled = true,
            MatchEventKind::Cancelled => terminal = Some(OrderState::Cancelled),
            MatchEventKind::Expired => terminal = Some(OrderState::Expired),
            _ => {}
        }
    }
    if filled { None } else { terminal }
}

/// Builds the engine request for one outbox record. The keys are the same
/// deterministic keys the per-record path uses, so a retry of a coalesced page
/// is deduped by the engine.
fn batch_request(intent: &OrderIntent, kind: OutboxKind) -> Option<MatchEngineRequest> {
    match kind {
        OutboxKind::Submit => Some(MatchEngineRequest::Place {
            order: intent.engine_order,
            client_order_id: Some(engine_intent_key(intent.id)),
        }),
        OutboxKind::Cancel => {
            let mut order = intent.engine_order;
            order.sequence = intent.engine_sequence.unwrap_or(0);
            order.price = intent.price;
            Some(MatchEngineRequest::Cancel {
                client_request_id: Some(engine_cancel_key(&order, intent.id)),
                order,
            })
        }
        OutboxKind::Amend => {
            let pending = intent.pending_amend?;
            let mut order = intent.engine_order;
            order.sequence = intent.engine_sequence.unwrap_or(0);
            order.price = intent.price;
            Some(MatchEngineRequest::Amend {
                order,
                price: Some(pending.new_price),
                volume: Some(pending.new_volume),
                client_request_id: Some(engine_amend_key(
                    &order,
                    intent.id,
                    intent.open_volume(),
                    Some(pending.new_price),
                    Some(pending.new_volume),
                )),
            })
        }
    }
}

/// One engine address for a ledger target.
#[derive(Debug, Clone)]
pub struct EngineTarget {
    /// Engine HTTP/member address; the gRPC port is derived as port + 1000.
    pub http_addr: String,
    /// Raft node id used by the engine client idempotency namespace.
    pub engine_id: u64,
}

#[derive(Clone)]
pub struct TargetClient {
    target: EngineTarget,
    grpc_addr: String,
    client: MatchEngineApiClient<Channel>,
}

impl TargetClient {
    pub fn new(target: EngineTarget) -> Result<Self, DispatchError> {
        let grpc_addr = raft_addr_from_http(&target.http_addr)
            .map_err(|error| DispatchError::Config(error.to_string()))?;
        let endpoint = GrpcClientProfile::default()
            .with_request_timeout(RPC_TIMEOUT)
            .endpoint(&grpc_addr)
            .map_err(DispatchError::Config)?;
        Ok(Self {
            target,
            grpc_addr,
            client: MatchEngineApiClient::new(endpoint.connect_lazy())
                .max_decoding_message_size(MAX_MESSAGE_SIZE)
                .max_encoding_message_size(MAX_MESSAGE_SIZE),
        })
    }

    fn set_http_addr(&mut self, http_addr: String) -> Result<(), DispatchError> {
        let grpc_addr = raft_addr_from_http(&http_addr)
            .map_err(|error| DispatchError::Config(error.to_string()))?;
        let endpoint = GrpcClientProfile::default()
            .with_request_timeout(RPC_TIMEOUT)
            .endpoint(&grpc_addr)
            .map_err(DispatchError::Config)?;
        self.target.http_addr = http_addr;
        self.grpc_addr = grpc_addr;
        self.client = MatchEngineApiClient::new(endpoint.connect_lazy())
            .max_decoding_message_size(MAX_MESSAGE_SIZE)
            .max_encoding_message_size(MAX_MESSAGE_SIZE);
        Ok(())
    }

    pub async fn write(
        &mut self,
        request: &MatchEngineRequest,
    ) -> Result<EngineWriteResult, DispatchError> {
        let payload = postcard::to_allocvec(request)
            .map_err(|error| DispatchError::Config(error.to_string()))?;
        for _ in 0..3 {
            let mut client = self.client.clone();
            match tokio::time::timeout(
                RPC_TIMEOUT,
                client.write(WriteCommand {
                    request: payload.clone(),
                }),
            )
            .await
            {
                Ok(Ok(response)) => {
                    return decode_engine_write_result(&response.into_inner().response)
                        .map_err(|error| DispatchError::Unknown(error.to_string()));
                }
                Ok(Err(status)) => {
                    if let Some(addr) = leader_addr(&status) {
                        self.set_http_addr(addr)?;
                        continue;
                    }
                    if matches!(
                        status.code(),
                        tonic::Code::Unavailable
                            | tonic::Code::FailedPrecondition
                            | tonic::Code::DeadlineExceeded
                    ) {
                        continue;
                    }
                    return Err(if status.code() == tonic::Code::InvalidArgument {
                        DispatchError::Definite(status.message().to_string())
                    } else {
                        DispatchError::Unknown(status.message().to_string())
                    });
                }
                Err(_) => return Err(DispatchError::Unknown("engine write timed out".to_string())),
            }
        }
        Err(DispatchError::Unknown(format!(
            "engine target {} did not accept the write",
            self.grpc_addr
        )))
    }

    pub(crate) fn engine_id(&self) -> u64 {
        self.target.engine_id
    }

    fn status_client(
        &self,
        grpc_addr: &str,
    ) -> Result<MatchEngineApiClient<Channel>, DispatchError> {
        let endpoint = GrpcClientProfile::default()
            .with_request_timeout(RPC_TIMEOUT)
            .endpoint(grpc_addr)
            .map_err(DispatchError::Config)?;
        Ok(MatchEngineApiClient::new(endpoint.connect_lazy())
            .max_decoding_message_size(MAX_MESSAGE_SIZE)
            .max_encoding_message_size(MAX_MESSAGE_SIZE))
    }

    /// Reads the engine leader's retained-event window over gRPC. The
    /// dispatcher uses this to fail closed when an ingestor is down and its
    /// cursor falls out of the window before the ingestor can observe it.
    pub(crate) async fn events_status(&mut self) -> Result<EventsStatus, DispatchError> {
        // The configured target may be a follower pod. Anchor the window on the
        // reported leader; fall back to the local node when no hint is available.
        let mut bootstrap = self.client.clone();
        let leader_grpc =
            match tokio::time::timeout(RPC_TIMEOUT, bootstrap.node_status(Empty {})).await {
                Ok(Ok(reply)) => {
                    let addr = reply.into_inner().leader_addr;
                    if addr.is_empty() {
                        None
                    } else {
                        raft_addr_from_http(&addr).ok()
                    }
                }
                _ => None,
            };
        let mut client = match leader_grpc {
            Some(addr) => self.status_client(&addr)?,
            None => self.client.clone(),
        };
        let reply = tokio::time::timeout(RPC_TIMEOUT, client.events_status(Empty {}))
            .await
            .map_err(|_| DispatchError::Unknown("engine events status timed out".to_string()))?
            .map_err(|status| DispatchError::Unknown(format!("engine events status: {status}")))?
            .into_inner();
        postcard::from_bytes(&reply.payload)
            .map_err(|error| DispatchError::Unknown(format!("decode events status: {error}")))
    }

    /// Linearizable text read against the engine leader, following one leader
    /// hint when the connected node moved.
    async fn read_linearizable_value(&mut self, key: &str) -> Result<String, DispatchError> {
        for _ in 0..3 {
            let mut client = self.client.clone();
            let result = tokio::time::timeout(
                RPC_TIMEOUT,
                client.read_linearizable(ReadCommand {
                    key: key.to_string(),
                    min_applied_index: None,
                }),
            )
            .await;
            match result {
                Ok(Ok(response)) => return Ok(response.into_inner().value),
                Ok(Err(status)) => {
                    if let Some(addr) = leader_addr(&status) {
                        self.set_http_addr(addr)?;
                        continue;
                    }
                    if matches!(
                        status.code(),
                        tonic::Code::Unavailable
                            | tonic::Code::FailedPrecondition
                            | tonic::Code::DeadlineExceeded
                    ) {
                        continue;
                    }
                    return Err(DispatchError::Unknown(format!(
                        "engine read {key}: {status}"
                    )));
                }
                Err(_) => {
                    return Err(DispatchError::Unknown(format!(
                        "engine read {key} timed out"
                    )));
                }
            }
        }
        Err(DispatchError::Unknown(format!(
            "engine target {} did not answer the read for {key}",
            self.grpc_addr
        )))
    }

    /// Looks up the engine's retained submission record for a client id.
    ///
    /// `Ok(None)` means the engine does not currently retain the key; it does
    /// not prove the engine never accepted it, so the caller must still fail
    /// closed. Errors are retryable uncertainty and must not be treated as
    /// `None`.
    pub(crate) async fn lookup_submission(
        &mut self,
        client_order_id: &str,
    ) -> Result<Option<EngineSubmission>, DispatchError> {
        let key = format!("submission:{client_order_id}");
        let value = self.read_linearizable_value(&key).await?;
        if value.is_empty() || value == "null" {
            return Ok(None);
        }
        serde_json::from_str(&value).map(Some).map_err(|error| {
            DispatchError::Unknown(format!(
                "decode retained submission for {client_order_id}: {error}"
            ))
        })
    }

    /// Reads one resting or parked order by engine sequence, linearly.
    async fn engine_order(&mut self, sequence: u64) -> Result<Option<Order>, DispatchError> {
        let key = format!("orderbook_order:{sequence}");
        let value = self.read_linearizable_value(&key).await?;
        if value.is_empty() || value == "null" {
            return Ok(None);
        }
        serde_json::from_str(&value).map(Some).map_err(|error| {
            DispatchError::Unknown(format!("decode engine order {sequence}: {error}"))
        })
    }
}

/// Engine owner-indexed page reads used by amend recovery. The trait lets the
/// pagination and uniqueness rules be tested without a live engine.
trait OwnerOrderPages {
    async fn owner_order_page(
        &mut self,
        owner: u64,
        before: u64,
        limit: usize,
        stops: bool,
    ) -> Result<OrderPage, DispatchError>;
}

impl OwnerOrderPages for TargetClient {
    async fn owner_order_page(
        &mut self,
        owner: u64,
        before: u64,
        limit: usize,
        stops: bool,
    ) -> Result<OrderPage, DispatchError> {
        let prefix = if stops {
            "orderbook_stops_by_owner"
        } else {
            "orderbook_orders_by_owner"
        };
        let key = format!("{prefix}:{owner}:{before}:{limit}");
        let value = self.read_linearizable_value(&key).await?;
        if value.is_empty() || value == "null" {
            return Ok(OrderPage {
                orders: Vec::new(),
                next_before: None,
                has_more: false,
                total: 0,
            });
        }
        serde_json::from_str(&value)
            .map_err(|error| DispatchError::Unknown(format!("decode engine {key}: {error}")))
    }
}

fn leader_addr(status: &tonic::Status) -> Option<String> {
    status
        .metadata()
        .get("leader-addr")
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DispatchStats {
    pub scanned: u64,
    pub submitted: u64,
    pub cancelled: u64,
    pub amended: u64,
    pub rejected: u64,
    pub recovered: u64,
    pub quarantined: u64,
    pub retention_closed: u64,
    /// Pending amends completed from an engine-state reconciliation.
    pub amends_reconciled: u64,
    /// Pending amends re-sent because the engine still showed the old terms.
    pub amends_retried: u64,
    /// Pending amends the engine rejected during reconciliation.
    pub amends_rejected: u64,
    /// Engine `Batch` requests sent by the coalesced path.
    pub batched: u64,
    pub failures: u64,
    /// `AwaitPending` calls made while idle.
    pub await_waits: u64,
    /// Idle waits that returned a claimable page.
    pub await_ready: u64,
    /// Idle waits that timed out.
    pub await_timeouts: u64,
    /// Idle waits that failed or were unsupported by the ledger.
    pub await_errors: u64,
}

fn prepare_batch(
    batch: Vec<(OutboxRecord, OrderIntent)>,
) -> (Vec<MatchEngineRequest>, Vec<(OutboxRecord, OrderIntent)>) {
    let mut requests = Vec::with_capacity(batch.len());
    let mut prepared = Vec::with_capacity(batch.len());
    for (record, intent) in batch {
        if let Some(request) = batch_request(&intent, record.kind) {
            requests.push(request);
            prepared.push((record, intent));
        }
    }
    (requests, prepared)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AmendReconcileOutcome {
    /// The engine book does not yet disambiguate the order or its events have
    /// not been ingested up to a safe point.
    Waiting,
    /// The engine still showed the old terms; an amend retry was sent.
    Retried,
    /// The ledger applied the pending amend and bound the observed sequence.
    Confirmed,
    /// The engine rejected the retried amend; the ledger released its delta.
    Rejected,
}

/// Walks one owner-indexed engine order set page by page and records matches
/// for `predicate`. Returns whether the walk reached the end of the set. A
/// unique match is only trusted after a complete walk; once a second match is
/// seen the answer is ambiguous and the walk stops early.
async fn scan_owner_pages<P: OwnerOrderPages>(
    source: &mut P,
    owner: u64,
    stops: bool,
    predicate: &impl Fn(&Order) -> bool,
    matches: &mut Vec<Order>,
) -> Result<bool, DispatchError> {
    let mut before = u64::MAX;
    for _ in 0..AMEND_LOOKUP_MAX_PAGES {
        let page = source
            .owner_order_page(owner, before, AMEND_LOOKUP_PAGE, stops)
            .await?;
        for order in page.orders {
            if predicate(&order) {
                matches.push(order);
                if matches.len() > 1 {
                    return Ok(false);
                }
            }
        }
        if !page.has_more {
            return Ok(true);
        }
        match page.next_before {
            Some(next) if next < before => before = next,
            _ => return Ok(false),
        }
    }
    // The bounded walk did not reach the end of the owner's order set. The
    // caller waits for a later reconciliation pass rather than guessing from
    // a prefix that could contain a duplicate.
    Ok(false)
}

/// Finds the live engine order for an intent. The bound sequence is checked
/// first; when an amend moved the order to a fresh sequence, bounded
/// owner-indexed book/stop pages are searched for the owner/side and either
/// the old or the pending terms.
async fn locate_live_order(
    target: &mut TargetClient,
    intent: &OrderIntent,
) -> Result<Option<Order>, DispatchError> {
    if let Some(sequence) = intent.engine_sequence
        && let Some(order) = target.engine_order(sequence).await?
    {
        return Ok(Some(order));
    }
    let Some(pending) = intent.pending_amend else {
        return Ok(None);
    };
    let Some(owner) = intent.engine_order.owner_id else {
        return Ok(None);
    };
    let predicate = |order: &Order| amend_order_matches(intent, &pending, order);
    let mut matches = Vec::new();
    if !scan_owner_pages(target, owner, false, &predicate, &mut matches).await? {
        return Ok(None);
    }
    if !scan_owner_pages(target, owner, true, &predicate, &mut matches).await? {
        return Ok(None);
    }
    if matches.len() == 1 {
        return Ok(matches.pop());
    }
    Ok(None)
}

/// Whether a live engine order can be the intent's amended order: same owner
/// and side, showing either the pending terms or the pre-amend terms.
fn amend_order_matches(intent: &OrderIntent, pending: &PendingAmend, order: &Order) -> bool {
    let Some(owner) = intent.engine_order.owner_id else {
        return false;
    };
    order.owner_id == Some(owner)
        && order.side == intent.engine_order.side
        && ((order.price == pending.new_price && order.open_volume() == pending.new_volume)
            || (order.price == intent.price && order.open_volume() == intent.open_volume()))
}

pub struct Dispatcher {
    ledger: LedgerClient,
    targets: HashMap<u64, TargetClient>,
    page_limit: u32,
    idle: Duration,
    worker_id: u64,
    lease_ms: u64,
    /// Wait before a newly seen Submit/Cancel/Amend record is dispatched.
    /// Ledger-only entry leaves this at zero. The engine dedupe key keeps an
    /// inline migration caller safe if one is still running.
    grace: Duration,
    /// Stop retrying a Pending record once it is this many ledger sequences
    /// behind the current applied sequence. 0 disables the guard. This keeps a
    /// stuck intent inside the engine's 262,144-entry submission dedupe window.
    quarantine_after_seqs: u64,
    /// How often to compare each target's ledger cursor with the engine's
    /// retained-event window. Zero disables the monitor.
    retention_interval: Duration,
    /// How often to reconcile dispatched amends whose ordered `Amended` event
    /// has not confirmed them. Zero disables the reconciler.
    reconcile_interval: Duration,
    last_reconcile: Option<Instant>,
    reconcile_failures: FailureLog,
    /// Maximum requests coalesced into one engine `Batch`. 1 keeps the
    /// per-record path; the claim page remains the coalescing window.
    batch_max: usize,
    /// Maximum target groups whose engine Batch writes run concurrently.
    target_concurrency: usize,
    /// Maximum time to wait for a claimable outbox record while idle. Zero
    /// disables `AwaitPending` and keeps the fixed `idle` poll.
    await_pending: Duration,
    last_retention_check: Option<Instant>,
    /// Last close-only publication per target, so a still-stale target does
    /// not add a Raft entry on every poll. The gate is re-published after
    /// `RETENTION_REMARK` in case an operator reopened it early.
    retention_marks: HashMap<u64, Instant>,
    seen: HashMap<(u128, OutboxKind), Instant>,
    deferred: Vec<(Instant, OutboxRecord)>,
    /// Per outbox generation `(order, kind, outbox seq)`. A new mutation of the
    /// same kind (for example a second spot amend within 1 s) is a new generation
    /// and must not be throttled by the previous record's attempt.
    last_attempt: HashMap<(u128, OutboxKind, u64), Instant>,
    poll_failures: FailureLog,
    poll_backoff: Backoff,
    await_failures: FailureLog,
    retention_failures: FailureLog,
    stats: DispatchStats,
}

/// Identity of one outbox generation for the per-record retry throttle.
fn attempt_key(record: &OutboxRecord) -> (u128, OutboxKind, u64) {
    (record.order_id, record.kind, record.seq)
}

impl Dispatcher {
    pub fn new(
        ledger: LedgerClient,
        targets: HashMap<u64, EngineTarget>,
        page_limit: u32,
        idle: Duration,
    ) -> Result<Self, DispatchError> {
        let mut clients = HashMap::with_capacity(targets.len());
        for (target, config) in targets {
            clients.insert(target, TargetClient::new(config)?);
        }
        Ok(Self {
            ledger,
            targets: clients,
            page_limit,
            idle,
            worker_id: default_worker_id(),
            lease_ms: DEFAULT_LEASE_MS,
            // Ledger-only BFF order entry has no inline writer to wait for.
            // The deterministic engine key keeps an inline migration caller
            // safe if one is still running, so dispatch immediately.
            grace: Duration::ZERO,
            quarantine_after_seqs: 100_000,
            retention_interval: Duration::from_secs(5),
            reconcile_interval: Duration::from_secs(1),
            last_reconcile: None,
            reconcile_failures: FailureLog::new(WORKER_LOG_INTERVAL),
            batch_max: 1,
            target_concurrency: 8,
            await_pending: Duration::from_millis(1_000),
            last_retention_check: None,
            retention_marks: HashMap::new(),
            seen: HashMap::new(),
            deferred: Vec::new(),
            last_attempt: HashMap::new(),
            poll_failures: FailureLog::new(WORKER_LOG_INTERVAL),
            poll_backoff: Backoff::new(
                idle.max(Duration::from_millis(25)),
                WORKER_RECONNECT_BACKOFF_MAX,
            ),
            await_failures: FailureLog::new(WORKER_LOG_INTERVAL),
            retention_failures: FailureLog::new(WORKER_LOG_INTERVAL),
            stats: DispatchStats::default(),
        })
    }

    /// Overrides the replicated lease identity and duration. A lease must
    /// outlive one dispatch attempt (bounded by the engine RPC timeout and
    /// retries) or another replica can duplicate the call before the first one
    /// completes.
    pub fn with_lease(mut self, worker_id: u64, lease_ms: u64) -> Self {
        self.worker_id = worker_id.max(1);
        self.lease_ms = lease_ms.max(1);
        self
    }

    /// Sets how long a newly observed outbox record is left to a migration-era
    /// inline BFF before this worker may dispatch it. Ledger-only entry uses 0.
    pub fn with_grace(mut self, grace_ms: u64) -> Self {
        self.grace = Duration::from_millis(grace_ms);
        self
    }

    /// Coalesces up to `batch_max` engine writes for one target into a single
    /// `MatchEngineRequest::Batch`, and the resulting ledger bind/finish
    /// commands into one `LedgerCommand::Batch` entry. 1 disables batching.
    pub fn with_batch_max(mut self, batch_max: usize) -> Self {
        self.batch_max = batch_max.clamp(1, MAX_ENGINE_BATCH);
        self
    }

    /// Bounds concurrent target-group engine writes. 1 keeps the sequential
    /// target path; the default is 8.
    pub fn with_target_concurrency(mut self, concurrency: usize) -> Self {
        self.target_concurrency = concurrency.clamp(1, 64);
        self
    }

    /// Enables the idle `AwaitPending` watch. Zero restores the fixed poll.
    pub fn with_await_pending(mut self, wait: Duration) -> Self {
        self.await_pending = wait;
        self
    }

    /// Sets the quarantine threshold in ledger sequences; 0 disables it.
    pub fn with_quarantine_after(mut self, sequences: u64) -> Self {
        self.quarantine_after_seqs = sequences;
        self
    }

    /// Sets the cursor-vs-event-window monitor interval; zero disables it.
    pub fn with_retention_interval(mut self, interval: Duration) -> Self {
        self.retention_interval = interval;
        self
    }

    /// Sets the pending-amend reconciliation interval; zero disables it.
    pub fn with_reconcile_interval(mut self, interval: Duration) -> Self {
        self.reconcile_interval = interval;
        self
    }

    pub fn worker_id(&self) -> u64 {
        self.worker_id
    }

    pub fn stats(&self) -> DispatchStats {
        self.stats
    }

    fn retention_due(&self) -> bool {
        !self.retention_interval.is_zero()
            && self
                .last_retention_check
                .is_none_or(|last| last.elapsed() >= self.retention_interval)
    }

    /// Compares each target's replicated cursor with the engine's retained
    /// event window and closes a target that has fallen behind. This is the
    /// backup for a stopped ingestor: even if no worker observes `CursorExpired`,
    /// new places and amends stop once the oldest retained event is newer than
    /// the cursor.
    pub async fn check_retention_once(&mut self) {
        self.last_retention_check = Some(Instant::now());
        let mut targets = self.targets.keys().copied().collect::<Vec<_>>();
        targets.sort_unstable();
        let mut window_failures = 0usize;
        let mut cursor_failures = 0usize;
        let mut close_failures = 0usize;
        for target_id in targets {
            let Some(mut target) = self.targets.remove(&target_id) else {
                continue;
            };
            let engine_id = target.engine_id();
            let status = target.events_status().await;
            self.targets.insert(target_id, target);
            let status = match status {
                Ok(status) => status,
                Err(_) => {
                    window_failures += 1;
                    continue;
                }
            };
            let Some(oldest) = status.oldest_event_id else {
                continue;
            };
            let cursor = match self.ledger.cursor(target_id, engine_id).await {
                Ok(cursor) => cursor,
                Err(_) => {
                    cursor_failures += 1;
                    continue;
                }
            };
            let Some(cursor) = cursor else {
                continue;
            };
            if oldest <= cursor {
                continue;
            }
            if self
                .retention_marks
                .get(&target_id)
                .is_some_and(|last| last.elapsed() < RETENTION_REMARK)
            {
                continue;
            }
            let reason = format!(
                "cursor {}:{} is older than retained engine event {}:{}",
                cursor.log_index, cursor.ordinal, oldest.log_index, oldest.ordinal
            );
            match self
                .ledger
                .submit(&LedgerCommand::SetTargetStatus {
                    target: target_id,
                    close_only: true,
                    reason,
                })
                .await
            {
                Ok(response) if response.is_ok() => {
                    self.retention_marks.insert(target_id, Instant::now());
                    self.stats.retention_closed = self.stats.retention_closed.saturating_add(1);
                    tracing::info!(
                        target = target_id,
                        cursor = cursor.log_index,
                        oldest = oldest.log_index,
                        "retention monitor closed a stale target"
                    );
                }
                Ok(_) => close_failures += 1,
                Err(_) => close_failures += 1,
            }
        }
        if window_failures + cursor_failures + close_failures == 0 {
            if let Some(recovered) = self.retention_failures.succeed() {
                tracing::info!(
                    attempts = recovered.attempts,
                    elapsed_ms = recovered.elapsed_ms,
                    suppressed = recovered.suppressed,
                    "retention monitor recovered"
                );
            }
        } else if let Some(notice) = self.retention_failures.fail() {
            warn!(
                window_failures,
                cursor_failures,
                close_failures,
                attempts = notice.attempts,
                elapsed_ms = notice.elapsed_ms,
                suppressed = notice.suppressed,
                "retention monitor failed; will retry"
            );
        }
    }

    /// Waits up to `await_pending` for a claimable outbox record using the
    /// ledger's applied-sequence watch. Returns true when the caller should
    /// re-check immediately: either a page may be ready or the wait timed out
    /// (the server already paced the loop). Returns false when waiting is
    /// disabled or the call failed, so the caller uses its idle sleep. The
    /// returned records are a preview; `run_once` still claims them and the
    /// replicated lease remains the authority.
    pub async fn wait_for_work(&mut self) -> bool {
        !matches!(
            self.wait_for_work_status().await,
            WaitForWorkStatus::Unavailable
        )
    }

    async fn wait_for_work_status(&mut self) -> WaitForWorkStatus {
        if self.await_pending.is_zero() {
            return WaitForWorkStatus::Unavailable;
        }
        let wait_ms = self.await_pending.as_millis().min(5_000) as u64;
        let mut targets = self.targets.keys().copied().collect::<Vec<_>>();
        targets.sort_unstable();
        self.stats.await_waits = self.stats.await_waits.saturating_add(1);
        match self
            .ledger
            .await_pending(
                self.worker_id,
                unix_ms(),
                self.page_limit,
                &targets,
                wait_ms,
            )
            .await
        {
            Ok(records) if records.is_empty() => {
                if let Some(recovered) = self.await_failures.succeed() {
                    tracing::info!(
                        attempts = recovered.attempts,
                        elapsed_ms = recovered.elapsed_ms,
                        suppressed = recovered.suppressed,
                        "ledger dispatcher await_pending recovered"
                    );
                }
                self.stats.await_timeouts = self.stats.await_timeouts.saturating_add(1);
                WaitForWorkStatus::Timeout
            }
            Ok(records) => {
                if let Some(recovered) = self.await_failures.succeed() {
                    tracing::info!(
                        attempts = recovered.attempts,
                        elapsed_ms = recovered.elapsed_ms,
                        suppressed = recovered.suppressed,
                        "ledger dispatcher await_pending recovered"
                    );
                }
                self.stats.await_ready = self.stats.await_ready.saturating_add(1);
                WaitForWorkStatus::Preview(records)
            }
            Err(ClientError::Status(status)) if status.code() == tonic::Code::Unimplemented => {
                self.stats.await_errors = self.stats.await_errors.saturating_add(1);
                self.await_pending = Duration::ZERO;
                warn!("ledger has no AwaitPending RPC; falling back to idle polling");
                WaitForWorkStatus::Unavailable
            }
            Err(error) => {
                self.stats.await_errors = self.stats.await_errors.saturating_add(1);
                if let Some(notice) = self.await_failures.fail() {
                    warn!(
                        ?error,
                        attempts = notice.attempts,
                        elapsed_ms = notice.elapsed_ms,
                        suppressed = notice.suppressed,
                        "await_pending failed; falling back to idle polling"
                    );
                }
                WaitForWorkStatus::Unavailable
            }
        }
    }

    /// Claims one page of pending outbox records and dispatches them.
    ///
    /// The replicated lease prevents another dispatcher replica from claiming
    /// the same record until it expires or the owner completes it. The engine
    /// client-order id and the ledger bind/reject commands remain the final
    /// idempotency barrier if a worker dies mid-call.
    pub async fn run_once(&mut self) -> Result<usize, DispatchError> {
        // A claim is a replicated write. Check the cheap local pending page
        // first so an idle dispatcher does not append an empty `ClaimOutbox`
        // entry on every poll; the next poll catches a newly committed intent.
        let peek = self
            .ledger
            .pending_outbox(self.page_limit)
            .await
            .map_err(ledger_error)?;
        self.run_once_with_preview(peek).await
    }

    /// Continues a claimed-page pass from the `AwaitPending` preview page,
    /// skipping the redundant `PendingOutbox` peek on the wake path.
    async fn run_once_prefetched(
        &mut self,
        preview: Vec<OutboxRecord>,
    ) -> Result<usize, DispatchError> {
        self.run_once_with_preview(preview).await
    }

    async fn run_once_with_preview(
        &mut self,
        peek: Vec<OutboxRecord>,
    ) -> Result<usize, DispatchError> {
        let reconciled = self.reconcile_awaiting_amends_if_due().await;
        let mut targets = self.targets.keys().copied().collect::<Vec<_>>();
        targets.sort_unstable();
        let now = Instant::now();
        let due_deferred = self.deferred.iter().any(|(at, _)| *at <= now);
        if peek.is_empty() && !due_deferred {
            return Ok(reconciled);
        }
        let records = match self
            .ledger
            .claim_outbox(
                self.worker_id,
                unix_ms(),
                self.lease_ms,
                self.page_limit,
                &targets,
            )
            .await
        {
            Ok(records) => records,
            // Rolling upgrade compatibility: an older ledger has no claim RPC.
            // Fall back to the shared pending page; dispatch stays idempotent.
            Err(ClientError::Status(status)) if status.code() == tonic::Code::Unimplemented => self
                .ledger
                .pending_outbox(self.page_limit)
                .await
                .map_err(ledger_error)?,
            Err(error) => return Err(ledger_error(error)),
        };
        let scanned = records.len();
        let mut ready = Vec::new();
        self.deferred.retain(|(at, record)| {
            if *at <= now {
                ready.push(*record);
                false
            } else {
                true
            }
        });
        for record in records {
            let key = (record.order_id, record.kind);
            let first = *self.seen.entry(key).or_insert(now);
            if now.duration_since(first) < self.grace {
                // The inline BFF usually binds/confirms within this window.
                // Keep the claimed record and retry it after the grace instead
                // of issuing a duplicate engine request now.
                if !self.deferred.iter().any(|(_, pending)| {
                    pending.order_id == record.order_id && pending.kind == record.kind
                }) {
                    self.deferred.push((first + self.grace, record));
                }
                continue;
            }
            ready.push(record);
        }
        let dispatched = self.dispatch_records(ready).await;
        self.seen
            .retain(|_, seen| now.duration_since(*seen) < Duration::from_secs(300));
        self.stats.scanned = self.stats.scanned.saturating_add(scanned as u64);
        Ok(dispatched.saturating_add(reconciled))
    }

    /// Dispatches a claimed page, coalescing per target when batching is
    /// enabled. Records that hit the stale/quarantine path stay on the
    /// per-record path so the existing lookup and claim guard is unchanged.
    async fn dispatch_records(&mut self, records: Vec<OutboxRecord>) -> usize {
        if self.batch_max <= 1 || records.len() <= 1 {
            let mut dispatched = 0usize;
            for record in records {
                if self.dispatch_one(record).await {
                    dispatched = dispatched.saturating_add(1);
                }
            }
            return dispatched;
        }

        let current = self.ledger.last_seq();
        let order_ids: Vec<OrderId> = records.iter().map(|record| record.order_id).collect();
        let views = match self.ledger.orders(&order_ids).await {
            Ok(views) => views,
            Err(error) => {
                self.stats.failures = self.stats.failures.saturating_add(1);
                warn!(
                    ?error,
                    records = records.len(),
                    "ledger outbox batch read failed"
                );
                return 0;
            }
        };
        let views: HashMap<OrderId, OrderView> = order_ids
            .iter()
            .copied()
            .zip(views)
            .filter_map(|(order_id, view)| view.map(|view| (order_id, view)))
            .collect();
        let mut groups: HashMap<u64, Vec<(OutboxRecord, OrderIntent)>> = HashMap::new();
        let mut fallback = Vec::new();
        for record in records {
            let key = attempt_key(&record);
            if let Some(last) = self.last_attempt.get(&key)
                && last.elapsed() < Duration::from_secs(1)
            {
                continue;
            }
            let Some(view) = views.get(&record.order_id) else {
                continue;
            };
            let pending = match record.kind {
                OutboxKind::Submit => view.submit == OutboxState::Pending,
                OutboxKind::Cancel => view.cancel == Some(OutboxState::Pending),
                OutboxKind::Amend => view.amend == Some(OutboxState::Pending),
            };
            if !pending {
                continue;
            }
            let intent = view.order;
            if intent.state.is_terminal() {
                continue;
            }
            if record.kind == OutboxKind::Cancel && intent.pending_amend.is_some() {
                // Resolve against the live engine order on the per-record path;
                // a stuck pending amend must not block cancel forever.
                fallback.push(record);
                continue;
            }
            // Keep the existing lookup/claim guard on the per-record path; it
            // is rare and must not be weakened by the coalesced path.
            let stale = self.quarantine_after_seqs > 0
                && record.seq.saturating_add(self.quarantine_after_seqs) <= current
                && record.attempts > 0;
            if stale || (record.kind == OutboxKind::Amend && intent.pending_amend.is_none()) {
                fallback.push(record);
                continue;
            }
            groups
                .entry(intent.target)
                .or_default()
                .push((record, intent));
        }

        let mut targets = groups.keys().copied().collect::<Vec<_>>();
        targets.sort_unstable();
        let mut jobs = Vec::new();
        for target_id in targets {
            let group = groups.remove(&target_id).expect("target group");
            let Some(target) = self.targets.get(&target_id).cloned() else {
                self.stats.failures = self.stats.failures.saturating_add(1);
                warn!(target = target_id, "no engine client for ledger target");
                continue;
            };
            let engine_id = target.engine_id();
            let mut chunks = std::collections::VecDeque::new();
            for chunk in group.chunks(self.batch_max) {
                let (requests, prepared) = prepare_batch(chunk.to_vec());
                if requests.is_empty() {
                    continue;
                }
                let now = Instant::now();
                for (record, _) in &prepared {
                    self.last_attempt.insert(attempt_key(record), now);
                }
                chunks.push_back((requests, prepared));
            }
            if !chunks.is_empty() {
                jobs.push((target_id, engine_id, target.clone(), chunks));
            }
        }

        let concurrency = self.target_concurrency.max(1);
        let mut dispatched = 0usize;
        // Each target's engine writes preserve chunk order, but a chunk's
        // engine response is committed to the ledger before the next chunk
        // is sent. Binding only after every chunk of a large page would leave
        // earlier fills unbound while later engine writes run and can exceed
        // the ingestor's bind grace.
        while !jobs.is_empty() {
            let round = jobs
                .drain(..)
                .map(|(target_id, engine_id, target, mut chunks)| {
                    let (requests, prepared) = chunks.pop_front().expect("non-empty chunk queue");
                    (target_id, engine_id, target, chunks, requests, prepared)
                })
                .collect::<Vec<_>>();
            let results = futures::stream::iter(round.into_iter().map(
                |(target_id, engine_id, mut target, chunks, requests, prepared)| async move {
                    let result = target.write(&MatchEngineRequest::Batch { requests }).await;
                    let transport_failure = matches!(result, Err(DispatchError::Unknown(_)));
                    (
                        target_id,
                        engine_id,
                        target,
                        chunks,
                        prepared,
                        result,
                        transport_failure,
                    )
                },
            ))
            .buffer_unordered(concurrency)
            .collect::<Vec<_>>()
            .await;

            for (target_id, engine_id, target, chunks, prepared, result, transport_failure) in
                results
            {
                let count = prepared.len();
                match result {
                    Ok(result) => {
                        let MatchEngineResponse { error, batch, .. } = result.response;
                        if error.is_none() && batch.len() == count {
                            self.stats.batched = self.stats.batched.saturating_add(1);
                            dispatched = dispatched.saturating_add(
                                self.finish_batch(target_id, engine_id, prepared, batch)
                                    .await,
                            );
                        } else {
                            warn!(
                                target = target_id,
                                expected = count,
                                actual = batch.len(),
                                error = ?error,
                                "engine batch response did not match the request; retrying per record"
                            );
                            dispatched = dispatched
                                .saturating_add(self.retry_prepared(target_id, prepared).await);
                        }
                    }
                    Err(DispatchError::Definite(message)) => {
                        warn!(
                            target = target_id,
                            reason = %message,
                            "engine rejected the batch; retrying per record"
                        );
                        dispatched = dispatched
                            .saturating_add(self.retry_prepared(target_id, prepared).await);
                    }
                    Err(error) => {
                        self.stats.failures = self.stats.failures.saturating_add(1);
                        warn!(target = target_id, ?error, "batched engine dispatch failed");
                    }
                }
                if !transport_failure && !chunks.is_empty() {
                    jobs.push((target_id, engine_id, target, chunks));
                }
            }
        }
        for record in fallback {
            if self.dispatch_one(record).await {
                dispatched = dispatched.saturating_add(1);
            }
        }
        dispatched
    }

    async fn retry_prepared(
        &mut self,
        _target_id: u64,
        prepared: Vec<(OutboxRecord, OrderIntent)>,
    ) -> usize {
        for (record, _) in &prepared {
            self.last_attempt.remove(&attempt_key(record));
        }
        let mut dispatched = 0usize;
        for (record, _) in prepared {
            if self.dispatch_one(record).await {
                dispatched = dispatched.saturating_add(1);
            }
        }
        dispatched
    }

    /// Commits the engine responses for one coalesced target batch.
    async fn finish_batch(
        &mut self,
        target_id: u64,
        engine_id: u64,
        prepared: Vec<(OutboxRecord, OrderIntent)>,
        responses: Vec<MatchEngineResponse>,
    ) -> usize {
        let count = prepared.len();
        let mut binds: HashMap<OrderId, u64> = HashMap::new();
        let mut commands = Vec::new();
        for ((record, intent), response) in prepared.into_iter().zip(responses) {
            match record.kind {
                OutboxKind::Submit => {
                    if response.error.is_some() || place_rejected(&response) {
                        log_engine_rejection(&intent, &response);
                        commands.push(LedgerCommand::RejectOrder {
                            order_id: intent.id,
                        });
                        self.stats.rejected = self.stats.rejected.saturating_add(1);
                    } else if let Some(sequence) = response.sequence {
                        match terminal_without_fill(&response, sequence) {
                            Some(state) => commands.push(LedgerCommand::BindAndFinish {
                                order_id: intent.id,
                                engine_id,
                                engine_sequence: sequence,
                                state,
                            }),
                            None => {
                                binds.insert(intent.id, sequence);
                            }
                        }
                        self.stats.submitted = self.stats.submitted.saturating_add(1);
                    }
                }
                OutboxKind::Cancel => {
                    if response.error.is_none() {
                        self.stats.cancelled = self.stats.cancelled.saturating_add(1);
                    }
                }
                OutboxKind::Amend => {
                    if response.error.is_some() || amend_rejected(&response) {
                        log_engine_rejection(&intent, &response);
                        commands.push(LedgerCommand::RejectAmend {
                            order_id: intent.id,
                        });
                        self.stats.rejected = self.stats.rejected.saturating_add(1);
                    } else {
                        // Do not confirm or bind the new sequence from the
                        // dispatcher: the ingestor confirms and binds when the
                        // replicated Amended event lands, after any fill ordered
                        // before it has applied against the old terms.
                        commands.push(LedgerCommand::AckAmendDispatch {
                            order_id: intent.id,
                        });
                        self.stats.amended = self.stats.amended.saturating_add(1);
                    }
                }
            }
        }
        let binds = binds.into_iter().collect::<Vec<_>>();
        self.submit_ledger_batch(target_id, engine_id, binds, commands)
            .await;
        count
    }

    /// Commits one page of binds/finishes in a single ledger `Batch`. If the
    /// atomic `BindOrders` sub-command is rejected, each bind is retried
    /// individually so one bad row cannot hold the rest of the page.
    async fn submit_ledger_batch(
        &mut self,
        target_id: u64,
        engine_id: u64,
        binds: Vec<(OrderId, u64)>,
        commands: Vec<LedgerCommand>,
    ) {
        let mut all = Vec::with_capacity(commands.len() + 1);
        if !binds.is_empty() {
            all.push(LedgerCommand::BindOrders {
                engine_id,
                binds: binds.clone(),
            });
        }
        all.extend(commands);
        for chunk in all.chunks(crate::submit::MAX_BATCH_COMMANDS) {
            let command = LedgerCommand::Batch {
                commands: chunk.to_vec(),
            };
            match self.ledger.submit(&command).await {
                Ok(response) => {
                    if matches!(chunk.first(), Some(LedgerCommand::BindOrders { .. }))
                        && response.batch.first().is_some_and(|item| !item.is_ok())
                    {
                        for (order_id, sequence) in &binds {
                            let _ = self
                                .ledger
                                .submit(&LedgerCommand::BindOrder {
                                    order_id: *order_id,
                                    engine_id,
                                    engine_sequence: *sequence,
                                })
                                .await;
                        }
                    }
                }
                Err(error) => {
                    self.stats.failures = self.stats.failures.saturating_add(1);
                    warn!(target = target_id, ?error, "batched ledger bind failed");
                }
            }
        }
    }

    async fn dispatch_one(&mut self, record: OutboxRecord) -> bool {
        let key = attempt_key(&record);
        if let Some(last) = self.last_attempt.get(&key)
            && last.elapsed() < Duration::from_secs(1)
        {
            return false;
        }
        self.last_attempt.insert(key, Instant::now());
        match self.dispatch(record).await {
            Ok(()) => {}
            Err(DispatchError::Definite(message)) => {
                self.stats.failures = self.stats.failures.saturating_add(1);
                warn!(
                    order = record.order_id,
                    reason = %message,
                    "ledger outbox dispatch rejected"
                );
            }
            Err(error) => {
                self.stats.failures = self.stats.failures.saturating_add(1);
                warn!(
                    ?error,
                    order = record.order_id,
                    "ledger outbox dispatch failed"
                );
            }
        }
        true
    }

    async fn dispatch(&mut self, record: OutboxRecord) -> Result<(), DispatchError> {
        let Some(view) = self
            .ledger
            .order(record.order_id)
            .await
            .map_err(ledger_error)?
        else {
            return Ok(());
        };
        // The inline BFF may have bound, confirmed or cancelled this record
        // while it sat in our deferred queue. Only the record that is still
        // pending is ours to dispatch.
        let pending = match record.kind {
            OutboxKind::Submit => view.submit == OutboxState::Pending,
            OutboxKind::Cancel => view.cancel == Some(OutboxState::Pending),
            OutboxKind::Amend => view.amend == Some(OutboxState::Pending),
        };
        if !pending {
            return Ok(());
        }
        let intent = view.order;
        if intent.state.is_terminal() {
            return Ok(());
        }
        if record.kind == OutboxKind::Cancel && intent.pending_amend.is_some() {
            // Break an orphaned pending amend instead of deferring forever:
            // cancel the live engine order matching either the old or pending
            // terms and let the ordered Cancelled event clear both flags.
            let mut target = self.targets.remove(&intent.target).ok_or_else(|| {
                DispatchError::Config(format!(
                    "no engine mapping for ledger target {}",
                    intent.target
                ))
            })?;
            let result = self.cancel_pending_amend(&mut target, &intent).await;
            self.targets.insert(intent.target, target);
            return result;
        }
        let current = self.ledger.last_seq();
        // `attempts` is the claim count as it stood before this claim, so a
        // nonzero value means an earlier dispatcher may already have written
        // to the engine. Age alone is not enough: a burst of placements can
        // put a healthy, never-attempted queue far behind the ledger head.
        let stale = self.quarantine_after_seqs > 0
            && record.seq.saturating_add(self.quarantine_after_seqs) <= current
            && record.attempts > 0;
        if stale {
            // A stale Submit may still have a retained engine record. Ask the
            // engine for the original sequence before declaring the outcome
            // unknown: binding it is safe and avoids a manual rebind. A lookup
            // error is retryable uncertainty and must not quarantine the row.
            if record.kind == OutboxKind::Submit {
                let mut target = self.targets.remove(&intent.target).ok_or_else(|| {
                    DispatchError::Config(format!(
                        "no engine mapping for ledger target {}",
                        intent.target
                    ))
                })?;
                let engine_id = target.engine_id();
                let lookup = target
                    .lookup_submission(&engine_intent_key(record.order_id))
                    .await;
                let recovery = match lookup {
                    Ok(Some(submission)) => Some(
                        self.recover_stale_submission(&mut target, &intent, submission, engine_id)
                            .await,
                    ),
                    Ok(None) => None,
                    Err(error) => {
                        self.targets.insert(intent.target, target);
                        return Err(error);
                    }
                };
                self.targets.insert(intent.target, target);
                if let Some(result) = recovery {
                    return result;
                }
            } else if record.kind == OutboxKind::Cancel {
                // A stale cancel must still remove a live engine order; do not
                // quarantine it while the order rests in the book.
                let mut target = self.targets.remove(&intent.target).ok_or_else(|| {
                    DispatchError::Config(format!(
                        "no engine mapping for ledger target {}",
                        intent.target
                    ))
                })?;
                let result = self.cancel_stale_order(&mut target, &intent).await;
                self.targets.insert(intent.target, target);
                return result;
            }
            let reason = format!(
                "outbox seq {} is at least {} behind ledger seq {} after {} earlier claim(s); engine submission lookup did not resolve the intent",
                record.seq, self.quarantine_after_seqs, current, record.attempts
            );
            let _ = self
                .ledger
                .submit(&LedgerCommand::QuarantineOutbox {
                    order_id: record.order_id,
                    kind: record.kind,
                    reason,
                })
                .await;
            self.stats.quarantined = self.stats.quarantined.saturating_add(1);
            return Ok(());
        }
        let mut target = self.targets.remove(&intent.target).ok_or_else(|| {
            DispatchError::Config(format!(
                "no engine mapping for ledger target {}",
                intent.target
            ))
        })?;
        let result = match record.kind {
            OutboxKind::Submit => self.submit(&mut target, intent).await,
            OutboxKind::Cancel => self.cancel(&mut target, intent).await,
            OutboxKind::Amend => self.amend(&mut target, intent).await,
        };
        self.targets.insert(intent.target, target);
        result
    }

    async fn cursor_caught_up(
        &mut self,
        target: &mut TargetClient,
        target_id: u64,
        engine_id: u64,
    ) -> Result<bool, DispatchError> {
        let status = target.events_status().await?;
        let Some(last) = status.last_event_id else {
            return Ok(true);
        };
        let cursor = self
            .ledger
            .cursor(target_id, engine_id)
            .await
            .map_err(ledger_error)?;
        Ok(cursor.is_some_and(|cursor| cursor >= last))
    }

    /// Resolves a stale Submit whose bind was rejected. A terminal mapping may
    /// be displaced by the replicated `BindOrder` rule; a conflicting live
    /// mapping is quarantined once instead of retrying forever. A terminal
    /// intent is never rebound: the recovered engine order is cancelled instead.
    async fn recover_stale_submission(
        &mut self,
        target: &mut TargetClient,
        intent: &OrderIntent,
        submission: EngineSubmission,
        engine_id: u64,
    ) -> Result<(), DispatchError> {
        let response = self
            .ledger
            .submit(&LedgerCommand::BindOrder {
                order_id: intent.id,
                engine_id,
                engine_sequence: submission.order_sequence,
            })
            .await
            .map_err(ledger_error)?;
        if response.is_ok() {
            self.stats.recovered = self.stats.recovered.saturating_add(1);
            tracing::info!(
                order = intent.id,
                sequence = submission.order_sequence,
                "recovered a stale engine submission"
            );
            return Ok(());
        }
        match &response.outcome {
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::OrderTerminal,
            } => {
                // A cancelled/rejected intent must not be resurrected by a
                // late engine submission. Clean up the live engine order best
                // effort so it cannot remain resting as an orphan.
                if let Ok(Some(live)) = target.engine_order(submission.order_sequence).await {
                    let key = format!(
                        "cancel-stale:{}:{}:{}",
                        intent.id,
                        live.sequence,
                        live.price.raw()
                    );
                    if let Err(error) = target
                        .write(&MatchEngineRequest::Cancel {
                            order: live,
                            client_request_id: Some(key),
                        })
                        .await
                    {
                        warn!(
                            order = intent.id,
                            sequence = submission.order_sequence,
                            ?error,
                            "failed to cancel an engine order recovered for a terminal intent"
                        );
                    }
                }
                tracing::info!(
                    order = intent.id,
                    sequence = submission.order_sequence,
                    state = intent.state.as_str(),
                    "ignored a stale engine submission for a terminal intent"
                );
                Ok(())
            }
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::SequenceAlreadyBound,
            } => {
                let conflict = self
                    .ledger
                    .order_by_sequence_shared(intent.target, submission.order_sequence)
                    .await
                    .map_err(ledger_error)?;
                if let Some(conflict) = &conflict
                    && conflict.order.state.is_terminal()
                {
                    let retry = self
                        .ledger
                        .submit(&LedgerCommand::BindOrder {
                            order_id: intent.id,
                            engine_id,
                            engine_sequence: submission.order_sequence,
                        })
                        .await
                        .map_err(ledger_error)?;
                    if retry.is_ok() {
                        self.stats.recovered = self.stats.recovered.saturating_add(1);
                        tracing::info!(
                            order = intent.id,
                            sequence = submission.order_sequence,
                            "recovered a stale engine submission over a terminal conflict"
                        );
                        return Ok(());
                    }
                }
                let conflict_label = conflict.map_or_else(
                    || "unknown".to_string(),
                    |view| format!("{} ({})", view.order.id, view.order.state.as_str()),
                );
                let reason = format!(
                    "engine submission {}:{} conflicts with ledger order {conflict_label} at the same sequence",
                    submission.log_index, submission.order_sequence
                );
                let _ = self
                    .ledger
                    .submit(&LedgerCommand::QuarantineOutbox {
                        order_id: intent.id,
                        kind: OutboxKind::Submit,
                        reason: reason.clone(),
                    })
                    .await;
                self.stats.quarantined = self.stats.quarantined.saturating_add(1);
                warn!(
                    order = intent.id,
                    sequence = submission.order_sequence,
                    %reason,
                    "quarantined stale engine submission with a conflicting ledger sequence"
                );
                Ok(())
            }
            _ => {
                let reason = format!(
                    "engine submission {}:{} found but bind rejected: {:?}",
                    submission.log_index, submission.order_sequence, response.outcome
                );
                let _ = self
                    .ledger
                    .submit(&LedgerCommand::QuarantineOutbox {
                        order_id: intent.id,
                        kind: OutboxKind::Submit,
                        reason: reason.clone(),
                    })
                    .await;
                self.stats.quarantined = self.stats.quarantined.saturating_add(1);
                warn!(
                    order = intent.id,
                    sequence = submission.order_sequence,
                    %reason,
                    "quarantined stale engine submission after bind rejection"
                );
                Ok(())
            }
        }
    }

    /// Handles a Cancel outbox record that outlived the quarantine window. If
    /// the engine order still rests, cancel it directly so a stuck old record
    /// cannot leave an orphan resting order; quarantine only when the engine
    /// has no such order under the bound sequence.
    async fn cancel_stale_order(
        &mut self,
        target: &mut TargetClient,
        intent: &OrderIntent,
    ) -> Result<(), DispatchError> {
        let live = match intent.engine_sequence {
            Some(sequence) => target.engine_order(sequence).await?,
            None => None,
        };
        let Some(live) = live else {
            let reason = format!(
                "stale cancel outbox for order {} found no resting engine order at sequence {:?}",
                intent.id, intent.engine_sequence
            );
            let _ = self
                .ledger
                .submit(&LedgerCommand::QuarantineOutbox {
                    order_id: intent.id,
                    kind: OutboxKind::Cancel,
                    reason: reason.clone(),
                })
                .await;
            self.stats.quarantined = self.stats.quarantined.saturating_add(1);
            warn!(order = intent.id, %reason, "quarantined stale cancel with no live engine order");
            return Ok(());
        };
        let request = MatchEngineRequest::Cancel {
            order: live,
            client_request_id: Some(engine_cancel_key(&live, intent.id)),
        };
        match target.write(&request).await {
            Ok(result) => {
                if result.response.error.is_none()
                    && !result
                        .response
                        .events
                        .iter()
                        .any(|event| event.kind == MatchEventKind::Rejected)
                {
                    self.stats.cancelled = self.stats.cancelled.saturating_add(1);
                }
                Ok(())
            }
            Err(DispatchError::Definite(_)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Cancels the live engine order for an intent with a pending amend,
    /// matching either its old or new terms. If the amend moved the order to a
    /// fresh sequence, the ledger is reconciled to that sequence first so the
    /// ordered `Cancelled` event can finish the intent.
    async fn cancel_pending_amend(
        &mut self,
        target: &mut TargetClient,
        intent: &OrderIntent,
    ) -> Result<(), DispatchError> {
        let Some(live) = locate_live_order(target, intent).await? else {
            return Ok(());
        };
        if intent.engine_sequence != Some(live.sequence) {
            if !self
                .cursor_caught_up(target, intent.target, target.engine_id())
                .await?
            {
                return Ok(());
            }
            let Some(pending) = intent.pending_amend else {
                return Ok(());
            };
            if live.price != pending.new_price || live.open_volume() != pending.new_volume {
                return Ok(());
            }
            let response = self
                .ledger
                .submit(&LedgerCommand::ReconcileAmend {
                    order_id: intent.id,
                    engine_id: target.engine_id(),
                    engine_sequence: live.sequence,
                })
                .await
                .map_err(ledger_error)?;
            if !response.is_ok() {
                return Ok(());
            }
            self.stats.amends_reconciled = self.stats.amends_reconciled.saturating_add(1);
        }
        let request = MatchEngineRequest::Cancel {
            order: live,
            client_request_id: Some(engine_cancel_key(&live, intent.id)),
        };
        match target.write(&request).await {
            Ok(result) => {
                if result.response.error.is_none()
                    && !result
                        .response
                        .events
                        .iter()
                        .any(|event| event.kind == MatchEventKind::Rejected)
                {
                    self.stats.cancelled = self.stats.cancelled.saturating_add(1);
                }
                Ok(())
            }
            Err(DispatchError::Definite(_)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Reconciles one dispatched amend whose ordered `Amended` event has not
    /// confirmed it. Confirms the observed engine terms when the event cursor
    /// is caught up, retries the amend with a fresh deterministic key when the
    /// engine still shows the old terms, or waits for the ingestor.
    async fn reconcile_one_pending_amend(
        &mut self,
        target: &mut TargetClient,
        intent: &OrderIntent,
    ) -> Result<AmendReconcileOutcome, DispatchError> {
        let Some(pending) = intent.pending_amend else {
            return Ok(AmendReconcileOutcome::Waiting);
        };
        if !self
            .cursor_caught_up(target, intent.target, target.engine_id())
            .await?
        {
            return Ok(AmendReconcileOutcome::Waiting);
        }
        let Some(live) = locate_live_order(target, intent).await? else {
            return Ok(AmendReconcileOutcome::Waiting);
        };
        if live.price == pending.new_price && live.open_volume() == pending.new_volume {
            let response = self
                .ledger
                .submit(&LedgerCommand::ReconcileAmend {
                    order_id: intent.id,
                    engine_id: target.engine_id(),
                    engine_sequence: live.sequence,
                })
                .await
                .map_err(ledger_error)?;
            if response.is_ok() {
                self.stats.amends_reconciled = self.stats.amends_reconciled.saturating_add(1);
                tracing::info!(
                    order = intent.id,
                    sequence = live.sequence,
                    "reconciled a pending amend from the engine book"
                );
                return Ok(AmendReconcileOutcome::Confirmed);
            }
            return match response.outcome {
                LedgerOutcome::Rejected {
                    code: LedgerErrorCode::NoPendingAmend | LedgerErrorCode::OrderTerminal,
                } => Ok(AmendReconcileOutcome::Waiting),
                other => Err(DispatchError::Ledger(format!(
                    "reconcile amend {} rejected: {other:?}",
                    intent.id
                ))),
            };
        }
        if live.price == intent.price && live.open_volume() == intent.open_volume() {
            // The engine still shows the old terms: the acked amend did not
            // apply (for example an idempotency-key collision). Retry with a
            // distinct deterministic key; a later reconciliation confirms the
            // resulting engine state even if the fresh event is not observed.
            let key = format!(
                "{}:reconcile",
                engine_amend_key(
                    &live,
                    intent.id,
                    live.open_volume(),
                    Some(pending.new_price),
                    Some(pending.new_volume),
                )
            );
            let request = MatchEngineRequest::Amend {
                order: live,
                price: Some(pending.new_price),
                volume: Some(pending.new_volume),
                client_request_id: Some(key),
            };
            match target.write(&request).await {
                Ok(result) => {
                    if result.response.error.is_some() || amend_rejected(&result.response) {
                        log_engine_rejection(intent, &result.response);
                        let _ = self
                            .ledger
                            .submit(&LedgerCommand::RejectAmend {
                                order_id: intent.id,
                            })
                            .await;
                        self.stats.amends_rejected = self.stats.amends_rejected.saturating_add(1);
                        Ok(AmendReconcileOutcome::Rejected)
                    } else {
                        self.stats.amends_retried = self.stats.amends_retried.saturating_add(1);
                        Ok(AmendReconcileOutcome::Retried)
                    }
                }
                Err(DispatchError::Definite(_)) => {
                    let _ = self
                        .ledger
                        .submit(&LedgerCommand::RejectAmend {
                            order_id: intent.id,
                        })
                        .await;
                    self.stats.amends_rejected = self.stats.amends_rejected.saturating_add(1);
                    Ok(AmendReconcileOutcome::Rejected)
                }
                Err(error) => Err(error),
            }
        } else {
            Ok(AmendReconcileOutcome::Waiting)
        }
    }

    /// Periodic recovery for pending amends whose ordered `Amended` event was
    /// lost or never emitted. Returns the number of actions attempted.
    async fn reconcile_awaiting_amends_if_due(&mut self) -> usize {
        if self.reconcile_interval.is_zero()
            || self
                .last_reconcile
                .is_some_and(|last| last.elapsed() < self.reconcile_interval)
        {
            return 0;
        }
        self.last_reconcile = Some(Instant::now());
        let views = match self.ledger.pending_amends(256).await {
            Ok(views) => views,
            Err(ClientError::Status(status)) if status.code() == tonic::Code::Unimplemented => {
                self.reconcile_interval = Duration::ZERO;
                warn!("ledger has no PendingAmends RPC; amend reconciliation disabled");
                return 0;
            }
            Err(error) => {
                if let Some(notice) = self.reconcile_failures.fail() {
                    warn!(
                        ?error,
                        attempts = notice.attempts,
                        elapsed_ms = notice.elapsed_ms,
                        suppressed = notice.suppressed,
                        "pending amend reconciliation scan failed"
                    );
                }
                return 0;
            }
        };
        if let Some(recovered) = self.reconcile_failures.succeed() {
            tracing::info!(
                attempts = recovered.attempts,
                elapsed_ms = recovered.elapsed_ms,
                suppressed = recovered.suppressed,
                "pending amend reconciliation recovered"
            );
        }
        let mut actions = 0usize;
        for view in views {
            let intent = view.order;
            let Some(mut target) = self.targets.remove(&intent.target) else {
                continue;
            };
            let result = self.reconcile_one_pending_amend(&mut target, &intent).await;
            self.targets.insert(intent.target, target);
            match result {
                Ok(AmendReconcileOutcome::Waiting) => {}
                Ok(AmendReconcileOutcome::Retried)
                | Ok(AmendReconcileOutcome::Confirmed)
                | Ok(AmendReconcileOutcome::Rejected) => {
                    actions = actions.saturating_add(1);
                }
                Err(error) => {
                    if let Some(notice) = self.reconcile_failures.fail() {
                        warn!(
                            order = intent.id,
                            ?error,
                            attempts = notice.attempts,
                            elapsed_ms = notice.elapsed_ms,
                            suppressed = notice.suppressed,
                            "pending amend reconciliation failed"
                        );
                    }
                }
            }
        }
        actions
    }

    async fn submit(
        &mut self,
        target: &mut TargetClient,
        intent: OrderIntent,
    ) -> Result<(), DispatchError> {
        let request = MatchEngineRequest::Place {
            order: intent.engine_order,
            client_order_id: Some(engine_intent_key(intent.id)),
        };
        match target.write(&request).await {
            Ok(result) => {
                if result.response.error.is_some() || place_rejected(&result.response) {
                    // An application rejection never rests. Do not bind the
                    // assigned sequence: the ledger intent must stay rejected
                    // and release its hold, matching the inline BFF path.
                    log_engine_rejection(&intent, &result.response);
                    let _ = self
                        .ledger
                        .submit(&LedgerCommand::RejectOrder {
                            order_id: intent.id,
                        })
                        .await;
                    self.stats.rejected = self.stats.rejected.saturating_add(1);
                    return Ok(());
                }
                if let Some(sequence) = result.response.sequence {
                    let command = match terminal_without_fill(&result.response, sequence) {
                        Some(state) => LedgerCommand::BindAndFinish {
                            order_id: intent.id,
                            engine_id: target.target.engine_id,
                            engine_sequence: sequence,
                            state,
                        },
                        None => LedgerCommand::BindOrder {
                            order_id: intent.id,
                            engine_id: target.target.engine_id,
                            engine_sequence: sequence,
                        },
                    };
                    let _ = self.ledger.submit(&command).await;
                }
                self.stats.submitted = self.stats.submitted.saturating_add(1);
                Ok(())
            }
            Err(DispatchError::Definite(_)) => {
                let _ = self
                    .ledger
                    .submit(&LedgerCommand::RejectOrder {
                        order_id: intent.id,
                    })
                    .await;
                self.stats.rejected = self.stats.rejected.saturating_add(1);
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    async fn cancel(
        &mut self,
        target: &mut TargetClient,
        intent: OrderIntent,
    ) -> Result<(), DispatchError> {
        let mut order = intent.engine_order;
        order.sequence = intent.engine_sequence.unwrap_or(0);
        order.price = intent.price;
        let request = MatchEngineRequest::Cancel {
            client_request_id: Some(engine_cancel_key(&order, intent.id)),
            order,
        };
        match target.write(&request).await {
            Ok(result) if result.response.error.is_none() => {
                self.stats.cancelled = self.stats.cancelled.saturating_add(1);
                Ok(())
            }
            Ok(_) => Ok(()),
            Err(DispatchError::Definite(_)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    async fn amend(
        &mut self,
        target: &mut TargetClient,
        intent: OrderIntent,
    ) -> Result<(), DispatchError> {
        let Some(pending) = intent.pending_amend else {
            return Ok(());
        };
        let mut order = intent.engine_order;
        order.sequence = intent.engine_sequence.unwrap_or(0);
        order.price = intent.price;
        let request = MatchEngineRequest::Amend {
            order,
            price: Some(pending.new_price),
            volume: Some(pending.new_volume),
            client_request_id: Some(engine_amend_key(
                &order,
                intent.id,
                intent.open_volume(),
                Some(pending.new_price),
                Some(pending.new_volume),
            )),
        };
        match target.write(&request).await {
            Ok(result) => {
                if result.response.error.is_some() || amend_rejected(&result.response) {
                    log_engine_rejection(&intent, &result.response);
                    let _ = self
                        .ledger
                        .submit(&LedgerCommand::RejectAmend {
                            order_id: intent.id,
                        })
                        .await;
                    self.stats.rejected = self.stats.rejected.saturating_add(1);
                } else {
                    let _ = self
                        .ledger
                        .submit(&LedgerCommand::AckAmendDispatch {
                            order_id: intent.id,
                        })
                        .await;
                    self.stats.amended = self.stats.amended.saturating_add(1);
                }
                Ok(())
            }
            Err(DispatchError::Definite(_)) => {
                let _ = self
                    .ledger
                    .submit(&LedgerCommand::RejectAmend {
                        order_id: intent.id,
                    })
                    .await;
                self.stats.rejected = self.stats.rejected.saturating_add(1);
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    fn note_poll_success(&mut self) {
        self.poll_backoff.reset();
        if let Some(recovered) = self.poll_failures.succeed() {
            tracing::info!(
                attempts = recovered.attempts,
                elapsed_ms = recovered.elapsed_ms,
                suppressed = recovered.suppressed,
                "ledger dispatcher poll recovered"
            );
        }
    }

    pub async fn run_until<F>(&mut self, shutdown: F)
    where
        F: std::future::Future<Output = ()> + Send,
    {
        tokio::pin!(shutdown);
        let mut preview: Option<Vec<OutboxRecord>> = None;
        let mut wait_again = false;
        loop {
            if self.retention_due() {
                self.check_retention_once().await;
            }
            let result = if wait_again {
                wait_again = false;
                Ok(0)
            } else if let Some(records) = preview.take() {
                self.run_once_prefetched(records).await
            } else {
                tokio::select! {
                    () = &mut shutdown => break,
                    result = self.run_once() => result,
                }
            };
            match result {
                Ok(0) => {
                    self.note_poll_success();
                    let status = tokio::select! {
                        () = &mut shutdown => break,
                        status = self.wait_for_work_status() => status,
                    };
                    match status {
                        WaitForWorkStatus::Preview(records) => preview = Some(records),
                        WaitForWorkStatus::Timeout => {
                            let now = Instant::now();
                            if self.deferred.iter().any(|(at, _)| *at <= now) {
                                preview = Some(Vec::new());
                            } else {
                                wait_again = true;
                            }
                        }
                        WaitForWorkStatus::Unavailable => {
                            tokio::select! {
                                () = &mut shutdown => break,
                                _ = sleep(self.idle) => {}
                            }
                        }
                    }
                }
                Ok(_) => self.note_poll_success(),
                Err(error) => {
                    if let Some(notice) = self.poll_failures.fail() {
                        warn!(
                            ?error,
                            attempts = notice.attempts,
                            elapsed_ms = notice.elapsed_ms,
                            suppressed = notice.suppressed,
                            "ledger dispatcher poll failed; retrying with backoff"
                        );
                    }
                    let backoff = self.poll_backoff.next_delay();
                    tokio::select! {
                        () = &mut shutdown => break,
                        _ = sleep(backoff) => {}
                    }
                }
            }
        }
    }
}

enum WaitForWorkStatus {
    Preview(Vec<OutboxRecord>),
    Timeout,
    Unavailable,
}

#[derive(Debug)]
pub enum DispatchError {
    Definite(String),
    Unknown(String),
    Ledger(String),
    Config(String),
}

impl fmt::Display for DispatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Definite(message) => write!(f, "engine rejected: {message}"),
            Self::Unknown(message) => write!(f, "engine outcome unknown: {message}"),
            Self::Ledger(message) => write!(f, "ledger: {message}"),
            Self::Config(message) => write!(f, "dispatcher config: {message}"),
        }
    }
}

impl std::error::Error for DispatchError {}

fn ledger_error(error: ClientError) -> DispatchError {
    DispatchError::Ledger(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    use matchengine_raft::match_result::EventId;
    use matchengine_raft::match_result::MatchEvent;
    use matchengine_raft::order_book::Fixed;
    use matchengine_raft::order_book::OrderSide;
    use matchengine_raft::order_book::VolumeUnit;
    use matchengine_raft::store::MatchEngineResponse;

    fn amended_event(previous: u64, current: u64) -> MatchEvent {
        MatchEvent {
            event_id: EventId {
                log_index: 1,
                ordinal: 0,
            },
            kind: MatchEventKind::Amended,
            order_sequence: current,
            side: OrderSide::Buy,
            counterparty_sequence: None,
            previous_sequence: Some(previous),
            price: Fixed::from_units(1),
            volume: Fixed::from_units(1),
            quote_volume: Fixed::ZERO,
            volume_unit: VolumeUnit::Base,
            taker_fee_asset: None,
            maker_fee_asset: None,
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
            error: Default::default(),
            reason: None,
        }
    }

    fn result_with(events: Vec<MatchEvent>, sequence: u64) -> EngineWriteResult {
        EngineWriteResult {
            log_index: 1,
            response: MatchEngineResponse {
                sequence: Some(sequence),
                events: events.into(),
                ..Default::default()
            },
        }
    }

    fn rejected_event(sequence: u64) -> MatchEvent {
        let mut event = amended_event(sequence, sequence);
        event.kind = MatchEventKind::Rejected;
        event.previous_sequence = None;
        event
    }

    #[test]
    fn dispatcher_detects_application_rejections_without_response_error() {
        let rejected = result_with(vec![rejected_event(7)], 7);
        assert!(place_rejected(&rejected.response));
        assert!(amend_rejected(&rejected.response));

        // A place rejection is keyed by the assigned sequence; an amend
        // rejection is any rejected event in the amend response.
        let other_sequence = result_with(vec![rejected_event(8)], 7);
        assert!(!place_rejected(&other_sequence.response));
        assert!(amend_rejected(&other_sequence.response));

        let accepted = result_with(Vec::new(), 7);
        assert!(!place_rejected(&accepted.response));
        assert!(!amend_rejected(&accepted.response));
    }

    #[test]
    fn no_fill_terminal_events_bind_and_finish() {
        let mut cancelled = amended_event(7, 7);
        cancelled.kind = MatchEventKind::Cancelled;
        let result = result_with(vec![cancelled], 7);
        assert_eq!(
            Some(OrderState::Cancelled),
            terminal_without_fill(&result.response, 7)
        );
        assert_eq!(None, terminal_without_fill(&result.response, 8));

        let mut expired = amended_event(7, 7);
        expired.kind = MatchEventKind::Expired;
        let result = result_with(vec![expired], 7);
        assert_eq!(
            Some(OrderState::Expired),
            terminal_without_fill(&result.response, 7)
        );

        // A fill keeps the normal bind path so the ingestor can settle it.
        let mut filled = amended_event(7, 7);
        filled.kind = MatchEventKind::Fill;
        let result = result_with(vec![filled], 7);
        assert_eq!(None, terminal_without_fill(&result.response, 7));
    }

    #[test]
    fn amend_binding_uses_the_amended_event_identity() {
        // The amend request consumes its own sequence (2,860,290); a same-price
        // reduction keeps the resting order at 2,860,289.
        let same_price = result_with(vec![amended_event(2_860_289, 2_860_289)], 2_860_290);
        assert_eq!(
            Some(2_860_289),
            amended_sequence(&same_price.response, 2_860_289)
        );

        // A price change re-inserts the order under a new sequence.
        let moved = result_with(vec![amended_event(10, 11)], 11);
        assert_eq!(Some(11), amended_sequence(&moved.response, 10));
    }

    fn owner_order(sequence: u64, owner: u64, price: i128, volume: i128) -> Order {
        let mut order = Order::new(
            OrderSide::Buy,
            Fixed::from_units(price),
            Fixed::from_units(volume),
            0,
        );
        order.sequence = sequence;
        order.owner_id = Some(owner);
        order
    }

    fn owner_page(orders: Vec<Order>, has_more: bool, next_before: Option<u64>) -> OrderPage {
        OrderPage {
            total: orders.len() as u64,
            orders,
            has_more,
            next_before,
        }
    }

    fn pending_amend_intent() -> OrderIntent {
        let mut engine_order = Order::new(
            OrderSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(2),
            0,
        );
        engine_order.sequence = 10;
        engine_order.owner_id = Some(7);
        OrderIntent {
            id: 42,
            client_key: 41,
            user: 7,
            target: 1,
            side: crate::types::OrderSide::Buy,
            base_asset: 11,
            quote_asset: 12,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(2),
            filled_volume: Fixed::ZERO,
            placement_price: Fixed::from_units(100),
            placement_volume: Fixed::from_units(2),
            placement_hold_amount: Fixed::ZERO,
            hold_id: 43,
            hold_asset: 12,
            hold_amount: Fixed::ZERO,
            state: OrderState::Open,
            cancel_pending: false,
            engine_id: Some(1),
            engine_sequence: Some(10),
            pending_amend: Some(PendingAmend {
                new_price: Fixed::from_units(101),
                new_volume: Fixed::from_units(1),
                target_hold: Fixed::ZERO,
                previous_price: Fixed::from_units(100),
                previous_volume: Fixed::from_units(2),
                previous_hold: Fixed::ZERO,
                delta_hold: Fixed::ZERO,
                release_pending: Fixed::ZERO,
            }),
            engine_order,
            created_seq: 1,
            updated_seq: 2,
        }
    }

    #[derive(Default)]
    struct FakeOwnerPages {
        book: std::collections::VecDeque<OrderPage>,
        stops: std::collections::VecDeque<OrderPage>,
        requests: Vec<(bool, u64, u64, usize)>,
    }

    impl OwnerOrderPages for FakeOwnerPages {
        async fn owner_order_page(
            &mut self,
            owner: u64,
            before: u64,
            limit: usize,
            stops: bool,
        ) -> Result<OrderPage, DispatchError> {
            self.requests.push((stops, owner, before, limit));
            let page = if stops {
                self.stops.pop_front()
            } else {
                self.book.pop_front()
            };
            Ok(page.unwrap_or_else(|| owner_page(Vec::new(), false, None)))
        }
    }

    #[test]
    fn amend_match_accepts_old_or_pending_terms_only_for_the_owner() {
        let intent = pending_amend_intent();
        let pending = intent.pending_amend.unwrap();
        assert!(amend_order_matches(
            &intent,
            &pending,
            &owner_order(10, 7, 100, 2)
        ));
        assert!(amend_order_matches(
            &intent,
            &pending,
            &owner_order(11, 7, 101, 1)
        ));
        // Other owners, sides and terms are not candidates.
        assert!(!amend_order_matches(
            &intent,
            &pending,
            &owner_order(12, 8, 101, 1)
        ));
        let mut opposite = owner_order(13, 7, 101, 1);
        opposite.side = OrderSide::Sell;
        assert!(!amend_order_matches(&intent, &pending, &opposite));
        assert!(!amend_order_matches(
            &intent,
            &pending,
            &owner_order(14, 7, 105, 1)
        ));
        let mut ownerless = pending_amend_intent();
        ownerless.engine_order.owner_id = None;
        let mut no_owner_order = owner_order(15, 7, 100, 2);
        no_owner_order.owner_id = None;
        assert!(!amend_order_matches(&ownerless, &pending, &no_owner_order));
    }

    #[tokio::test]
    async fn owner_page_scan_walks_pages_and_owner_stops_to_a_unique_match() {
        let intent = pending_amend_intent();
        let pending = intent.pending_amend.unwrap();
        let predicate = |order: &Order| amend_order_matches(&intent, &pending, order);
        let mut fake = FakeOwnerPages {
            book: vec![
                owner_page(
                    vec![owner_order(9, 7, 105, 2), owner_order(8, 7, 104, 1)],
                    true,
                    Some(8),
                ),
                owner_page(vec![owner_order(4, 7, 106, 1)], false, Some(4)),
            ]
            .into(),
            stops: vec![owner_page(vec![owner_order(3, 7, 101, 1)], false, Some(3))].into(),
            ..FakeOwnerPages::default()
        };
        let mut matches = Vec::new();
        assert!(
            scan_owner_pages(&mut fake, 7, false, &predicate, &mut matches)
                .await
                .unwrap()
        );
        assert!(matches.is_empty());
        // The unique candidate lives in the parked-stop owner pages.
        assert!(
            scan_owner_pages(&mut fake, 7, true, &predicate, &mut matches)
                .await
                .unwrap()
        );
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].sequence, 3);
        let book_requests: Vec<_> = fake
            .requests
            .iter()
            .filter(|(stops, _, _, _)| !stops)
            .collect();
        assert_eq!(
            book_requests,
            vec![
                &(false, 7, u64::MAX, AMEND_LOOKUP_PAGE),
                &(false, 7, 8, AMEND_LOOKUP_PAGE),
            ]
        );
    }

    #[tokio::test]
    async fn owner_page_scan_reports_incomplete_and_ambiguous_walks() {
        let intent = pending_amend_intent();
        let pending = intent.pending_amend.unwrap();
        let predicate = |order: &Order| amend_order_matches(&intent, &pending, order);
        let mut ambiguous = FakeOwnerPages {
            book: vec![owner_page(
                vec![owner_order(10, 7, 100, 2), owner_order(11, 7, 101, 1)],
                false,
                None,
            )]
            .into(),
            ..FakeOwnerPages::default()
        };
        let mut matches = Vec::new();
        assert!(
            !scan_owner_pages(&mut ambiguous, 7, false, &predicate, &mut matches)
                .await
                .unwrap()
        );
        assert_eq!(matches.len(), 2);

        // A walk that never reaches the end within the page budget must not
        // accept a prefix as unique.
        let mut pages = std::collections::VecDeque::new();
        for page in 0..AMEND_LOOKUP_MAX_PAGES {
            pages.push_back(owner_page(
                vec![owner_order(1_000 - page as u64, 7, 105, 1)],
                true,
                Some(1_000 - page as u64 - 1),
            ));
        }
        let mut incomplete = FakeOwnerPages {
            book: pages,
            ..FakeOwnerPages::default()
        };
        let mut matches = Vec::new();
        assert!(
            !scan_owner_pages(&mut incomplete, 7, false, &predicate, &mut matches)
                .await
                .unwrap()
        );
        assert!(matches.is_empty());
        assert_eq!(incomplete.requests.len(), AMEND_LOOKUP_MAX_PAGES);

        // A server returning a non-advancing cursor is treated as incomplete
        // rather than looping forever.
        let mut stalled = FakeOwnerPages {
            book: vec![owner_page(Vec::new(), true, Some(u64::MAX))].into(),
            ..FakeOwnerPages::default()
        };
        let mut matches = Vec::new();
        assert!(
            !scan_owner_pages(&mut stalled, 7, false, &predicate, &mut matches)
                .await
                .unwrap()
        );
        assert_eq!(stalled.requests.len(), 1);
    }
}
