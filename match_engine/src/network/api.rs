use std::cmp::Ordering;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::collections::HashSet;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use actix_web::HttpResponse;
use actix_web::Responder;
use actix_web::get;
use actix_web::post;
use actix_web::web;
use actix_web::web::Data;
use matchengine_service::Hop;
use openraft::TryAsRef;
use openraft::async_runtime::WatchReceiver;
use openraft::errors::ClientWriteError;
use openraft::errors::ForwardToLeader;
use openraft::errors::Infallible;
use openraft::errors::LinearizableReadError;
use openraft::errors::decompose::DecomposeResult;
use openraft::raft::ClientWriteResponse;
use openraft::raft::linearizable_read::Linearizer;
use serde::Deserialize;
use serde::Serialize;
use web::Json;

use crate::MatchEngineTypeConfig;
use crate::StateMachineStore;
use crate::app::MatchEngineApp;
use crate::client::FollowerReadError;
use crate::client::FollowerReadErrorKind;
use crate::match_result::EventId;
use crate::match_result::MatchEvent;
use crate::network::read_policy::ReadPath;
use crate::order_book::Order;
use crate::store::LeaderRedirect;
use crate::store::MatchEngineRequest;
use crate::store::MatchEngineResponse;
use crate::store::state_machine::StateMachineStoreInner;

// Application API endpoints for interacting with the Raft state machine.
//
// Write operations go through the Raft consensus protocol to ensure
// consistency, while read operations can be either local (fast but possibly
// stale) or consistent (goes through leader check).

/// Default page size for `POST /events`.
pub const DEFAULT_EVENTS_PAGE: usize = 500;
/// Hard cap on one `/events` response.
pub const MAX_EVENTS_PAGE: usize = 1_000;
/// Hard cap on the `/events` long-poll wait.
pub const MAX_EVENTS_WAIT_MS: u64 = 1_000;
/// Maximum JSON body accepted by the application and management API.
///
/// Raft snapshot and append bodies use their own larger caps because they carry
/// state-machine data rather than a single order.
pub const MAX_REQUEST_BODY_BYTES: usize = 1024 * 1024;

/// Shared HTTP client for follower-to-leader linearizer requests.
///
/// The follower read path previously built a new client per read, which paid
/// connector and pool setup on every request. One process-wide client keeps
/// the leader connection warm without caching the linearizer itself (an older
/// linearizer could miss a write that completed before the read).
static FOLLOWER_HTTP: tokio::sync::OnceCell<reqwest::Client> = tokio::sync::OnceCell::const_new();
/// Maximum accepted `client_order_id` length in bytes.
pub const MAX_CLIENT_ORDER_ID_BYTES: usize = 128;
/// Maximum accepted `/read` key length in bytes.
pub const MAX_READ_KEY_BYTES: usize = 128;
/// Hard cap on one bounded order-book page or one book-side read.
pub const MAX_ORDER_READ_PAGE: usize = 200;
/// Maximum number of sub-requests in one `/write_batch` entry.
pub const MAX_BATCH_REQUESTS: usize = 128;

/// Refuses writes until the cluster has the configured minimum number of voters.
///
/// The binary sets `min_voters = 4` when WAL fsync is disabled, so a committed
/// entry is on at least three nodes and one node's unsynced tail loss leaves at
/// least two copies.
/// Set `MATCHENGINE_HTTP_WRITES=0` to make the gRPC application API the only
/// order-entry path. `ConfigureSymbol` stays available over HTTP so the
/// Kubernetes operator can provision a symbol before the order-system clients
/// migrate; every order mutation is refused. The default remains enabled for
/// tools, tests and the demo scripts.
fn ensure_http_writes_enabled(requests: &[MatchEngineRequest]) -> actix_web::Result<()> {
    if std::env::var("MATCHENGINE_HTTP_WRITES").as_deref() != Ok("0") {
        return Ok(());
    }
    if requests
        .iter()
        .all(|request| matches!(request, MatchEngineRequest::ConfigureSymbol { .. }))
    {
        return Ok(());
    }
    Err(actix_web::error::ErrorForbidden(
        "HTTP order writes are disabled; use the gRPC MatchEngineApi",
    ))
}

fn ensure_min_voters(app: &MatchEngineApp) -> actix_web::Result<()> {
    voters_ready(app).map_err(actix_web::error::ErrorServiceUnavailable)
}

/// Shared voter-floor check for the HTTP and gRPC application APIs.
pub(crate) fn voters_ready(app: &MatchEngineApp) -> Result<(), String> {
    if app.min_voters <= 1 {
        return Ok(());
    }
    let metrics = app.raft.metrics();
    let current = metrics.borrow_watched();
    let voters = current.membership_config.voter_ids().count();
    if voters < app.min_voters {
        return Err(format!(
            "cluster has {voters} voters; at least {} are required while WAL fsync is disabled",
            app.min_voters
        ));
    }
    Ok(())
}

/// Validates a client idempotency key before it can enter the Raft log.
///
/// Empty keys are rejected: omit the field to disable idempotency. Restricting
/// the character set keeps ids printable and prevents control characters from
/// leaking into logs or JSONL sinks.
fn validate_client_order_id(id: &str) -> Result<(), String> {
    if id.is_empty() {
        return Err(
            "client_order_id must not be empty; omit it to disable idempotency".to_string(),
        );
    }
    if id.len() > MAX_CLIENT_ORDER_ID_BYTES {
        return Err(format!(
            "client_order_id exceeds {MAX_CLIENT_ORDER_ID_BYTES} bytes"
        ));
    }
    if !id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':'))
    {
        return Err(
            "client_order_id may only contain ASCII letters, digits, '.', '_', '-' and ':'"
                .to_string(),
        );
    }
    Ok(())
}

/// Validates a `/read` key before it reaches the state machine.
pub(crate) fn validate_read_key(key: &str) -> Result<(), String> {
    if key.is_empty() {
        return Err("read key must not be empty".to_string());
    }
    if key.len() > MAX_READ_KEY_BYTES {
        return Err(format!("read key exceeds {MAX_READ_KEY_BYTES} bytes"));
    }
    if !key.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err("read key must contain only printable ASCII characters".to_string());
    }
    Ok(())
}

/// Validates an `/events` cursor request.
fn validate_events_request(req: &EventsRequest) -> Result<(), String> {
    if let Some(limit) = req.limit
        && !(1..=MAX_EVENTS_PAGE).contains(&limit)
    {
        return Err(format!(
            "events limit must be between 1 and {MAX_EVENTS_PAGE}"
        ));
    }
    if let Some(wait_ms) = req.wait_ms
        && wait_ms > MAX_EVENTS_WAIT_MS
    {
        return Err(format!(
            "events wait_ms must be at most {MAX_EVENTS_WAIT_MS}"
        ));
    }
    Ok(())
}

/// The idempotency key carried by a request, if any. All three mutating
/// request types share one namespace so a gateway retry cannot apply a
/// different operation under the same key.
fn request_key(request: &MatchEngineRequest) -> Option<&str> {
    match request {
        MatchEngineRequest::Place {
            client_order_id: Some(id),
            ..
        }
        | MatchEngineRequest::Cancel {
            client_request_id: Some(id),
            ..
        }
        | MatchEngineRequest::Amend {
            client_request_id: Some(id),
            ..
        } => Some(id.as_str()),
        _ => None,
    }
}

