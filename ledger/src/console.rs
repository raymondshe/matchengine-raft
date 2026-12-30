//! Embedded operational console for the ledger.
//!
//! The console shares the optional status listener with `/health`, `/ready`
//! and `/metrics`. It is internal-only and inherits the ledger's plaintext
//! private-network trust model; TLS, authentication and gateway authorization
//! remain outside this process. Assets are embedded so the binary is
//! self-contained.

use std::collections::BTreeSet;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::extract::Query;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::http::header;
use axum::response::IntoResponse;
use axum::response::Redirect;
use axum::response::Response;
use axum::routing::get;
use axum::routing::post;
use futures::StreamExt;
use openraft::async_runtime::WatchReceiver;
use serde::Deserialize;
use serde::Serialize;
use serde_json::json;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::timeout;

use crate::LedgerRaft;
use crate::LedgerStateMachine;
use crate::LedgerTypeConfig;
use crate::state::AccountOwner;
use crate::state::Bucket;
use crate::state::LedgerState;
use crate::types::LedgerCommand;
use crate::types::LedgerOutcome;

const INDEX_HTML: &str = include_str!("../web/console/index.html");
const APP_CSS: &str = include_str!("../web/console/app.css");
const APP_JS: &str = include_str!("../web/console/app.js");

const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; \
                   connect-src 'self'; img-src 'self' data:; base-uri 'none'; \
                   form-action 'self'; frame-ancestors 'none'";
const ACTION_HEADER: &str = "x-console-action";
const MAX_RECENT_ACTIONS: usize = 50;
const MAX_ROWS: usize = 200;
const PEER_TIMEOUT: Duration = Duration::from_millis(750);
const PEER_CONCURRENCY: usize = 8;

/// Shared console state: start time, one-at-a-time action lock and a small
/// in-memory action history.
struct ConsoleState {
    raft: LedgerRaft,
    state_machine: LedgerStateMachine,
    started_at_ms: u64,
    /// Leader status port = leader Raft port + this offset; `1` matches the
    /// Kubernetes layout (Raft 7101, status 7102), `100` the same-host
    /// bare-metal layout (Raft 7200, status 7300).
    status_port_offset: u16,
    action_lock: AsyncMutex<()>,
    recent_actions: Mutex<VecDeque<ActionRecord>>,
}

impl ConsoleState {
    fn new(
        raft: LedgerRaft,
        state_machine: LedgerStateMachine,
        started_at_ms: u64,
        status_port_offset: u16,
    ) -> Self {
        Self {
            raft,
            state_machine,
            started_at_ms,
            status_port_offset,
            action_lock: AsyncMutex::new(()),
            recent_actions: Mutex::new(VecDeque::new()),
        }
    }

    async fn action_guard(&self) -> Result<tokio::sync::MutexGuard<'_, ()>, ()> {
        self.action_lock.try_lock().map_err(|_| ())
    }

    fn record(&self, action: ActionRecord) {
        let mut records = self
            .recent_actions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        records.push_front(action);
        while records.len() > MAX_RECENT_ACTIONS {
            records.pop_back();
        }
    }

    fn recent(&self) -> Vec<ActionRecord> {
        self.recent_actions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .cloned()
            .collect()
    }
}

/// Builds the status and console router.
pub(crate) fn router(
    raft: LedgerRaft,
    state_machine: LedgerStateMachine,
    started_at_ms: u64,
    status_port_offset: u16,
) -> Router {
    let state = Arc::new(ConsoleState::new(
        raft,
        state_machine,
        started_at_ms,
        status_port_offset,
    ));
    Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .route("/metrics", get(metrics))
        .route("/console", get(redirect))
        .route("/console/", get(index))
        .route("/console/app.css", get(css))
        .route("/console/app.js", get(js))
        .route("/console/api/node", get(node))
        .route("/console/api/cluster", get(cluster))
        .route("/console/api/ledger", get(ledger))
        .route("/console/api/ledger/order", get(ledger_order))
        .route("/console/api/actions", get(actions))
        .route(
            "/console/api/actions/transfer-leader",
            post(transfer_leader),
        )
        .route("/console/api/actions/snapshot", post(snapshot))
        .route("/console/api/actions/purge-log", post(purge_log))
        .route("/console/api/ledger/rebind", post(rebind))
        .route("/console/api/ledger/reject-amend", post(reject_amend))
        .route("/console/api/ledger/reconcile-amend", post(reconcile_amend))
        .route("/console/api/ledger/cancel-intent", post(cancel_intent))
        .route("/console/api/ledger/target-status", post(target_status))
        .route(
            "/console/api/ledger/prune-quarantined",
            post(prune_quarantined),
        )
        .with_state(state)
}

pub(crate) use matchengine_service::now_ms;

// ---------------------------------------------------------------------------
// Status endpoints
// ---------------------------------------------------------------------------

async fn health(State(state): State<Arc<ConsoleState>>) -> Response {
    let metrics = state.raft.metrics().borrow_watched().clone();
    if metrics.running_state.is_ok() {
        (StatusCode::OK, "ok\n").into_response()
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "raft stopped\n").into_response()
    }
}

async fn ready(State(state): State<Arc<ConsoleState>>) -> Response {
    let metrics = state.raft.metrics().borrow_watched().clone();
    let applied = metrics.last_applied.map_or(0, |id| id.index);
    let last = metrics.last_log_index.unwrap_or(0);
    // Readiness is a liveness signal, not an apply barrier. Requiring
    // `applied == last` made a voter unready whenever a write was in flight,
    // which flapped the Service endpoints and the operator's roll gate under
    // any sustained load. Reads already carry a `min_seq` barrier that waits
    // for local apply or redirects to the leader, so a known leader plus an
    // applied state machine is the right check.
    if metrics.current_leader.is_some() && metrics.last_applied.is_some() {
        (
            StatusCode::OK,
            format!("ready applied={applied} last={last}\n"),
        )
            .into_response()
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("leader=false applied={applied} last={last}\n"),
        )
            .into_response()
    }
}

async fn metrics(State(state): State<Arc<ConsoleState>>) -> Response {
    let metrics = state.raft.metrics().borrow_watched().clone();
    let stats = state.state_machine.stats().await;
    (StatusCode::OK, metrics_text(&metrics, &stats)).into_response()
}