/// Validates one request, including a one-level batch.
pub(crate) fn validate_request(request: &MatchEngineRequest) -> Result<(), String> {
    match request {
        MatchEngineRequest::Batch { requests } => validate_batch(requests),
        _ => request_key(request).map_or(Ok(()), validate_client_order_id),
    }
}

/// Validates a batch before it can enter the Raft log.
fn validate_batch(requests: &[MatchEngineRequest]) -> Result<(), String> {
    if requests.is_empty() {
        return Err("batch must contain at least one request".to_string());
    }
    if requests.len() > MAX_BATCH_REQUESTS {
        return Err(format!("batch exceeds {MAX_BATCH_REQUESTS} requests"));
    }

    let mut ids = HashSet::new();
    for request in requests {
        if matches!(request, MatchEngineRequest::Batch { .. }) {
            return Err("nested batches are not supported".to_string());
        }
        validate_request(request)?;
        if let Some(id) = request_key(request)
            && !ids.insert(id)
        {
            return Err(format!("duplicate client_order_id in batch: {id}"));
        }
    }
    Ok(())
}

/// Order units charged to write admission for one request.
///
/// One single-order request costs one unit; a batch costs its order count so
/// a burst of 128-order batches cannot multiply queueing by 128 while each
/// request still consumes one request slot.
pub(crate) fn request_admission_orders(request: &MatchEngineRequest) -> usize {
    match request {
        MatchEngineRequest::Batch { requests } => requests.len().max(1),
        _ => 1,
    }
}

/// Rejects an order addressed to a symbol this process does not trade.
///
/// The state machine remains authoritative and still rejects a wrong symbol
/// for entries that bypass this edge (for example a replayed log). Running the
/// same check before the Raft proposal makes a misrouted order cost no log
/// entry, sequence or `rejected` event.
fn validate_request_symbol(request: &MatchEngineRequest, configured: u32) -> Result<(), String> {
    match request {
        MatchEngineRequest::Place { order, .. }
        | MatchEngineRequest::Cancel { order, .. }
        | MatchEngineRequest::Amend { order, .. } => validate_order_symbol(order, configured),
        MatchEngineRequest::Batch { requests } => {
            for (index, request) in requests.iter().enumerate() {
                if matches!(request, MatchEngineRequest::ConfigureSymbol { .. }) {
                    // A configuration request can change the symbol for the
                    // rest of the batch. Leave those requests to the state
                    // machine, which is authoritative about whether the
                    // configuration is allowed and what it applies to.
                    break;
                }
                validate_request_symbol(request, configured)
                    .map_err(|error| format!("batch request {index}: {error}"))?;
            }
            Ok(())
        }
        MatchEngineRequest::PurgeExpired { .. } | MatchEngineRequest::ConfigureSymbol { .. } => {
            Ok(())
        }
    }
}

/// Checks one order's `symbol_id` against the configured symbol.
fn validate_order_symbol(order: &Order, configured: u32) -> Result<(), String> {
    if order.symbol_id != configured {
        return Err(format!(
            "order symbol_id {} does not match the configured symbol {configured}",
            order.symbol_id
        ));
    }
    Ok(())
}

/// Applies the symbol guard on the leader, before the Raft proposal.
///
/// Followers skip the check so their `/write` response still carries the
/// forwardable Raft error; the leader that receives the forwarded request
/// performs the guard. A stale leader view cannot make the state machine
/// accept a wrong symbol: apply re-checks it. The configured id is read from a
/// node-local atomic mirror updated under the state-machine lock, so the hot
/// write path does not take that lock a second time.
pub(crate) fn guard_request_symbol(
    app: &MatchEngineApp,
    request: &MatchEngineRequest,
) -> Result<(), String> {
    if app.raft.metrics().borrow_watched().current_leader != Some(app.id) {
        return Ok(());
    }
    let configured = app.state_machine_store.configured_symbol_id();
    validate_request_symbol(request, configured)
}

/// Cursor request for `POST /events`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EventsRequest {
    /// Return events strictly after this id. Omit to start at the oldest
    /// retained event.
    #[serde(default)]
    pub after: Option<EventId>,
    /// Page size; must be between 1 and [`MAX_EVENTS_PAGE`].
    #[serde(default)]
    pub limit: Option<usize>,
    /// If the cursor is at the tail, wait up to this many milliseconds for new
    /// events before returning an empty page. Must be at most
    /// [`MAX_EVENTS_WAIT_MS`]; 0 (the default) returns immediately.
    #[serde(default)]
    pub wait_ms: Option<u64>,
}

/// One page of the replicated match-event log.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventsResponse {
    pub events: Vec<MatchEvent>,
    pub next_after: Option<EventId>,
    pub oldest_event_id: Option<EventId>,
    pub last_event_id: Option<EventId>,
    pub has_more: bool,
}

/// Retention and position counters for the event log.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventsStatus {
    pub oldest_event_id: Option<EventId>,
    pub last_event_id: Option<EventId>,
    pub retained_events: usize,
    pub evictions_total: u64,
    pub retention_limit: usize,
    pub submission_retention_limit: usize,
    pub submission_evictions_total: u64,
}

/// Writes data to the Raft state machine.
///
/// This endpoint submits a write request to the Raft cluster. The request
/// will be replicated to a majority of nodes and applied to the state
/// machine before a response is returned. This ensures strong consistency.
///
/// The request can be:
/// - `Place`: Submit an order (GTC/IOC/FOK/GTD/Day, post-only, iceberg or stop)
/// - `Cancel`: Remove a resting order or cancel a parked stop
/// - `Amend`: Change the price and/or open volume of a resting limit order
/// - `PurgeExpired`: Evict GTD/Day orders whose deadline has passed (the
///   timestamps travel in the request, so the state machine stays deterministic)
/// - `ConfigureSymbol`: Add or update a symbol's accepted price/quantity precision
///
/// A `Place`, `Cancel` or `Amend` whose `symbol_id` does not match this
/// node's configured symbol is rejected with `400` before the Raft proposal.
///
/// # Returns
///
/// The result of applying the request, or an error if the node is not
/// the leader or the write fails.
/// Builds the typed 503 body for a write that must be retried at the leader.
///
/// Both `ForwardToLeader` and `LogEntryDiscarded` carry the latest known leader;
/// the latter additionally requires application-level dedupe, which is why
/// Cancel/Amend need request keys before a gateway can retry blindly.
fn write_redirect(
    app: &MatchEngineApp,
    error: &ClientWriteError<MatchEngineTypeConfig>,
) -> Option<LeaderRedirect> {
    let forward: &ForwardToLeader<MatchEngineTypeConfig> = error.try_as_ref()?;
    let leader_id = forward.leader_id;
    let leader_addr = forward
        .leader_node
        .as_ref()
        .map(|node| node.addr.clone())
        .or_else(|| {
            let id = leader_id?;
            let receiver = app.raft.metrics();
            let metrics = receiver.borrow_watched();
            metrics
                .membership_config
                .membership()
                .get_node(&id)
                .map(|node| node.addr.clone())
        });
    Some(LeaderRedirect {
        error: "not_leader".to_string(),
        leader_id,
        leader_addr,
        reason: format!("{:?}", forward.reason),
    })
}

#[post("/write")]
pub async fn write(
    app: Data<MatchEngineApp>,
    req: Json<MatchEngineRequest>,
) -> actix_web::Result<HttpResponse> {
    let started = std::time::Instant::now();
    ensure_min_voters(&app)?;
    let mut request = req.into_inner();
    ensure_http_writes_enabled(std::slice::from_ref(&request))?;
    validate_request(&request).map_err(actix_web::error::ErrorBadRequest)?;
    let Some(_admission) = app
        .admission
        .try_enter_orders(request_admission_orders(&request))
    else {
        return Err(actix_web::error::ErrorTooManyRequests(format!(
            "write admission limit reached ({} concurrent requests, {} in-flight orders); retry later",
            app.admission.limit(),
            app.admission.order_limit()
        )));
    };
    guard_request_symbol(&app, &request).map_err(actix_web::error::ErrorBadRequest)?;
    stamp_intake_time(&mut request);
    app.latency.record(Hop::HttpEdge, started.elapsed());
    let raft_started = std::time::Instant::now();
    let write_result = app.raft.client_write(request).await.decompose();
    app.latency
        .record(Hop::RaftClientWrite, raft_started.elapsed());
    let egress_started = std::time::Instant::now();
    let response = match write_result {
        Ok(Ok(response)) => {
            HttpResponse::Ok().json(Ok::<_, ClientWriteError<MatchEngineTypeConfig>>(response))
        }
        Ok(Err(error)) => match write_redirect(&app, &error) {
            Some(redirect) => HttpResponse::ServiceUnavailable().json(redirect),
            None => {
                HttpResponse::Ok().json(Err::<ClientWriteResponse<MatchEngineTypeConfig>, _>(error))
            }
        },
        Err(error) => {
            tracing::error!(%error, "client write failed");
            app.latency.record(Hop::HttpTotal, started.elapsed());
            return Err(actix_web::error::ErrorInternalServerError(
                error.to_string(),
            ));
        }
    };
    app.latency
        .record(Hop::HttpEgress, egress_started.elapsed());
    app.latency.record(Hop::HttpTotal, started.elapsed());
    Ok(response)
}

/// Writes multiple requests in one Raft entry.
///
/// The body is a JSON array of ordinary requests. They execute in order in one
/// `apply` call, so one WAL append/fsync covers the whole batch. Each item gets
/// its own sequence and response under `data.batch`; all events share the
/// entry's log index.
///
/// A batch is rejected with `400` before the Raft proposal when an order in it
/// names a different symbol. Requests after a `ConfigureSymbol` in the same
/// batch are left to the state machine, since that request may change the
/// accepted symbol.
#[post("/write_batch")]
pub async fn write_batch(
    app: Data<MatchEngineApp>,
    req: Json<Vec<MatchEngineRequest>>,
) -> actix_web::Result<HttpResponse> {
    let started = std::time::Instant::now();
    ensure_min_voters(&app)?;
    let requests = req.into_inner();
    ensure_http_writes_enabled(&requests)?;
    validate_batch(&requests).map_err(actix_web::error::ErrorBadRequest)?;
    let order_units = requests.len().max(1);
    let mut request = MatchEngineRequest::Batch { requests };
    let Some(_admission) = app.admission.try_enter_orders(order_units) else {
        return Err(actix_web::error::ErrorTooManyRequests(format!(
            "write-batch admission limit reached ({} concurrent requests, {} in-flight orders); retry later",
            app.admission.limit(),
            app.admission.order_limit()
        )));
    };
    guard_request_symbol(&app, &request).map_err(actix_web::error::ErrorBadRequest)?;
    stamp_intake_time(&mut request);
    app.latency.record(Hop::HttpEdge, started.elapsed());
    let raft_started = std::time::Instant::now();
    let write_result = app.raft.client_write(request).await.decompose();
    app.latency
        .record(Hop::RaftClientWrite, raft_started.elapsed());
    let egress_started = std::time::Instant::now();
    let response = match write_result {
        Ok(Ok(response)) => {
            HttpResponse::Ok().json(Ok::<_, ClientWriteError<MatchEngineTypeConfig>>(response))
        }
        Ok(Err(error)) => match write_redirect(&app, &error) {
            Some(redirect) => HttpResponse::ServiceUnavailable().json(redirect),
            None => {
                HttpResponse::Ok().json(Err::<ClientWriteResponse<MatchEngineTypeConfig>, _>(error))
            }
        },
        Err(error) => {
            tracing::error!(%error, "client batch write failed");
            app.latency.record(Hop::HttpTotal, started.elapsed());
            return Err(actix_web::error::ErrorInternalServerError(
                error.to_string(),
            ));
        }
    };
    app.latency
        .record(Hop::HttpEgress, egress_started.elapsed());
    app.latency.record(Hop::HttpTotal, started.elapsed());
    Ok(response)
}

/// Stamps the request with the receiving leader's clock.
///
/// The timestamp travels through the log, so `apply` never reads a clock; it is
/// what GTD validation and every market-data record use. Client-supplied values
/// are overwritten so there is a single time source.
pub(crate) fn stamp_intake_time(request: &mut MatchEngineRequest) {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default();

    stamp_request_at(request, now_ms);
}

fn stamp_request_at(request: &mut MatchEngineRequest, now_ms: u64) {
    match request {
        MatchEngineRequest::Place { order, .. }
        | MatchEngineRequest::Cancel { order, .. }
        | MatchEngineRequest::Amend { order, .. } => order.timestamp = now_ms,
        MatchEngineRequest::Batch { requests } => {
            for request in requests {
                stamp_request_at(request, now_ms);
            }
        }
        MatchEngineRequest::PurgeExpired { .. } | MatchEngineRequest::ConfigureSymbol { .. } => {}
    }
}

/// Reads data from the local state machine (non-consistent read).
///
/// This endpoint reads directly from the local node's state machine
/// without checking if the node is still the leader. This is fast but
/// may return stale data if the node has been partitioned or a new
/// leader has been elected.
///
/// Supported keys:
/// - `orderbook_orders` / `orderbook_stops`: Legacy full JSON arrays
/// - `orderbook_orders_page:<before>:<limit>`: Newest-first bounded page
///   (`limit` is capped at [`MAX_ORDER_READ_PAGE`])
/// - `orderbook_orders_by_owner:<owner>:<before>:<limit>`: Same page filtered by owner
/// - `orderbook_stops_page:<before>:<limit>` / `orderbook_stops_by_owner:<owner>:<before>:<limit>`
/// - `orderbook_bids:<limit>` / `orderbook_asks:<limit>`: Best-price-first side rows
/// - `orderbook_order:<sequence>`: One resting or parked order, or `null`
/// - `orderbook_counts`: `{bids, asks, stops}` without cloning the book
/// - `orderbook_last_trade_price`: Returns the last trade price (`null` before the first trade)
/// - `orderbook_depth`: Aggregated visible depth for the top 10 levels per side;
///   `orderbook_depth:N` selects another level count (capped at 200)
/// - `orderbook_spread`: Returns the best ask minus the best bid (`null` if either side is empty)
/// - `orderbook_sequence`: Returns the current sequence number
/// - `orderbook_sequance`: Accepted as a legacy spelling of the above
/// - `state_hash` / `state_digest`: Canonical state hash and durable counts for backup drills
/// - `marketdata_status`: Market-data feed counters and gate state (`{}` when the feed is off)
/// - `symbol_config`: This process/cluster's replicated symbol and precision configuration
/// - `symbol_id`: The one symbol this process/cluster trades
///
/// Any other key returns an empty string.
///
/// # Returns
///
/// The requested value, or an empty string if the key is not known.
#[post("/read")]
pub async fn read(
    app: Data<MatchEngineApp>,
    req: Json<String>,
) -> actix_web::Result<impl Responder> {
    let key = req.into_inner();
    validate_read_key(&key).map_err(actix_web::error::ErrorBadRequest)?;
    let value = {
        let inner = app.state_machine_store.inner().lock().await;
        read_state_owned(&inner, &key)
    };
    let res: Result<String, Infallible> = Ok(value.into_json());
    Ok(Json(res))
}