fn metrics_text(
    metrics: &openraft::RaftMetrics<LedgerTypeConfig>,
    stats: &crate::state::LedgerStats,
) -> String {
    let last_applied = metrics.last_applied.map_or(0, |id| id.index);
    let snapshot = metrics.snapshot.map_or(0, |id| id.index);
    let leader = metrics.current_leader.unwrap_or(0);
    let has_leader = u8::from(metrics.current_leader.is_some());
    let voters = metrics.membership_config.membership().voter_ids().count();
    let state = format!("{:?}", metrics.state);
    format!(
        "ledger_raft_term {term}\n\
         ledger_raft_last_log_index {last_log}\n\
         ledger_raft_last_applied {last_applied}\n\
         ledger_raft_snapshot_index {snapshot}\n\
         ledger_raft_leader_id {leader}\n\
         ledger_raft_has_leader {has_leader}\n\
         ledger_raft_voters {voters}\n\
         ledger_raft_state{{state=\"{state}\"}} 1\n\
         ledger_seq {seq}\n\
         ledger_account_rows {account_rows}\n\
         ledger_holds {holds}\n\
         ledger_orders {orders}\n\
         ledger_outbox {outbox}\n\
         ledger_outbox_pending {outbox_pending}\n\
         ledger_outbox_quarantined {outbox_quarantined}\n\
         ledger_outbox_quarantined_unbound {outbox_quarantined_unbound}\n\
         ledger_outbox_quarantined_bound {outbox_quarantined_bound}\n\
         ledger_outbox_oldest_lag_seqs {outbox_oldest_lag_seqs}\n\
         ledger_targets_close_only {targets_close_only}\n\
         ledger_terminal_orders {terminal_orders}\n\
         ledger_terminal_watermark {terminal_watermark}\n\
         ledger_outbox_leases {outbox_leases}\n\
         ledger_submit_batches {submit_batches}\n\
         ledger_submit_commands {submit_commands}\n\
         ledger_submit_writes {submit_writes}\n\
         ledger_submit_max_entries {submit_max_entries}\n\
         ledger_submit_max_write_commands {submit_max_write_commands}\n\
         ledger_await_pending_waits {await_waits}\n\
         ledger_await_pending_ready {await_ready}\n\
         ledger_await_pending_timeouts {await_timeouts}\n\
         ledger_await_pending_wakeups {await_wakeups}\n\
         ledger_wait_orders_waits {wait_order_waits}\n\
         ledger_wait_orders_ready {wait_order_ready}\n\
         ledger_wait_orders_timeouts {wait_order_timeouts}\n\
         ledger_wait_orders_wakeups {wait_order_wakeups}\n",
        term = metrics.current_term,
        last_log = metrics.last_log_index.unwrap_or(0),
        seq = stats.seq,
        account_rows = stats.account_rows,
        holds = stats.holds,
        orders = stats.orders,
        outbox = stats.outbox,
        outbox_pending = stats.outbox_pending,
        outbox_quarantined = stats.outbox_quarantined,
        outbox_quarantined_unbound = stats.outbox_quarantined_unbound,
        outbox_quarantined_bound = stats.outbox_quarantined_bound,
        outbox_oldest_lag_seqs = stats.outbox_oldest_lag_seqs,
        targets_close_only = stats.targets_close_only,
        terminal_orders = stats.terminal_orders,
        terminal_watermark = stats.terminal_watermark,
        outbox_leases = stats.outbox_leases,
        submit_batches = crate::submit::SUBMIT_BATCHES.load(std::sync::atomic::Ordering::Relaxed),
        submit_commands = crate::submit::SUBMIT_COMMANDS.load(std::sync::atomic::Ordering::Relaxed),
        submit_writes = crate::submit::SUBMIT_WRITES.load(std::sync::atomic::Ordering::Relaxed),
        submit_max_entries =
            crate::submit::SUBMIT_MAX_ENTRIES.load(std::sync::atomic::Ordering::Relaxed),
        submit_max_write_commands =
            crate::submit::SUBMIT_MAX_WRITE_COMMANDS.load(std::sync::atomic::Ordering::Relaxed),
        await_waits = crate::api::AWAIT_PENDING_WAITS.load(std::sync::atomic::Ordering::Relaxed),
        await_ready = crate::api::AWAIT_PENDING_READY.load(std::sync::atomic::Ordering::Relaxed),
        await_timeouts =
            crate::api::AWAIT_PENDING_TIMEOUTS.load(std::sync::atomic::Ordering::Relaxed),
        await_wakeups =
            crate::api::AWAIT_PENDING_WAKEUPS.load(std::sync::atomic::Ordering::Relaxed),
        wait_order_waits = crate::api::WAIT_ORDERS_WAITS.load(std::sync::atomic::Ordering::Relaxed),
        wait_order_ready = crate::api::WAIT_ORDERS_READY.load(std::sync::atomic::Ordering::Relaxed),
        wait_order_timeouts =
            crate::api::WAIT_ORDERS_TIMEOUTS.load(std::sync::atomic::Ordering::Relaxed),
        wait_order_wakeups =
            crate::api::WAIT_ORDERS_WAKEUPS.load(std::sync::atomic::Ordering::Relaxed),
    )
}

// ---------------------------------------------------------------------------
// Static assets
// ---------------------------------------------------------------------------

async fn redirect() -> Redirect {
    Redirect::permanent("/console/")
}

async fn index() -> Response {
    asset("text/html; charset=utf-8", INDEX_HTML)
}

async fn css() -> Response {
    asset("text/css; charset=utf-8", APP_CSS)
}

async fn js() -> Response {
    asset("text/javascript; charset=utf-8", APP_JS)
}