/// Performs a linearizable read from the Raft state machine.
///
/// This endpoint ensures linearizable consistency by:
/// 1. Getting a read linearizer from the Raft system
/// 2. Waiting for the state machine to catch up to the read log index
/// 3. Reading from the local state machine
///
/// This provides strong consistency guarantees but may be slower than
/// a local read.
#[post("/linearizable_read")]
pub async fn linearizable_read(
    app: Data<MatchEngineApp>,
    req: Json<String>,
) -> actix_web::Result<impl Responder> {
    let key = req.into_inner();
    validate_read_key(&key).map_err(actix_web::error::ErrorBadRequest)?;
    let ret = match app
        .read_policy
        .linearizer(&app.raft, ReadPath::LinearizableRead)
        .await
    {
        Ok(ret) => ret,
        Err(error) => {
            tracing::error!(%error, "linearizable read setup failed");
            return Err(actix_web::error::ErrorInternalServerError(
                error.to_string(),
            ));
        }
    };

    match ret {
        Ok(linearizer) => {
            if let Err(error) = linearizer.await_ready(&app.raft).await {
                tracing::error!(%error, "linearizable read wait failed");
                return Err(actix_web::error::ErrorInternalServerError(
                    error.to_string(),
                ));
            }

            let value = {
                let inner = app.state_machine_store.inner().lock().await;
                read_state_owned(&inner, &key)
            };

            let res: Result<String, LinearizableReadError<MatchEngineTypeConfig>> =
                Ok(value.into_json());
            Ok(Json(res))
        }
        Err(e) => {
            let res: Result<String, LinearizableReadError<MatchEngineTypeConfig>> = Err(e);
            Ok(Json(res))
        }
    }
}

/// Reads a page of the replicated match-event log.
///
/// The read is linearizable (leader-only) so clearing sees committed events;
/// consumers resume from `next_after` and dedupe on `event_id`. When the cursor
/// is at the tail and `wait_ms` is set, the handler waits up to that long for
/// the next event instead of returning an empty page immediately.
#[post("/events")]
pub async fn events(
    app: Data<MatchEngineApp>,
    req: Json<EventsRequest>,
) -> actix_web::Result<impl Responder> {
    validate_events_request(&req).map_err(actix_web::error::ErrorBadRequest)?;
    let wait_ms = req.wait_ms.unwrap_or(0);
    // Long-polls hold a watch, not a Raft/apply slot. Bound them separately so
    // an idle clearing fleet cannot create unbounded parked requests; a normal
    // page (wait_ms = 0) never takes this slot.
    let _wait_guard = if wait_ms > 0 {
        Some(app.event_wait_admission.try_enter().ok_or_else(|| {
            actix_web::error::ErrorTooManyRequests(
                "too many concurrent /events long-polls; retry or use wait_ms=0",
            )
        })?)
    } else {
        None
    };
    let ret = match app
        .read_policy
        .linearizer(&app.raft, ReadPath::Events)
        .await
    {
        Ok(ret) => ret,
        Err(error) => {
            tracing::error!(%error, "event read setup failed");
            return Err(actix_web::error::ErrorInternalServerError(
                error.to_string(),
            ));
        }
    };

    let linearizer = match ret {
        Ok(linearizer) => linearizer,
        Err(error) => {
            let res: Result<EventsResponse, LinearizableReadError<MatchEngineTypeConfig>> =
                Err(error);
            return Ok(Json(res));
        }
    };

    if let Err(error) = linearizer.await_ready(&app.raft).await {
        tracing::error!(%error, "event read wait failed");
        return Err(actix_web::error::ErrorInternalServerError(
            error.to_string(),
        ));
    }

    let limit = req
        .limit
        .unwrap_or(DEFAULT_EVENTS_PAGE)
        .clamp(1, MAX_EVENTS_PAGE);
    let response = read_events_page(&app.state_machine_store, req.after, limit, wait_ms).await;
    let res: Result<EventsResponse, LinearizableReadError<MatchEngineTypeConfig>> = Ok(response);
    Ok(Json(res))
}

/// Reads one event page, waiting for new events at the tail when requested.
///
/// The caller establishes the linearizable anchor once; this helper only reads
/// locally applied (hence committed) events, so a wait needs no additional
/// quorum round-trip. A `watch` channel wakes waiters when the retained window
/// advances, and the deadline bounds an idle wait.
pub(crate) async fn read_events_page(
    store: &StateMachineStore,
    after: Option<EventId>,
    limit: usize,
    wait_ms: u64,
) -> EventsResponse {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(wait_ms);
    let mut changed = store.subscribe_events();
    loop {
        // Mark the current watermark seen before reading the state, so an
        // append between the read and the wait below cannot be lost.
        let _ = changed.borrow_and_update();
        let page = {
            let inner = store.inner().lock().await;
            let (page_events, next_after, has_more) = inner.events_since(after, limit);
            EventsResponse {
                events: page_events,
                next_after,
                oldest_event_id: inner.oldest_event_id(),
                last_event_id: inner.last_event_id(),
                has_more,
            }
        };
        if !page.events.is_empty() || wait_ms == 0 || tokio::time::Instant::now() >= deadline {
            return page;
        }
        if changed.has_changed().unwrap_or(false) {
            continue;
        }
        tokio::select! {
            _ = changed.changed() => {}
            _ = tokio::time::sleep_until(deadline) => {}
        }
    }
}

/// Reports the long-poll admission counters.
#[get("/events/admission")]
pub async fn events_admission(app: Data<MatchEngineApp>) -> actix_web::Result<impl Responder> {
    Ok(Json(app.event_wait_admission.status()))
}

/// Reports the retained event window and eviction counters.
#[get("/events/status")]
pub async fn events_status(app: Data<MatchEngineApp>) -> actix_web::Result<impl Responder> {
    let inner = app.state_machine_store.inner().lock().await;
    let status = EventsStatus {
        oldest_event_id: inner.oldest_event_id(),
        last_event_id: inner.last_event_id(),
        retained_events: inner.retained_event_count(),
        evictions_total: inner.events_evicted(),
        retention_limit: inner.event_retention_limit(),
        submission_retention_limit: inner.submission_retention_limit(),
        submission_evictions_total: inner.submissions_evicted(),
    };
    let res: Result<EventsStatus, Infallible> = Ok(status);
    Ok(Json(res))
}

/// Perform a linearizable read on a follower by obtaining a linearizer from the leader
///
/// This demonstrates how to distribute read load across followers while maintaining
/// linearizability guarantees:
/// 1. Get current leader from local metrics
/// 2. Fetch a fresh linearizer from the leader via HTTP (one shared client; no follower-side cache)
/// 3. Wait for local state machine to catch up to the linearizer's read boundary
/// 4. Read from local state machine
///
/// The linearizer is deliberately not cached on the follower: one obtained before a
/// completed write could make the read return older state. The shared client only
/// amortizes connector/pool setup, not the per-read leader hop.
#[post("/follower_read")]
pub async fn follower_read(
    app: Data<MatchEngineApp>,
    req: Json<String>,
) -> actix_web::Result<impl Responder> {
    let key = req.into_inner();
    validate_read_key(&key).map_err(actix_web::error::ErrorBadRequest)?;
    // 1. Get current leader
    let leader_id = match app.raft.current_leader().await {
        Some(id) => id,
        None => {
            return Ok(Json(Err(FollowerReadError::new(
                FollowerReadErrorKind::NoLeader,
                "no leader available",
            ))));
        }
    };

    // 2. Get leader's address from membership config
    let metrics = app.raft.metrics().borrow_watched().clone();
    let leader_node = match metrics.membership_config.membership().get_node(&leader_id) {
        Some(node) => node,
        None => {
            return Ok(Json(Err(FollowerReadError::new(
                FollowerReadErrorKind::LeaderNotInMembership,
                format!("leader node {leader_id} not found in membership"),
            ))));
        }
    };
    let leader_addr = &leader_node.addr;

    // 3. Get linearizer from leader via HTTP
    let client = FOLLOWER_HTTP
        .get_or_init(|| async {
            reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                // Keep the leader connection warm for bursts, but release idle sockets so
                // node/test shutdown is not held open by a process-wide client.
                .pool_idle_timeout(Duration::from_secs(1))
                .build()
                .expect("follower HTTP client configuration is valid")
        })
        .await;
    let url = format!("http://{}/get_linearizer", leader_addr);

    let response = match client.post(&url).send().await {
        Ok(resp) => resp,
        Err(e) => {
            return Ok(Json(Err(FollowerReadError::new(
                FollowerReadErrorKind::LeaderUnreachable,
                format!("failed to contact leader: {e}"),
            ))));
        }
    };

    let linearizer_data_result: Result<
        crate::network::management::LinearizerData,
        LinearizableReadError<MatchEngineTypeConfig>,
    > = match response.json().await {
        Ok(result) => result,
        Err(e) => {
            return Ok(Json(Err(FollowerReadError::new(
                FollowerReadErrorKind::LeaderRejected,
                format!("failed to parse linearizer data: {e}"),
            ))));
        }
    };

    let linearizer_data = match linearizer_data_result {
        Ok(data) => data,
        Err(e) => {
            return Ok(Json(Err(FollowerReadError::new(
                FollowerReadErrorKind::LeaderRejected,
                format!("leader returned error: {e:?}"),
            ))));
        }
    };

    // Reconstruct linearizer from the data
    let linearizer = Linearizer::new(
        linearizer_data.node_id,
        linearizer_data.noop_log_id,
        linearizer_data.committed,
        linearizer_data.applied,
    );

    // 4. Wait for local state machine to catch up
    if let Err(e) = linearizer.await_ready(&app.raft).await {
        return Ok(Json(Err(FollowerReadError::new(
            FollowerReadErrorKind::StateMachine,
            format!("failed to wait for state machine: {e:?}"),
        ))));
    }

    // 5. Read from local state machine
    let value = {
        let inner = app.state_machine_store.inner().lock().await;
        read_state_owned(&inner, &key)
    };

    Ok(Json(Ok(value.into_json())))
}

/// One bounded order-book page. `next_before` is the exclusive upper bound
/// for the next page and `total` is the number of matching orders in the book.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderPage {
    pub orders: Vec<Order>,
    pub next_before: Option<u64>,
    pub has_more: bool,
    pub total: u64,
}

/// Counts for the book headers without cloning any order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderCounts {
    pub bids: u64,
    pub asks: u64,
    pub stops: u64,
}

#[derive(Debug, Clone, Copy)]
struct PageCandidate(Order);

impl PartialEq for PageCandidate {
    fn eq(&self, other: &Self) -> bool {
        self.0.sequence == other.0.sequence
    }
}

impl Eq for PageCandidate {}

impl PartialOrd for PageCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for PageCandidate {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.sequence.cmp(&other.0.sequence)
    }
}

/// Newest-first bounded page over resting orders. The heap retains only the
/// requested page size, so allocation is independent of the book size.
fn order_page<C>(
    inner: &StateMachineStoreInner<C>,
    owner: Option<u64>,
    before: u64,
    limit: usize,
) -> OrderPage
where
    C: openraft::RaftTypeConfig<D = MatchEngineRequest, R = MatchEngineResponse>,
{
    let limit = limit.clamp(1, MAX_ORDER_READ_PAGE);
    let mut page: BinaryHeap<Reverse<PageCandidate>> = BinaryHeap::with_capacity(limit);
    let mut total = 0u64;
    for order in inner
        .orderbook
        .bids
        .values()
        .chain(inner.orderbook.asks.values())
    {
        if order.sequence >= before || owner.is_some_and(|owner| order.owner_id != Some(owner)) {
            continue;
        }
        total += 1;
        let candidate = Reverse(PageCandidate(*order));
        if page.len() < limit {
            page.push(candidate);
        } else if page
            .peek()
            .is_some_and(|current| candidate.0.0.sequence > current.0.0.sequence)
        {
            page.pop();
            page.push(candidate);
        }
    }
    let mut orders: Vec<Order> = page.into_iter().map(|candidate| candidate.0.0).collect();
    orders.sort_by_key(|order| Reverse(order.sequence));
    let next_before = orders.last().map(|order| order.sequence);
    OrderPage {
        has_more: total > orders.len() as u64,
        total,
        next_before,
        orders,
    }
}

/// Newest-first bounded page over parked stops.
fn stop_page<C>(
    inner: &StateMachineStoreInner<C>,
    owner: Option<u64>,
    before: u64,
    limit: usize,
) -> OrderPage
where
    C: openraft::RaftTypeConfig<D = MatchEngineRequest, R = MatchEngineResponse>,
{
    let limit = limit.clamp(1, MAX_ORDER_READ_PAGE);
    let mut orders = Vec::with_capacity(limit);
    let mut total = 0u64;
    for order in inner
        .orderbook
        .stops
        .range(..before)
        .rev()
        .map(|(_, order)| order)
    {
        if owner.is_some_and(|owner| order.owner_id != Some(owner)) {
            continue;
        }
        total += 1;
        if orders.len() < limit {
            orders.push(*order);
        }
    }
    let next_before = orders.last().map(|order| order.sequence);
    OrderPage {
        has_more: total > orders.len() as u64,
        total,
        next_before,
        orders,
    }
}