fn asset(content_type: &'static str, body: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CONTENT_SECURITY_POLICY, CSP),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// Node and cluster snapshots
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NodeSnapshot {
    schema_version: u32,
    node_id: u64,
    version: String,
    started_at_ms: u64,
    healthy: bool,
    ready: bool,
    leader_id: Option<u64>,
    term: u64,
    raft_state: String,
    last_log_index: Option<u64>,
    local_committed_index: Option<u64>,
    cluster_committed_index: Option<u64>,
    last_applied_index: Option<u64>,
    snapshot_index: Option<u64>,
    purged_index: Option<u64>,
    voters: Vec<u64>,
    learners: Vec<u64>,
    replication: Vec<ReplicationSnapshot>,
    ledger: StatsSnapshot,
    cursors: Vec<CursorSnapshot>,
    capabilities: Vec<String>,
    errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReplicationSnapshot {
    node_id: u64,
    matched_index: Option<u64>,
    lag: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatsSnapshot {
    seq: u64,
    account_rows: usize,
    holds: usize,
    orders: usize,
    outbox: usize,
    outbox_pending: usize,
    outbox_quarantined: usize,
    outbox_quarantined_unbound: usize,
    outbox_quarantined_bound: usize,
    outbox_oldest_lag_seqs: u64,
    outbox_leases: usize,
    terminal_orders: usize,
    terminal_watermark: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CursorSnapshot {
    target: u64,
    engine_id: u64,
    log_index: u64,
    ordinal: u32,
}

async fn collect_node(state: &ConsoleState) -> NodeSnapshot {
    let metrics = state.raft.metrics().borrow_watched().clone();
    let stats = state.state_machine.stats().await;
    let current = state.state_machine.state().await;
    let membership = metrics.membership_config.membership();
    let voters: Vec<u64> = membership.voter_ids().collect();
    let learners: Vec<u64> = membership
        .nodes()
        .map(|(id, _)| *id)
        .filter(|id| !voters.contains(id))
        .collect();
    let mut replication = Vec::new();
    if let Some(entries) = &metrics.replication {
        for (node_id, matched) in entries {
            let matched_index = matched.as_ref().map(|log| log.index);
            let lag = matched_index
                .zip(metrics.last_log_index)
                .map(|(matched, last)| last.saturating_sub(matched));
            replication.push(ReplicationSnapshot {
                node_id: *node_id,
                matched_index,
                lag,
            });
        }
    }
    replication.sort_by_key(|row| row.node_id);
    let mut errors = Vec::new();
    if let Err(error) = &metrics.running_state {
        errors.push(format!("raft stopped: {error}"));
    }
    if metrics.current_leader.is_none() {
        errors.push("no cluster leader is known".to_string());
    }
    let last_applied = metrics.last_applied.map_or(0, |id| id.index);
    let last_log = metrics.last_log_index.unwrap_or(0);
    NodeSnapshot {
        schema_version: 1,
        node_id: metrics.id,
        version: env!("CARGO_PKG_VERSION").to_string(),
        started_at_ms: state.started_at_ms,
        healthy: metrics.running_state.is_ok(),
        ready: metrics.current_leader.is_some() && last_applied >= last_log,
        leader_id: metrics.current_leader,
        term: metrics.current_term,
        raft_state: format!("{:?}", metrics.state),
        last_log_index: metrics.last_log_index,
        local_committed_index: metrics.local_committed.map(|id| id.index),
        cluster_committed_index: metrics.cluster_committed.map(|id| id.index),
        last_applied_index: metrics.last_applied.map(|id| id.index),
        snapshot_index: metrics.snapshot.map(|id| id.index),
        purged_index: metrics.purged.map(|id| id.index),
        voters,
        learners,
        replication,
        ledger: StatsSnapshot {
            seq: stats.seq,
            account_rows: stats.account_rows,
            holds: stats.holds,
            orders: stats.orders,
            outbox: stats.outbox,
            outbox_pending: stats.outbox_pending,
            outbox_quarantined: stats.outbox_quarantined,
            outbox_quarantined_unbound: stats.outbox_quarantined_unbound,
            outbox_quarantined_bound: stats.outbox_quarantined_bound,
            outbox_oldest_lag_seqs: stats.outbox_oldest_lag_seqs,
            outbox_leases: stats.outbox_leases,
            terminal_orders: stats.terminal_orders,
            terminal_watermark: stats.terminal_watermark,
        },
        cursors: cursor_rows(&current),
        capabilities: vec![
            "console".to_string(),
            "transfer-leader".to_string(),
            "snapshot".to_string(),
            "purge-log".to_string(),
            "rebind".to_string(),
            "cancel-intent".to_string(),
            "target-status".to_string(),
            "prune-quarantined".to_string(),
        ],
        errors,
    }
}

async fn node(State(state): State<Arc<ConsoleState>>) -> Json<NodeSnapshot> {
    Json(collect_node(&state).await)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClusterSnapshot {
    schema_version: u32,
    generated_at_ms: u64,
    local_node_id: u64,
    leader_id: Option<u64>,
    term: u64,
    nodes: Vec<ClusterNode>,
    warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClusterNode {
    node_id: u64,
    addr: String,
    role: String,
    local: bool,
    reachable: bool,
    latency_ms: Option<u64>,
    snapshot: Option<NodeSnapshot>,
    error: Option<String>,
}

async fn cluster(State(state): State<Arc<ConsoleState>>) -> Json<ClusterSnapshot> {
    let local = collect_node(&state).await;
    let metrics = state.raft.metrics().borrow_watched().clone();
    let membership = metrics.membership_config.membership();
    let voter_ids: BTreeSet<_> = membership.voter_ids().collect();
    let mut members: Vec<(u64, String, bool)> = membership
        .nodes()
        .map(|(id, member)| (*id, member.addr.clone(), voter_ids.contains(id)))
        .collect();
    let mut warnings = Vec::new();
    if members.is_empty() {
        warnings.push("cluster is not initialized".to_string());
        members.push((metrics.id, String::new(), false));
    }
    members.sort_by_key(|(id, _, _)| *id);

    let peers: Vec<_> = members
        .iter()
        .filter(|(id, _, _)| *id != metrics.id)
        .cloned()
        .collect();

    let fetched = {
        let status_port_offset = state.status_port_offset;
        futures::stream::iter(peers.into_iter().map(|(id, addr, voter)| async move {
            let started = std::time::Instant::now();
            let result = fetch_peer(&addr, status_port_offset).await;
            (
                id,
                addr,
                voter,
                started.elapsed().as_millis() as u64,
                result,
            )
        }))
        .buffer_unordered(PEER_CONCURRENCY)
        .collect::<Vec<_>>()
        .await
    };

    let mut nodes = Vec::with_capacity(members.len());
    for (id, addr, voter) in members {
        let role = if voter { "voter" } else { "learner" };
        if id == metrics.id {
            nodes.push(ClusterNode {
                node_id: id,
                addr: addr.clone(),
                role: role.to_string(),
                local: true,
                reachable: true,
                latency_ms: Some(0),
                snapshot: Some(local.clone()),
                error: None,
            });
            continue;
        }
        let Some((_, _, _, latency_ms, result)) =
            fetched.iter().find(|(peer_id, _, _, _, _)| *peer_id == id)
        else {
            nodes.push(ClusterNode {
                node_id: id,
                addr,
                role: role.to_string(),
                local: false,
                reachable: false,
                latency_ms: None,
                snapshot: None,
                error: Some("peer result missing".to_string()),
            });
            continue;
        };
        match result {
            Ok(snapshot) => nodes.push(ClusterNode {
                node_id: id,
                addr: addr.clone(),
                role: role.to_string(),
                local: false,
                reachable: true,
                latency_ms: Some(*latency_ms),
                snapshot: Some(snapshot.clone()),
                error: None,
            }),
            Err(error) => {
                warnings.push(format!("node {id}: {error}"));
                nodes.push(ClusterNode {
                    node_id: id,
                    addr,
                    role: role.to_string(),
                    local: false,
                    reachable: false,
                    latency_ms: Some(*latency_ms),
                    snapshot: None,
                    error: Some(error.clone()),
                });
            }
        }
    }
    if metrics.current_leader.is_none() {
        warnings.push("no cluster leader is known".to_string());
    }
    if !local.ready {
        warnings.push("local node is not ready".to_string());
    }
    Json(ClusterSnapshot {
        schema_version: 1,
        generated_at_ms: now_ms(),
        local_node_id: metrics.id,
        leader_id: metrics.current_leader,
        term: metrics.current_term,
        nodes,
        warnings,
    })
}

async fn fetch_peer(raft_addr: &str, status_port_offset: u16) -> Result<NodeSnapshot, String> {
    let status_addr = status_addr_from_raft(raft_addr, status_port_offset)?;
    let mut stream = timeout(PEER_TIMEOUT, TcpStream::connect(&status_addr))
        .await
        .map_err(|_| format!("connect {status_addr} timed out"))?
        .map_err(|error| format!("connect {status_addr}: {error}"))?;
    let request = b"GET /console/api/node HTTP/1.1\r\nHost: ledger\r\nConnection: close\r\n\r\n";
    timeout(PEER_TIMEOUT, stream.write_all(request))
        .await
        .map_err(|_| format!("write {status_addr} timed out"))?
        .map_err(|error| format!("write {status_addr}: {error}"))?;
    let mut response = Vec::new();
    timeout(PEER_TIMEOUT, stream.read_to_end(&mut response))
        .await
        .map_err(|_| format!("read {status_addr} timed out"))?
        .map_err(|error| format!("read {status_addr}: {error}"))?;
    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| format!("malformed response from {status_addr}"))?;
    let body = &response[split + 4..];
    serde_json::from_slice(body).map_err(|error| format!("decode {status_addr}: {error}"))
}

fn status_addr_from_raft(addr: &str, status_port_offset: u16) -> Result<String, String> {
    let (host, port) = addr
        .rsplit_once(':')
        .ok_or_else(|| format!("invalid raft address {addr:?}"))?;
    let port: u16 = port
        .parse()
        .map_err(|error| format!("invalid raft port in {addr:?}: {error}"))?;
    let status = port
        .checked_add(status_port_offset)
        .ok_or_else(|| format!("raft port overflow in {addr:?}"))?;
    Ok(format!("{host}:{status}"))
}

// ---------------------------------------------------------------------------
// Ledger explorer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LedgerSnapshot {
    schema_version: u32,
    generated_at_ms: u64,
    seq: u64,
    stats: StatsSnapshot,
    accounts: Vec<AccountRow>,
    internal_accounts: Vec<AccountRow>,
    orders: Vec<OrderRow>,
    holds: Vec<HoldRow>,
    outbox: Vec<OutboxRow>,
    cursors: Vec<CursorSnapshot>,
    targets: Vec<TargetRow>,
    row_limit: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TargetRow {
    target: u64,
    close_only: bool,
    reason: String,
    updated_seq: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountRow {
    owner: String,
    asset: u32,
    bucket: String,
    amount: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OrderRow {
    id: String,
    user: u64,
    target: u64,
    side: String,
    price: String,
    volume: String,
    filled_volume: String,
    open_volume: String,
    state: String,
    engine_id: Option<u64>,
    engine_sequence: Option<u64>,
    hold_asset: u32,
    hold_amount: String,
    cancel_pending: bool,
    amend_pending: bool,
    submit: String,
    cancel: Option<String>,
    amend: Option<String>,
    created_seq: u64,
    updated_seq: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HoldRow {
    id: u128,
    user: u64,
    asset: u32,
    remaining: String,
    order_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OutboxRow {
    order_id: String,
    kind: String,
    state: String,
    attempts: u32,
    seq: u64,
}

async fn ledger(State(state): State<Arc<ConsoleState>>) -> Json<LedgerSnapshot> {
    let current = state.state_machine.state().await;
    let stats = current.stats();
    let mut accounts = Vec::new();
    let mut internal_accounts = Vec::new();
    for (key, amount) in current.accounts() {
        let row = AccountRow {
            owner: owner_label(key.owner),
            asset: key.asset,
            bucket: bucket_label(key.bucket),
            amount: amount.to_string(),
        };
        if matches!(key.owner, AccountOwner::User(_)) {
            accounts.push(row);
        } else {
            internal_accounts.push(row);
        }
    }
    for rows in [&mut accounts, &mut internal_accounts] {
        rows.sort_by(|left, right| {
            left.owner
                .cmp(&right.owner)
                .then(left.asset.cmp(&right.asset))
                .then(left.bucket.cmp(&right.bucket))
        });
        rows.truncate(MAX_ROWS);
    }

    let mut orders: Vec<_> = current
        .orders()
        .values()
        .map(|order| order_row(&current, order))
        .collect();
    orders.sort_by_key(|row| std::cmp::Reverse(row.updated_seq));
    orders.truncate(MAX_ROWS);

    let mut holds: Vec<_> = current
        .holds()
        .iter()
        .map(|(id, hold)| HoldRow {
            id: *id,
            user: hold.user,
            asset: hold.asset,
            remaining: hold.remaining.to_string(),
            order_id: hold.order_id.map(|id| id.to_string()),
        })
        .collect();
    holds.sort_by_key(|row| row.id);
    holds.truncate(MAX_ROWS);

    let mut outbox: Vec<_> = current
        .outbox()
        .values()
        .map(|record| OutboxRow {
            order_id: record.order_id.to_string(),
            kind: format!("{:?}", record.kind).to_lowercase(),
            state: record.state.as_str().to_string(),
            attempts: record.attempts,
            seq: record.seq,
        })
        .collect();
    outbox.sort_by_key(|row| std::cmp::Reverse(row.seq));
    outbox.truncate(MAX_ROWS);

    Json(LedgerSnapshot {
        schema_version: 1,
        generated_at_ms: now_ms(),
        seq: stats.seq,
        stats: StatsSnapshot {
            seq: stats.seq,
            account_rows: stats.account_rows,
            holds: stats.holds,
            orders: stats.orders,
            outbox: stats.outbox,
            outbox_pending: stats.outbox_pending,
            outbox_quarantined: stats.outbox_quarantined,
            outbox_quarantined_unbound: stats.outbox_quarantined_unbound,
            outbox_quarantined_bound: stats.outbox_quarantined_bound,
            outbox_oldest_lag_seqs: stats.outbox_oldest_lag_seqs,
            outbox_leases: stats.outbox_leases,
            terminal_orders: stats.terminal_orders,
            terminal_watermark: stats.terminal_watermark,
        },
        accounts,
        internal_accounts,
        orders,
        holds,
        outbox,
        cursors: cursor_rows(&current),
        targets: target_rows(&current),
        row_limit: MAX_ROWS,
    })
}

#[derive(Debug, Deserialize)]
struct OrderQuery {
    #[serde(default)]
    target: Option<u64>,
    #[serde(default)]
    sequence: Option<u64>,
    #[serde(default)]
    order_id: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct OrderQueryResponse {
    found: bool,
    order: Option<OrderRow>,
}

async fn ledger_order(
    State(state): State<Arc<ConsoleState>>,
    Query(query): Query<OrderQuery>,
) -> Response {
    let order_id = match query.order_id.as_deref().map(str::parse::<u128>) {
        Some(Ok(id)) => Some(id),
        Some(Err(error)) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("invalid orderId: {error}") })),
            )
                .into_response();
        }
        None => None,
    };
    let current = state.state_machine.state().await;
    let order = order_id.and_then(|id| current.order(id)).or_else(|| {
        query
            .target
            .zip(query.sequence)
            .and_then(|(target, sequence)| current.order_by_sequence(target, sequence))
    });
    Json(OrderQueryResponse {
        found: order.is_some(),
        order: order.map(|order| order_row(&current, order)),
    })
    .into_response()
}

fn order_row(state: &LedgerState, order: &crate::types::OrderIntent) -> OrderRow {
    let view = state.order_view(order.id);
    OrderRow {
        id: order.id.to_string(),
        user: order.user,
        target: order.target,
        side: format!("{:?}", order.side).to_lowercase(),
        price: order.price.to_string(),
        volume: order.volume.to_string(),
        filled_volume: order.filled_volume.to_string(),
        open_volume: order.open_volume().to_string(),
        state: order.state.as_str().to_string(),
        engine_id: order.engine_id,
        engine_sequence: order.engine_sequence,
        hold_asset: order.hold_asset,
        hold_amount: order.hold_amount.to_string(),
        cancel_pending: order.cancel_pending,
        amend_pending: order.pending_amend.is_some(),
        submit: view.as_ref().map_or_else(
            || "done".to_string(),
            |view| view.submit.as_str().to_string(),
        ),
        cancel: view
            .as_ref()
            .and_then(|view| view.cancel)
            .map(|state| state.as_str().to_string()),
        amend: view
            .as_ref()
            .and_then(|view| view.amend)
            .map(|state| state.as_str().to_string()),
        created_seq: order.created_seq,
        updated_seq: order.updated_seq,
    }
}

fn cursor_rows(state: &LedgerState) -> Vec<CursorSnapshot> {
    let mut rows: Vec<_> = state
        .engine_cursors()
        .iter()
        .map(|((target, engine_id), event)| CursorSnapshot {
            target: *target,
            engine_id: *engine_id,
            log_index: event.log_index,
            ordinal: event.ordinal,
        })
        .collect();
    rows.sort_by_key(|row| (row.target, row.engine_id));
    rows
}

fn target_rows(state: &LedgerState) -> Vec<TargetRow> {
    state
        .target_status()
        .iter()
        .map(|(target, status)| TargetRow {
            target: *target,
            close_only: status.close_only,
            reason: status.reason.clone(),
            updated_seq: status.updated_seq,
        })
        .collect()
}

fn owner_label(owner: AccountOwner) -> String {
    match owner {
        AccountOwner::User(user) => format!("user:{user}"),
        AccountOwner::External => "external".to_string(),
        AccountOwner::Suspense => "suspense".to_string(),
        AccountOwner::Fee => "fee".to_string(),
        AccountOwner::Clearing => "clearing".to_string(),
        AccountOwner::Strategy { user, strategy_id } => format!("strategy:{user}:{strategy_id}"),
    }
}

fn bucket_label(bucket: Bucket) -> String {
    match bucket {
        Bucket::Available => "available".to_string(),
        Bucket::Held => "held".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActionRecord {
    at_ms: u64,
    action: String,
    target: Option<u64>,
    result: String,
    error: Option<String>,
    detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActionResponse {
    accepted: bool,
    action: String,
    target: Option<u64>,
    node_id: u64,
    leader_id: Option<u64>,
    term: u64,
    message: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TransferLeaderAction {
    target: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PurgeLogAction {
    #[serde(default)]
    upto: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RebindAction {
    order_id: String,
    engine_id: u64,
    sequence: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelIntentAction {
    order_id: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RejectAmendAction {
    order_id: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReconcileAmendAction {
    order_id: String,
    #[serde(default)]
    engine_id: Option<u64>,
    #[serde(default)]
    sequence: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TargetStatusAction {
    target: u64,
    close_only: bool,
    #[serde(default)]
    reason: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PruneQuarantinedAction {
    /// Ledger target; 0 means every target.
    #[serde(default)]
    target: u64,
    #[serde(default = "default_prune_quarantined_max")]
    max_orders: usize,
    /// Required operator confirmation that the engine has no order for the
    /// unbound quarantined submits. Without it the action refuses to release
    /// their holds.
    #[serde(default)]
    engine_absent: bool,
}

fn default_prune_quarantined_max() -> usize {
    1_024
}

async fn actions(State(state): State<Arc<ConsoleState>>) -> Json<Vec<ActionRecord>> {
    Json(state.recent())
}

async fn transfer_leader(
    State(state): State<Arc<ConsoleState>>,
    headers: HeaderMap,
    Json(body): Json<TransferLeaderAction>,
) -> Response {
    if !action_headers_ok(&headers) {
        return action_error(
            StatusCode::BAD_REQUEST,
            "missing X-Console-Action header or cross-origin request",
        );
    }
    let metrics = state.raft.metrics().borrow_watched().clone();
    if metrics.current_leader != Some(metrics.id) {
        return forward_action(
            &state,
            "/console/api/actions/transfer-leader",
            &body,
            "transfer-leader",
            Some(body.target),
        )
        .await;
    }
    let target = body.target;
    let membership = metrics.membership_config.membership();
    let voter_ids: BTreeSet<_> = membership.voter_ids().collect();
    if target == metrics.id {
        return action_error(StatusCode::BAD_REQUEST, "target must be a different node");
    }
    if !voter_ids.contains(&target) {
        return action_error(
            StatusCode::CONFLICT,
            format!("node {target} is not a voter in the current membership"),
        );
    }
    let target_lag = metrics
        .replication
        .as_ref()
        .and_then(|replication| replication.get(&target))
        .and_then(|matched| matched.as_ref())
        .zip(metrics.last_log_index)
        .map(|(matched, last)| last.saturating_sub(matched.index));
    if let Some(lag) = target_lag
        && lag > 0
    {
        return action_error(
            StatusCode::CONFLICT,
            format!("target node {target} is lagging by {lag} entries"),
        );
    }
    let guard = match state.action_guard().await {
        Ok(guard) => guard,
        Err(()) => {
            return action_error(
                StatusCode::TOO_MANY_REQUESTS,
                "another console action is in progress",
            );
        }
    };
    let result = state.raft.trigger().transfer_leader(target).await;
    let (accepted, message) = match &result {
        Ok(()) => (
            true,
            "leadership transfer accepted; poll the cluster view for the new leader".to_string(),
        ),
        Err(error) => (false, format!("leadership transfer failed: {error}")),
    };
    state.record(ActionRecord {
        at_ms: now_ms(),
        action: "transfer-leader".to_string(),
        target: Some(target),
        result: if accepted { "accepted" } else { "failed" }.to_string(),
        error: (!accepted).then(|| message.clone()),
        detail: None,
    });
    drop(guard);
    action_response(
        accepted,
        "transfer-leader",
        Some(target),
        metrics.id,
        metrics.current_leader,
        metrics.current_term,
        message,
    )
}

async fn snapshot(State(state): State<Arc<ConsoleState>>, headers: HeaderMap) -> Response {
    if !action_headers_ok(&headers) {
        return action_error(
            StatusCode::BAD_REQUEST,
            "missing X-Console-Action header or cross-origin request",
        );
    }
    let metrics = state.raft.metrics().borrow_watched().clone();
    let guard = match state.action_guard().await {
        Ok(guard) => guard,
        Err(()) => {
            return action_error(
                StatusCode::TOO_MANY_REQUESTS,
                "another console action is in progress",
            );
        }
    };
    let result = state.raft.trigger().snapshot().await;
    let (accepted, message) = match &result {
        Ok(()) => (true, "snapshot requested".to_string()),
        Err(error) => (false, format!("snapshot request failed: {error}")),
    };
    state.record(ActionRecord {
        at_ms: now_ms(),
        action: "snapshot".to_string(),
        target: None,
        result: if accepted { "accepted" } else { "failed" }.to_string(),
        error: (!accepted).then(|| message.clone()),
        detail: None,
    });
    drop(guard);
    action_response(
        accepted,
        "snapshot",
        None,
        metrics.id,
        metrics.current_leader,
        metrics.current_term,
        message,
    )
}

async fn purge_log(
    State(state): State<Arc<ConsoleState>>,
    headers: HeaderMap,
    Json(body): Json<PurgeLogAction>,
) -> Response {
    if !action_headers_ok(&headers) {
        return action_error(
            StatusCode::BAD_REQUEST,
            "missing X-Console-Action header or cross-origin request",
        );
    }
    let metrics = state.raft.metrics().borrow_watched().clone();
    let Some(snapshot_log) = metrics.snapshot else {
        return action_error(
            StatusCode::CONFLICT,
            "no snapshot exists; trigger a snapshot and wait for it to complete before purging",
        );
    };
    let upto = body.upto.unwrap_or(snapshot_log.index);
    if upto == 0 {
        return action_error(StatusCode::BAD_REQUEST, "purge index must be positive");
    }
    if upto > snapshot_log.index {
        return action_error(
            StatusCode::BAD_REQUEST,
            format!(
                "cannot purge index {upto}: the current snapshot only covers {}",
                snapshot_log.index
            ),
        );
    }
    let guard = match state.action_guard().await {
        Ok(guard) => guard,
        Err(()) => {
            return action_error(
                StatusCode::TOO_MANY_REQUESTS,
                "another console action is in progress",
            );
        }
    };
    let result = state.raft.trigger().purge_log(upto).await;
    let (accepted, message) = match &result {
        Ok(()) => (true, format!("purge requested through index {upto}")),
        Err(error) => (false, format!("purge request failed: {error}")),
    };
    state.record(ActionRecord {
        at_ms: now_ms(),
        action: "purge-log".to_string(),
        target: None,
        result: if accepted { "accepted" } else { "failed" }.to_string(),
        error: (!accepted).then(|| message.clone()),
        detail: Some(format!("upto={upto}")),
    });
    drop(guard);
    action_response(
        accepted,
        "purge-log",
        None,
        metrics.id,
        metrics.current_leader,
        metrics.current_term,
        message,
    )
}

async fn rebind(
    State(state): State<Arc<ConsoleState>>,
    headers: HeaderMap,
    Json(body): Json<RebindAction>,
) -> Response {
    if !action_headers_ok(&headers) {
        return action_error(
            StatusCode::BAD_REQUEST,
            "missing X-Console-Action header or cross-origin request",
        );
    }
    let order_id = match body.order_id.parse::<u128>() {
        Ok(id) => id,
        Err(error) => {
            return action_error(StatusCode::BAD_REQUEST, format!("invalid orderId: {error}"));
        }
    };
    let metrics = state.raft.metrics().borrow_watched().clone();
    if metrics.current_leader != Some(metrics.id) {
        return forward_action(&state, "/console/api/ledger/rebind", &body, "rebind", None).await;
    }
    let current = state.state_machine.state().await;
    let Some(order) = current.order(order_id) else {
        return action_error(StatusCode::NOT_FOUND, "unknown ledger order intent");
    };
    if order.state.is_terminal() {
        return action_error(
            StatusCode::CONFLICT,
            format!("order {order_id} is already {}", order.state.as_str()),
        );
    }
    drop(current);
    let guard = match state.action_guard().await {
        Ok(guard) => guard,
        Err(()) => {
            return action_error(
                StatusCode::TOO_MANY_REQUESTS,
                "another console action is in progress",
            );
        }
    };
    let command = LedgerCommand::BindOrder {
        order_id,
        engine_id: body.engine_id,
        engine_sequence: body.sequence,
    };
    let result = state.raft.client_write(command).await;
    let (accepted, message) = match &result {
        Ok(_) => (
            true,
            format!(
                "order {order_id} rebound to engine sequence {}",
                body.sequence
            ),
        ),
        Err(error) => (false, format!("rebind failed: {error}")),
    };
    state.record(ActionRecord {
        at_ms: now_ms(),
        action: "rebind".to_string(),
        target: None,
        result: if accepted { "accepted" } else { "failed" }.to_string(),
        error: (!accepted).then(|| message.clone()),
        detail: Some(format!(
            "order={order_id} engine={} sequence={}",
            body.engine_id, body.sequence
        )),
    });
    drop(guard);
    action_response(
        accepted,
        "rebind",
        None,
        metrics.id,
        metrics.current_leader,
        metrics.current_term,
        message,
    )
}

async fn reject_amend(
    State(state): State<Arc<ConsoleState>>,
    headers: HeaderMap,
    Json(body): Json<RejectAmendAction>,
) -> Response {
    if !action_headers_ok(&headers) {
        return action_error(
            StatusCode::BAD_REQUEST,
            "missing X-Console-Action header or cross-origin request",
        );
    }
    let order_id = match body.order_id.parse::<u128>() {
        Ok(id) => id,
        Err(error) => {
            return action_error(StatusCode::BAD_REQUEST, format!("invalid orderId: {error}"));
        }
    };
    let metrics = state.raft.metrics().borrow_watched().clone();
    if metrics.current_leader != Some(metrics.id) {
        return forward_action(
            &state,
            "/console/api/ledger/reject-amend",
            &body,
            "reject-amend",
            None,
        )
        .await;
    }
    let current = state.state_machine.state().await;
    let Some(order) = current.order(order_id) else {
        return action_error(StatusCode::NOT_FOUND, "unknown ledger order intent");
    };
    if order.pending_amend.is_none() {
        return action_error(
            StatusCode::CONFLICT,
            format!("order {order_id} has no pending amend"),
        );
    }
    drop(current);
    let guard = match state.action_guard().await {
        Ok(guard) => guard,
        Err(()) => {
            return action_error(
                StatusCode::TOO_MANY_REQUESTS,
                "another console action is in progress",
            );
        }
    };
    let result = state
        .raft
        .client_write(LedgerCommand::RejectAmend { order_id })
        .await;
    let (accepted, message) = match &result {
        Ok(_) => (
            true,
            format!("pending amend {order_id} rejected and its reserved delta released"),
        ),
        Err(error) => (false, format!("reject amend failed: {error}")),
    };
    state.record(ActionRecord {
        at_ms: now_ms(),
        action: "reject-amend".to_string(),
        target: None,
        result: if accepted { "accepted" } else { "failed" }.to_string(),
        error: (!accepted).then(|| message.clone()),
        detail: Some(format!("order={order_id}")),
    });
    drop(guard);
    action_response(
        accepted,
        "reject-amend",
        None,
        metrics.id,
        metrics.current_leader,
        metrics.current_term,
        message,
    )
}

async fn reconcile_amend(
    State(state): State<Arc<ConsoleState>>,
    headers: HeaderMap,
    Json(body): Json<ReconcileAmendAction>,
) -> Response {
    if !action_headers_ok(&headers) {
        return action_error(
            StatusCode::BAD_REQUEST,
            "missing X-Console-Action header or cross-origin request",
        );
    }
    let order_id = match body.order_id.parse::<u128>() {
        Ok(id) => id,
        Err(error) => {
            return action_error(StatusCode::BAD_REQUEST, format!("invalid orderId: {error}"));
        }
    };
    let metrics = state.raft.metrics().borrow_watched().clone();
    if metrics.current_leader != Some(metrics.id) {
        return forward_action(
            &state,
            "/console/api/ledger/reconcile-amend",
            &body,
            "reconcile-amend",
            None,
        )
        .await;
    }
    let current = state.state_machine.state().await;
    let Some(order) = current.order(order_id) else {
        return action_error(StatusCode::NOT_FOUND, "unknown ledger order intent");
    };
    if order.state.is_terminal() {
        return action_error(
            StatusCode::CONFLICT,
            format!("order {order_id} is already {}", order.state.as_str()),
        );
    }
    if order.pending_amend.is_none() {
        return action_error(
            StatusCode::CONFLICT,
            format!("order {order_id} has no pending amend"),
        );
    }
    let Some(engine_id) = body.engine_id.or(order.engine_id) else {
        return action_error(
            StatusCode::BAD_REQUEST,
            "engineId is required because the intent has no bound engine",
        );
    };
    let Some(sequence) = body.sequence.or(order.engine_sequence) else {
        return action_error(
            StatusCode::BAD_REQUEST,
            "sequence is required because the intent has no bound engine sequence",
        );
    };
    drop(current);
    let guard = match state.action_guard().await {
        Ok(guard) => guard,
        Err(()) => {
            return action_error(
                StatusCode::TOO_MANY_REQUESTS,
                "another console action is in progress",
            );
        }
    };
    let command = LedgerCommand::ReconcileAmend {
        order_id,
        engine_id,
        engine_sequence: sequence,
    };
    let result = state.raft.client_write(command).await;
    let (accepted, message) = match &result {
        Ok(response)
            if matches!(
                &response.data.outcome,
                LedgerOutcome::Rejected { .. } | LedgerOutcome::Empty
            ) =>
        {
            (
                false,
                format!(
                    "reconcile amend {order_id} rejected: {:?}",
                    response.data.outcome
                ),
            )
        }
        Ok(_) => (
            true,
            format!("order {order_id} pending amend confirmed at engine sequence {sequence}"),
        ),
        Err(error) => (false, format!("reconcile amend failed: {error}")),
    };
    state.record(ActionRecord {
        at_ms: now_ms(),
        action: "reconcile-amend".to_string(),
        target: None,
        result: if accepted { "accepted" } else { "failed" }.to_string(),
        error: (!accepted).then(|| message.clone()),
        detail: Some(format!(
            "order={order_id} engine={engine_id} sequence={sequence}"
        )),
    });
    drop(guard);
    action_response(
        accepted,
        "reconcile-amend",
        None,
        metrics.id,
        metrics.current_leader,
        metrics.current_term,
        message,
    )
}

async fn cancel_intent(
    State(state): State<Arc<ConsoleState>>,
    headers: HeaderMap,
    Json(body): Json<CancelIntentAction>,
) -> Response {
    if !action_headers_ok(&headers) {
        return action_error(
            StatusCode::BAD_REQUEST,
            "missing X-Console-Action header or cross-origin request",
        );
    }
    let order_id = match body.order_id.parse::<u128>() {
        Ok(id) => id,
        Err(error) => {
            return action_error(StatusCode::BAD_REQUEST, format!("invalid orderId: {error}"));
        }
    };
    let metrics = state.raft.metrics().borrow_watched().clone();
    if metrics.current_leader != Some(metrics.id) {
        return forward_action(
            &state,
            "/console/api/ledger/cancel-intent",
            &body,
            "cancel-intent",
            None,
        )
        .await;
    }
    let current = state.state_machine.state().await;
    let Some(order) = current.order(order_id) else {
        return action_error(StatusCode::NOT_FOUND, "unknown ledger order intent");
    };
    if order.state.is_terminal() {
        return action_error(
            StatusCode::CONFLICT,
            format!("order {order_id} is already {}", order.state.as_str()),
        );
    }
    drop(current);
    let guard = match state.action_guard().await {
        Ok(guard) => guard,
        Err(()) => {
            return action_error(
                StatusCode::TOO_MANY_REQUESTS,
                "another console action is in progress",
            );
        }
    };
    let result = state
        .raft
        .client_write(LedgerCommand::CancelOrder { order_id })
        .await;
    let (accepted, message) = match &result {
        Ok(_) => (
            true,
            format!("order {order_id} marked cancelled and its remaining hold released"),
        ),
        Err(error) => (false, format!("cancel intent failed: {error}")),
    };
    state.record(ActionRecord {
        at_ms: now_ms(),
        action: "cancel-intent".to_string(),
        target: None,
        result: if accepted { "accepted" } else { "failed" }.to_string(),
        error: (!accepted).then(|| message.clone()),
        detail: Some(format!("order={order_id}")),
    });
    drop(guard);
    action_response(
        accepted,
        "cancel-intent",
        None,
        metrics.id,
        metrics.current_leader,
        metrics.current_term,
        message,
    )
}

async fn target_status(
    State(state): State<Arc<ConsoleState>>,
    headers: HeaderMap,
    Json(body): Json<TargetStatusAction>,
) -> Response {
    if !action_headers_ok(&headers) {
        return action_error(
            StatusCode::BAD_REQUEST,
            "missing X-Console-Action header or cross-origin request",
        );
    }
    let metrics = state.raft.metrics().borrow_watched().clone();
    if metrics.current_leader != Some(metrics.id) {
        return forward_action(
            &state,
            "/console/api/ledger/target-status",
            &body,
            "target-status",
            Some(body.target),
        )
        .await;
    }
    let guard = match state.action_guard().await {
        Ok(guard) => guard,
        Err(()) => {
            return action_error(
                StatusCode::TOO_MANY_REQUESTS,
                "another console action is in progress",
            );
        }
    };
    let result = state
        .raft
        .client_write(LedgerCommand::SetTargetStatus {
            target: body.target,
            close_only: body.close_only,
            reason: body.reason.clone(),
        })
        .await;
    let (accepted, message) = match &result {
        Ok(_) if body.close_only => (true, format!("target {} is close-only", body.target)),
        Ok(_) => (true, format!("target {} is open", body.target)),
        Err(error) => (false, format!("target status failed: {error}")),
    };
    state.record(ActionRecord {
        at_ms: now_ms(),
        action: "target-status".to_string(),
        target: Some(body.target),
        result: if accepted { "accepted" } else { "failed" }.to_string(),
        error: (!accepted).then(|| message.clone()),
        detail: Some(format!(
            "target={} close_only={} reason={}",
            body.target, body.close_only, body.reason
        )),
    });
    drop(guard);
    action_response(
        accepted,
        "target-status",
        Some(body.target),
        metrics.id,
        metrics.current_leader,
        metrics.current_term,
        message,
    )
}

async fn prune_quarantined(
    State(state): State<Arc<ConsoleState>>,
    headers: HeaderMap,
    Json(body): Json<PruneQuarantinedAction>,
) -> Response {
    if !action_headers_ok(&headers) {
        return action_error(
            StatusCode::BAD_REQUEST,
            "missing X-Console-Action header or cross-origin request",
        );
    }
    if !body.engine_absent {
        return action_error(
            StatusCode::BAD_REQUEST,
            "refusing to release quarantined holds without engineAbsent: true; reconcile the engine first",
        );
    }
    let target = body.target;
    let max_orders = body.max_orders.clamp(1, 10_000);
    let metrics = state.raft.metrics().borrow_watched().clone();
    if metrics.current_leader != Some(metrics.id) {
        return forward_action(
            &state,
            "/console/api/ledger/prune-quarantined",
            &body,
            "prune-quarantined",
            Some(target),
        )
        .await;
    }
    let guard = match state.action_guard().await {
        Ok(guard) => guard,
        Err(()) => {
            return action_error(
                StatusCode::TOO_MANY_REQUESTS,
                "another console action is in progress",
            );
        }
    };
    let ids = {
        let current = state.state_machine.state().await;
        current.quarantined_unbound_orders(target, max_orders)
    };
    let mut rejected = 0usize;
    let mut failure = None;
    for chunk in ids.chunks(crate::submit::MAX_BATCH_COMMANDS) {
        let submitted = chunk.len();
        let commands = chunk
            .iter()
            .copied()
            .map(|order_id| LedgerCommand::RejectOrder { order_id })
            .collect();
        match state
            .raft
            .client_write(LedgerCommand::Batch { commands })
            .await
        {
            Ok(response) => {
                let accepted = response
                    .data
                    .batch
                    .iter()
                    .filter(|record| !matches!(&record.outcome, LedgerOutcome::Rejected { .. }))
                    .count();
                rejected += accepted;
                if accepted == 0 {
                    failure = Some(format!(
                        "all {submitted} rejection(s) in the batch were already terminal"
                    ));
                    break;
                }
            }
            Err(error) => {
                failure = Some(format!("rejection batch failed: {error}"));
                break;
            }
        }
    }
    let current = state.state_machine.state().await;
    let (unbound, bound) = current.quarantined_counts(target);
    let terminal_orders = current.stats().terminal_orders;
    drop(current);
    let accepted = failure.is_none();
    let message = match &failure {
        Some(error) => format!(
            "rejected {rejected} unbound quarantined submit(s), then stopped: {error}; {unbound} unbound and {bound} bound/manual record(s) remain"
        ),
        None => format!(
            "rejected {rejected} unbound quarantined submit(s); {unbound} unbound and {bound} bound/manual record(s) remain; terminal retention holds {terminal_orders}"
        ),
    };
    state.record(ActionRecord {
        at_ms: now_ms(),
        action: "prune-quarantined".to_string(),
        target: Some(target),
        result: if accepted { "accepted" } else { "failed" }.to_string(),
        error: failure,
        detail: Some(format!(
            "target={target} max_orders={max_orders} rejected={rejected} unbound_remaining={unbound} bound_remaining={bound}"
        )),
    });
    drop(guard);
    let response = json!({
        "accepted": accepted,
        "action": "prune-quarantined",
        "target": target,
        "nodeId": metrics.id,
        "leaderId": metrics.current_leader,
        "term": metrics.current_term,
        "message": message,
        "rejected": rejected,
        "remainingUnbound": unbound,
        "remainingBound": bound,
        "terminalOrders": terminal_orders,
    });
    if accepted {
        (StatusCode::ACCEPTED, Json(response)).into_response()
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, Json(response)).into_response()
    }
}

async fn forward_action<T: Serialize>(
    state: &ConsoleState,
    path: &str,
    body: &T,
    action: &str,
    target: Option<u64>,
) -> Response {
    let metrics = state.raft.metrics().borrow_watched().clone();
    let Some(leader) = metrics.current_leader else {
        return action_error(StatusCode::CONFLICT, "no cluster leader is known");
    };
    let Some(addr) = metrics
        .membership_config
        .membership()
        .nodes()
        .find(|(id, _)| **id == leader)
        .map(|(_, node)| node.addr.clone())
    else {
        return action_error(
            StatusCode::CONFLICT,
            format!("leader {leader} is not in the current membership"),
        );
    };
    let Some(status) = status_addr_from_raft(&addr, state.status_port_offset).ok() else {
        return action_error(
            StatusCode::BAD_GATEWAY,
            format!("cannot derive the status address for leader {leader}"),
        );
    };
    let body = match serde_json::to_vec(body) {
        Ok(body) => body,
        Err(error) => {
            return action_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("encode action: {error}"),
            );
        }
    };
    let mut stream = match timeout(PEER_TIMEOUT, TcpStream::connect(&status)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            return action_error(
                StatusCode::BAD_GATEWAY,
                format!("connect leader {status}: {error}"),
            );
        }
        Err(_) => {
            return action_error(
                StatusCode::BAD_GATEWAY,
                format!("connect leader {status} timed out"),
            );
        }
    };
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: ledger\r\nContent-Type: application/json\r\nX-Console-Action: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut bytes = request.into_bytes();
    bytes.extend_from_slice(&body);
    if let Err(error) = timeout(PEER_TIMEOUT, stream.write_all(&bytes))
        .await
        .map_err(|_| "write timed out".to_string())
        .and_then(|result| result.map_err(|error| error.to_string()))
    {
        return action_error(
            StatusCode::BAD_GATEWAY,
            format!("write leader {status}: {error}"),
        );
    }
    let mut response = Vec::new();
    if let Err(error) = timeout(PEER_TIMEOUT, stream.read_to_end(&mut response))
        .await
        .map_err(|_| "read timed out".to_string())
        .and_then(|result| result.map_err(|error| error.to_string()))
    {
        return action_error(
            StatusCode::BAD_GATEWAY,
            format!("read leader {status}: {error}"),
        );
    }
    let Some(split) = response.windows(4).position(|window| window == b"\r\n\r\n") else {
        return action_error(
            StatusCode::BAD_GATEWAY,
            format!("malformed response from leader {status}"),
        );
    };
    let head = String::from_utf8_lossy(&response[..split]);
    let code = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .and_then(|code| StatusCode::from_u16(code).ok())
        .unwrap_or(StatusCode::BAD_GATEWAY);
    let body = &response[split + 4..];
    match serde_json::from_slice::<ActionResponse>(body) {
        Ok(response) => (code, Json(response)).into_response(),
        Err(error) => action_error(
            StatusCode::BAD_GATEWAY,
            format!("decode forward to {action} target {target:?}: {error}"),
        ),
    }
}

fn action_headers_ok(headers: &HeaderMap) -> bool {
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    matchengine_service::action_headers_ok_optional_host(
        headers.contains_key(ACTION_HEADER),
        origin,
        host,
    )
}

fn action_error(status: StatusCode, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({
            "accepted": false,
            "error": message.into(),
        })),
    )
        .into_response()
}

fn action_response(
    accepted: bool,
    action: &str,
    target: Option<u64>,
    node_id: u64,
    leader_id: Option<u64>,
    term: u64,
    message: String,
) -> Response {
    let response = ActionResponse {
        accepted,
        action: action.to_string(),
        target,
        node_id,
        leader_id,
        term,
        message,
    };
    if accepted {
        (StatusCode::ACCEPTED, Json(response)).into_response()
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, Json(response)).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_address_is_derived_from_the_raft_port() {
        assert_eq!(
            status_addr_from_raft("ledger-ha-1.ledger-ha-headless:7101", 1).unwrap(),
            "ledger-ha-1.ledger-ha-headless:7102"
        );
        assert_eq!(
            status_addr_from_raft("127.0.0.1:7200", 100).unwrap(),
            "127.0.0.1:7300"
        );
        assert!(status_addr_from_raft("ledger-ha-0", 1).is_err());
    }
}