fn side_orders<C>(
    inner: &StateMachineStoreInner<C>,
    side: crate::order_book::OrderSide,
    limit: usize,
) -> Vec<Order>
where
    C: openraft::RaftTypeConfig<D = MatchEngineRequest, R = MatchEngineResponse>,
{
    let limit = limit.clamp(1, MAX_ORDER_READ_PAGE);
    match side {
        crate::order_book::OrderSide::Buy => {
            inner.orderbook.bids.values().take(limit).copied().collect()
        }
        crate::order_book::OrderSide::Sell => {
            inner.orderbook.asks.values().take(limit).copied().collect()
        }
    }
}

fn find_order<C>(inner: &StateMachineStoreInner<C>, sequence: u64) -> Option<Order>
where
    C: openraft::RaftTypeConfig<D = MatchEngineRequest, R = MatchEngineResponse>,
{
    inner.orderbook.stops.get(&sequence).copied().or_else(|| {
        inner
            .orderbook
            .bids
            .values()
            .chain(inner.orderbook.asks.values())
            .find(|order| order.sequence == sequence)
            .copied()
    })
}

fn order_counts<C>(inner: &StateMachineStoreInner<C>) -> OrderCounts
where
    C: openraft::RaftTypeConfig<D = MatchEngineRequest, R = MatchEngineResponse>,
{
    OrderCounts {
        bids: inner.orderbook.bids.len() as u64,
        asks: inner.orderbook.asks.len() as u64,
        stops: inner.orderbook.stops.len() as u64,
    }
}

/// An owned read result, so JSON serialization can happen after the
/// state-machine lock is released.
pub(crate) enum ReadState {
    Orders(Vec<Order>),
    Page(OrderPage),
    Text(String),
}

impl ReadState {
    pub(crate) fn into_json(self) -> String {
        match self {
            ReadState::Orders(orders) => serde_json::to_string(&orders).unwrap_or_default(),
            ReadState::Page(page) => serde_json::to_string(&page).unwrap_or_default(),
            ReadState::Text(text) => text,
        }
    }
}

/// Resolves a `/read` key against the state machine.
///
/// The state machine holds an order book, so reads are named views of it rather
/// than lookups in a key-value map. Unknown keys return an empty string, which
/// keeps the endpoint total. Large views are cloned here and serialized by the
/// caller after the guard is dropped; small scalar views are already strings.
pub(crate) fn read_state_owned<C>(inner: &StateMachineStoreInner<C>, key: &str) -> ReadState
where
    C: openraft::RaftTypeConfig<D = MatchEngineRequest, R = MatchEngineResponse>,
{
    match key {
        "orderbook_orders" => ReadState::Orders(inner.orders()),
        "state_hash" | "state_digest" => ReadState::Text(
            serde_json::to_string(&crate::store::backup::engine_state_digest(
                &inner.to_content(),
            ))
            .unwrap_or_default(),
        ),
        "orderbook_stops" => ReadState::Orders(inner.orderbook.stops.values().copied().collect()),
        "orderbook_counts" => {
            ReadState::Text(serde_json::to_string(&order_counts(inner)).unwrap_or_default())
        }
        _ if key.starts_with("orderbook_orders_page:") => {
            let mut parts = key
                .strip_prefix("orderbook_orders_page:")
                .unwrap_or_default()
                .split(':');
            let before = parts
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(u64::MAX);
            let limit = parts
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(MAX_ORDER_READ_PAGE);
            ReadState::Page(order_page(inner, None, before, limit))
        }
        _ if key.starts_with("orderbook_orders_by_owner:") => {
            let mut parts = key
                .strip_prefix("orderbook_orders_by_owner:")
                .unwrap_or_default()
                .split(':');
            let owner = parts
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            let before = parts
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(u64::MAX);
            let limit = parts
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(MAX_ORDER_READ_PAGE);
            ReadState::Page(order_page(inner, Some(owner), before, limit))
        }
        _ if key.starts_with("orderbook_stops_page:") => {
            let mut parts = key
                .strip_prefix("orderbook_stops_page:")
                .unwrap_or_default()
                .split(':');
            let before = parts
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(u64::MAX);
            let limit = parts
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(MAX_ORDER_READ_PAGE);
            ReadState::Page(stop_page(inner, None, before, limit))
        }
        _ if key.starts_with("orderbook_stops_by_owner:") => {
            let mut parts = key
                .strip_prefix("orderbook_stops_by_owner:")
                .unwrap_or_default()
                .split(':');
            let owner = parts
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            let before = parts
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(u64::MAX);
            let limit = parts
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(MAX_ORDER_READ_PAGE);
            ReadState::Page(stop_page(inner, Some(owner), before, limit))
        }
        _ if key.starts_with("orderbook_bids:") => {
            let limit = key
                .strip_prefix("orderbook_bids:")
                .and_then(|value| value.parse().ok())
                .unwrap_or(MAX_ORDER_READ_PAGE);
            ReadState::Orders(side_orders(inner, crate::order_book::OrderSide::Buy, limit))
        }
        _ if key.starts_with("orderbook_asks:") => {
            let limit = key
                .strip_prefix("orderbook_asks:")
                .and_then(|value| value.parse().ok())
                .unwrap_or(MAX_ORDER_READ_PAGE);
            ReadState::Orders(side_orders(
                inner,
                crate::order_book::OrderSide::Sell,
                limit,
            ))
        }
        _ if key.starts_with("orderbook_order:") => {
            let sequence = key
                .strip_prefix("orderbook_order:")
                .and_then(|value| value.parse().ok());
            ReadState::Text(
                match sequence.and_then(|sequence| find_order(inner, sequence)) {
                    Some(order) => serde_json::to_string(&order).unwrap_or_default(),
                    None => "null".to_string(),
                },
            )
        }
        "orderbook_depth" => ReadState::Text(depth_json(inner, 10)),
        "orderbook_spread" => ReadState::Text(
            inner
                .orderbook
                .spread()
                .map_or_else(|| "null".to_string(), |value| value.to_string()),
        ),
        "marketdata_status" => ReadState::Text(
            inner
                .market_data
                .as_ref()
                .map(|tap| tap.status_json())
                .unwrap_or_else(|| "{}".to_string()),
        ),
        "orderbook_last_trade_price" => ReadState::Text(
            inner
                .orderbook
                .last_trade_price
                .map_or_else(|| "null".to_string(), |value| value.to_string()),
        ),
        "orderbook_sequence" | "orderbook_sequance" => {
            ReadState::Text(inner.orderbook.sequence.to_string())
        }
        "symbol_config" => {
            ReadState::Text(serde_json::to_string(&inner.symbol_config()).unwrap_or_default())
        }
        "symbol_id" => ReadState::Text(inner.symbol_config().symbol_id.to_string()),
        _ if key.starts_with("submission:") => {
            let client_order_id = key.strip_prefix("submission:").unwrap_or_default();
            ReadState::Text(
                serde_json::to_string(&inner.submission(client_order_id))
                    .unwrap_or_else(|_| "null".to_string()),
            )
        }
        _ if key.starts_with("orderbook_depth:") => {
            let levels = key
                .trim_start_matches("orderbook_depth:")
                .parse::<usize>()
                .unwrap_or(10)
                .min(200);
            ReadState::Text(depth_json(inner, levels))
        }
        _ => ReadState::Text(String::new()),
    }
}

#[cfg(test)]
fn read_state<C>(inner: &StateMachineStoreInner<C>, key: &str) -> String
where
    C: openraft::RaftTypeConfig<D = MatchEngineRequest, R = MatchEngineResponse>,
{
    read_state_owned(inner, key).into_json()
}

/// Renders aggregated depth for both sides as one JSON object.
fn depth_json<C>(inner: &StateMachineStoreInner<C>, levels: usize) -> String
where
    C: openraft::RaftTypeConfig<D = MatchEngineRequest, R = MatchEngineResponse>,
{
    serde_json::json!({
        "bids": inner.orderbook.depth(crate::order_book::OrderSide::Buy, levels),
        "asks": inner.orderbook.depth(crate::order_book::OrderSide::Sell, levels),
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MatchEngineTypeConfig;
    use crate::order_book::Fixed;
    use crate::order_book::Order;
    use crate::order_book::OrderSide;
    use crate::order_book::SymbolConfig;

    fn book() -> StateMachineStoreInner<MatchEngineTypeConfig> {
        let mut inner = StateMachineStoreInner::<MatchEngineTypeConfig>::default();
        for (price, volume) in [(100.0, 3.0), (100.0, 2.0), (99.0, 4.0)] {
            let mut bid = Order::new(OrderSide::Buy, price, volume, 0);
            inner.orderbook.execute_order(&mut bid);
        }
        let mut ask = Order::new(OrderSide::Sell, 101.0, 5.0, 0);
        inner.orderbook.execute_order(&mut ask);
        inner
    }

    #[test]
    fn read_depth_aggregates_levels_and_honours_the_limit() {
        let inner = book();

        let depth: serde_json::Value =
            serde_json::from_str(&read_state(&inner, "orderbook_depth:1")).unwrap();
        assert_eq!(1, depth["bids"].as_array().unwrap().len());
        assert_eq!("100", depth["bids"][0]["price"]);
        assert_eq!("5", depth["bids"][0]["volume"]);
        assert_eq!(2, depth["bids"][0]["orders"]);
        assert_eq!("101", depth["asks"][0]["price"]);

        let full: serde_json::Value =
            serde_json::from_str(&read_state(&inner, "orderbook_depth")).unwrap();
        assert_eq!(2, full["bids"].as_array().unwrap().len());
    }

    #[test]
    fn read_submission_returns_the_retained_engine_sequence() {
        let mut inner = StateMachineStoreInner::<MatchEngineTypeConfig>::default();
        assert_eq!("null", read_state(&inner, "submission:intent:1"));
        inner.record_submission("intent:1", 7, 2, 0, 1);
        let value: serde_json::Value =
            serde_json::from_str(&read_state(&inner, "submission:intent:1")).unwrap();
        assert_eq!(7, value["order_sequence"]);
        assert_eq!(2, value["log_index"]);
    }

    #[test]
    fn read_symbol_config() {
        let inner = StateMachineStoreInner::<MatchEngineTypeConfig>::default();
        assert_eq!("0", read_state(&inner, "symbol_id"));
        let config: SymbolConfig =
            serde_json::from_str(&read_state(&inner, "symbol_config")).unwrap();
        assert_eq!(SymbolConfig::default(), config);
        assert_eq!("", read_state(&inner, "symbol_config:9"));
    }

    #[test]
    fn bounded_pages_cap_a_large_book_read() {
        let mut inner = StateMachineStoreInner::<MatchEngineTypeConfig>::default();
        for index in 0..500u64 {
            let mut order = Order::new(
                OrderSide::Buy,
                Fixed::from_units(1_000 - index as i128),
                Fixed::from_units(1),
                0,
            );
            order.owner_id = Some(if index < 250 { 7 } else { 8 });
            inner.orderbook.execute_order(&mut order);
        }

        let first: OrderPage = serde_json::from_str(&read_state(
            &inner,
            &format!("orderbook_orders_page:{}:10", u64::MAX),
        ))
        .unwrap();
        assert_eq!(first.orders.len(), 10);
        assert_eq!(first.total, 500);
        assert!(first.has_more);
        let cursor = first.next_before.expect("page cursor");
        let second: OrderPage = serde_json::from_str(&read_state(
            &inner,
            &format!("orderbook_orders_page:{cursor}:10"),
        ))
        .unwrap();
        assert_eq!(second.orders.len(), 10);
        assert!(second.orders.iter().all(|order| order.sequence < cursor));

        let owner: OrderPage = serde_json::from_str(&read_state(
            &inner,
            &format!("orderbook_orders_by_owner:7:{}:10", u64::MAX),
        ))
        .unwrap();
        assert_eq!(owner.total, 250);
        assert_eq!(owner.orders.len(), 10);
        assert!(owner.orders.iter().all(|order| order.owner_id == Some(7)));

        let counts: OrderCounts =
            serde_json::from_str(&read_state(&inner, "orderbook_counts")).unwrap();
        assert_eq!(counts.bids, 500);
        assert_eq!(counts.asks, 0);

        let side: Vec<Order> =
            serde_json::from_str(&read_state(&inner, "orderbook_bids:999")).unwrap();
        assert_eq!(side.len(), MAX_ORDER_READ_PAGE);
        assert_eq!(
            side[0].price,
            inner.orderbook.bids.values().next().unwrap().price
        );
    }

    #[test]
    fn stop_pages_cap_parked_orders() {
        let mut inner = StateMachineStoreInner::<MatchEngineTypeConfig>::default();
        for index in 0..3u64 {
            let mut stop = Order::new(
                OrderSide::Sell,
                Fixed::from_units(90 - index as i128),
                Fixed::from_units(1),
                0,
            );
            stop.stop_price = Fixed::from_units(110 + index as i128);
            stop.owner_id = Some(7);
            inner.orderbook.execute_order(&mut stop);
        }
        assert_eq!(inner.orderbook.stops.len(), 3);

        let page: OrderPage = serde_json::from_str(&read_state(
            &inner,
            &format!("orderbook_stops_page:{}:2", u64::MAX),
        ))
        .unwrap();
        assert_eq!(page.orders.len(), 2);
        assert_eq!(page.total, 3);
        assert!(page.has_more);
        let owner: OrderPage = serde_json::from_str(&read_state(
            &inner,
            &format!("orderbook_stops_by_owner:7:{}:2", u64::MAX),
        ))
        .unwrap();
        assert_eq!(owner.total, 3);
        let sequence = page.orders[0].sequence;
        let order: Order =
            serde_json::from_str(&read_state(&inner, &format!("orderbook_order:{sequence}")))
                .unwrap();
        assert_eq!(order.sequence, sequence);
        assert!(order.stop_price > Fixed::ZERO);
    }

    #[test]
    fn single_order_read_finds_a_resting_sequence() {
        let inner = book();
        let sequence = inner.orderbook.bids.values().next().unwrap().sequence;
        let order: Order =
            serde_json::from_str(&read_state(&inner, &format!("orderbook_order:{sequence}")))
                .unwrap();
        assert_eq!(order.sequence, sequence);
        assert_eq!(read_state(&inner, "orderbook_order:999999"), "null");
    }

    #[test]
    fn read_spread_and_unknown_keys() {
        let inner = book();
        assert_eq!("1", read_state(&inner, "orderbook_spread"));
        assert_eq!("", read_state(&inner, "nope"));
        assert_eq!("{}", read_state(&inner, "marketdata_status"));
    }

    #[test]
    fn client_order_ids_are_bounded_and_printable() {
        assert!(validate_client_order_id("order-123_A:b.c").is_ok());
        assert!(validate_client_order_id(&"a".repeat(MAX_CLIENT_ORDER_ID_BYTES)).is_ok());
        assert!(validate_client_order_id("").is_err());
        assert!(validate_client_order_id(&"a".repeat(MAX_CLIENT_ORDER_ID_BYTES + 1)).is_err());
        assert!(validate_client_order_id("has space").is_err());
        assert!(validate_client_order_id("slash/not-allowed").is_err());
        assert!(validate_client_order_id("café").is_err());
    }

    #[test]
    fn request_keys_are_validated_across_all_mutating_types() {
        use crate::order_book::Order;
        use crate::order_book::OrderSide;

        let order = || Order::new(OrderSide::Buy, 100.0, 1.0, 0);
        let cancel = |id: &str| MatchEngineRequest::cancel_with_request_id(order(), id);
        let amend = |id: &str| MatchEngineRequest::amend_with_request_id(order(), None, None, id);

        assert!(validate_request(&cancel("cancel-1")).is_ok());
        assert!(validate_request(&amend("amend-1")).is_ok());
        assert!(validate_request(&cancel("")).is_err());
        assert!(validate_request(&amend("has space")).is_err());
        assert!(validate_request(&cancel(&"a".repeat(MAX_CLIENT_ORDER_ID_BYTES + 1))).is_err());

        // One namespace: a batch cannot reuse a key across Place/Cancel/Amend.
        assert!(validate_batch(&[cancel("same"), amend("same")]).is_err());
        assert!(
            validate_batch(&[
                MatchEngineRequest::place_with_client_id(order(), "p"),
                cancel("c"),
                amend("a"),
            ])
            .is_ok()
        );
    }

    #[test]
    fn read_keys_are_bounded_ascii_and_non_empty() {
        assert!(validate_read_key("orderbook_depth:20").is_ok());
        assert!(validate_read_key("").is_err());
        assert!(validate_read_key(&"a".repeat(MAX_READ_KEY_BYTES + 1)).is_err());
        assert!(validate_read_key("line\nbreak").is_err());
        assert!(validate_read_key("café").is_err());
    }

    #[test]
    fn batch_validation_is_bounded_and_non_nested() {
        use crate::order_book::Order;
        use crate::order_book::OrderSide;

        let place = || MatchEngineRequest::place(Order::new(OrderSide::Buy, 100.0, 1.0, 0));
        assert!(validate_batch(&[place(), place()]).is_ok());
        assert!(validate_batch(&[]).is_err());
        assert!(validate_batch(&vec![place(); MAX_BATCH_REQUESTS + 1]).is_err());
        assert!(
            validate_batch(&[MatchEngineRequest::Batch {
                requests: vec![place()],
            }])
            .is_err()
        );
        assert!(
            validate_batch(&[
                MatchEngineRequest::place_with_client_id(
                    Order::new(OrderSide::Buy, 100.0, 1.0, 0),
                    "same",
                ),
                MatchEngineRequest::place_with_client_id(
                    Order::new(OrderSide::Buy, 99.0, 1.0, 0),
                    "same",
                ),
            ])
            .is_err()
        );
    }

    #[test]
    fn symbol_guard_rejects_mismatched_orders_before_raft() {
        let order = |symbol_id| {
            let mut order = Order::new(OrderSide::Buy, 100.0, 1.0, 0);
            order.symbol_id = symbol_id;
            order
        };
        let place = |symbol_id| MatchEngineRequest::place(order(symbol_id));

        assert!(validate_request_symbol(&place(0), 0).is_ok());
        let error = validate_request_symbol(&place(1), 0).unwrap_err();
        assert!(error.contains("symbol_id 1"), "{error}");
        assert!(error.contains("configured symbol 0"), "{error}");

        assert!(
            validate_request_symbol(
                &MatchEngineRequest::Cancel {
                    client_request_id: None,
                    order: order(1)
                },
                0
            )
            .is_err()
        );
        assert!(
            validate_request_symbol(
                &MatchEngineRequest::Amend {
                    client_request_id: None,
                    order: order(1),
                    price: None,
                    volume: None,
                },
                0,
            )
            .is_err()
        );
        assert!(
            validate_request_symbol(
                &MatchEngineRequest::PurgeExpired {
                    now_ms: 0,
                    day_close_ms: None,
                },
                0,
            )
            .is_ok()
        );

        let config = SymbolConfig::new(1, 2, 2).unwrap();
        assert!(
            validate_request_symbol(
                &MatchEngineRequest::ConfigureSymbol {
                    config: config.clone(),
                },
                0,
            )
            .is_ok()
        );

        let batch = MatchEngineRequest::Batch {
            requests: vec![place(0), place(1)],
        };
        let error = validate_request_symbol(&batch, 0).unwrap_err();
        assert!(error.starts_with("batch request 1:"), "{error}");

        // A configuration request earlier in the batch may change the symbol
        // for the requests after it, so the guard stops there.
        let configure_then_place = MatchEngineRequest::Batch {
            requests: vec![
                MatchEngineRequest::ConfigureSymbol {
                    config: config.clone(),
                },
                place(1),
            ],
        };
        assert!(validate_request_symbol(&configure_then_place, 0).is_ok());

        // A place before the configuration still uses the old symbol.
        let place_then_configure = MatchEngineRequest::Batch {
            requests: vec![place(1), MatchEngineRequest::ConfigureSymbol { config }],
        };
        assert!(validate_request_symbol(&place_then_configure, 0).is_err());
    }

    #[test]
    fn event_limits_are_explicit() {
        assert!(validate_events_request(&EventsRequest::default()).is_ok());
        assert!(
            validate_events_request(&EventsRequest {
                after: None,
                limit: Some(1),
                wait_ms: None,
            })
            .is_ok()
        );
        assert!(
            validate_events_request(&EventsRequest {
                after: None,
                limit: Some(MAX_EVENTS_PAGE),
                wait_ms: Some(MAX_EVENTS_WAIT_MS),
            })
            .is_ok()
        );
        assert!(
            validate_events_request(&EventsRequest {
                after: None,
                limit: Some(0),
                wait_ms: None,
            })
            .is_err()
        );
        assert!(
            validate_events_request(&EventsRequest {
                after: None,
                limit: Some(MAX_EVENTS_PAGE + 1),
                wait_ms: None,
            })
            .is_err()
        );
        // The long-poll wait is bounded, never clamped: a caller asking for
        // more than the cap gets a 400 instead of an unexpectedly short wait.
        assert!(
            validate_events_request(&EventsRequest {
                after: None,
                limit: None,
                wait_ms: Some(MAX_EVENTS_WAIT_MS + 1),
            })
            .is_err()
        );
    }
}
