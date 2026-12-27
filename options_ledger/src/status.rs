//! Optional HTTP status listener for the options ledger.
//!
//! `/health`, `/ready` and `/metrics` live on `--status-addr`, separate from the
//! gRPC API and Raft ports. The listener is internal-only and inherits the
//! ledger's private-network trust model: it never exposes commands or writes,
//! only Raft/state/submit counters that the Kubernetes probes and Prometheus
//! scrape.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use axum::Json;
use axum::Router;
use axum::extract::Query;
use axum::extract::State;
use axum::http::HeaderName;
use axum::http::HeaderValue;
use axum::http::StatusCode;
use axum::http::header;
use axum::response::IntoResponse;
use axum::response::Response;
use axum::routing::get;
use openraft::Instant;
use openraft::async_runtime::WatchReceiver;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::OptionRaft;
use crate::OptionStateMachine;

const CONSOLE_INDEX: &str = include_str!("../../ledger/web/console-lite/index.html");
const CONSOLE_CSS: &str = include_str!("../../ledger/web/console-lite/app.css");
const CONSOLE_JS: &str = include_str!("../../ledger/web/console-lite/app.js");
const CONSOLE_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; \
                           connect-src 'self'; img-src 'self' data:; base-uri 'none'; \
                           form-action 'self'; frame-ancestors 'none'";

/// Handle returned by [`spawn`]; dropping it leaves the server running.
pub struct StatusHandle {
    pub addr: SocketAddr,
    shutdown: oneshot::Sender<()>,
    join: JoinHandle<io::Result<()>>,
}

impl StatusHandle {
    /// Stops accepting connections and waits for the listener to finish.
    pub async fn shutdown(self) {
        let _ = self.shutdown.send(());
        let _ = self.join.await;
    }
}

struct StatusState {
    raft: OptionRaft,
    state_machine: OptionStateMachine,
    started_at_ms: u64,
}

/// Binds the status listener and serves health, readiness and metrics.
pub async fn spawn(
    raft: OptionRaft,
    state_machine: OptionStateMachine,
    addr: SocketAddr,
) -> io::Result<StatusHandle> {
    let listener = TcpListener::bind(addr).await?;
    let addr = listener.local_addr()?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let state = Arc::new(StatusState {
        raft,
        state_machine,
        started_at_ms: now_ms(),
    });
    let app = Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .route("/metrics", get(metrics))
        .route("/console", get(console_index))
        .route("/console/", get(console_index))
        .route("/console/app.css", get(console_css))
        .route("/console/app.js", get(console_js))
        .route("/console/api/summary", get(console_summary))
        .route("/console/api/lookup", get(console_lookup))
        .with_state(state);

    let join = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });

    Ok(StatusHandle {
        addr,
        shutdown: shutdown_tx,
        join,
    })
}

async fn health(State(state): State<Arc<StatusState>>) -> Response {
    let metrics = state.raft.metrics().borrow_watched().clone();
    if metrics.running_state.is_ok() {
        (StatusCode::OK, "ok\n").into_response()
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "raft stopped\n").into_response()
    }
}

async fn ready(State(state): State<Arc<StatusState>>) -> Response {
    let metrics = state.raft.metrics().borrow_watched().clone();
    let applied = metrics.last_applied.map_or(0, |id| id.index);
    let last = metrics.last_log_index.unwrap_or(0);
    // Readiness is a liveness signal, not an apply barrier: requiring
    // `applied == last` flaps under sustained writes. A running Raft core, a
    // known leader and an applied state machine are the right checks; reads
    // carry a `min_seq` barrier for read-your-writes.
    let ready = metrics.running_state.is_ok()
        && metrics.current_leader.is_some()
        && metrics.last_applied.is_some();
    if ready {
        (
            StatusCode::OK,
            format!("ready applied={applied} last={last}\n"),
        )
            .into_response()
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            format!(
                "not ready leader={:?} applied={applied} last={last} running={}\n",
                metrics.current_leader,
                metrics.running_state.is_ok()
            ),
        )
            .into_response()
    }
}

async fn metrics(State(state): State<Arc<StatusState>>) -> Response {
    let raft = state.raft.metrics().borrow_watched().clone();
    let stats = state.state_machine.stats().await;
    let mut text = String::with_capacity(2048);
    let _ = writeln!(
        text,
        "options_uptime_seconds {}",
        now_ms().saturating_sub(state.started_at_ms) / 1000
    );
    let _ = writeln!(text, "options_raft_term {}", raft.current_term);
    let _ = writeln!(
        text,
        "options_raft_last_log_index {}",
        raft.last_log_index.unwrap_or(0)
    );
    let _ = writeln!(
        text,
        "options_raft_local_committed {}",
        raft.local_committed.map_or(0, |id| id.index)
    );
    let _ = writeln!(
        text,
        "options_raft_cluster_committed {}",
        raft.cluster_committed.map_or(0, |id| id.index)
    );
    let _ = writeln!(
        text,
        "options_raft_last_applied {}",
        raft.last_applied.map_or(0, |id| id.index)
    );
    let _ = writeln!(
        text,
        "options_raft_snapshot_index {}",
        raft.snapshot.map_or(0, |id| id.index)
    );
    let _ = writeln!(
        text,
        "options_raft_purged_index {}",
        raft.purged.map_or(0, |id| id.index)
    );
    let _ = writeln!(
        text,
        "options_raft_leader_id {}",
        raft.current_leader.unwrap_or(0)
    );
    let _ = writeln!(
        text,
        "options_raft_has_leader {}",
        u8::from(raft.current_leader.is_some())
    );
    let _ = writeln!(
        text,
        "options_raft_voters {}",
        raft.membership_config.membership().voter_ids().count()
    );
    let _ = writeln!(text, "options_raft_state{{state=\"{:?}\"}} 1", raft.state);
    if let Some(acked) = &raft.last_quorum_acked {
        let _ = writeln!(
            text,
            "options_raft_quorum_ack_ms {}",
            acked.elapsed().as_millis()
        );
    }
    if let Some(contact) = &raft.last_leader_contact {
        let _ = writeln!(
            text,
            "options_raft_leader_contact_ms {}",
            contact.elapsed().as_millis()
        );
    }
    let snapshot = state.state_machine.snapshot_metrics();
    let _ = writeln!(text, "options_snapshot_count {}", snapshot.snapshots);
    let _ = writeln!(
        text,
        "options_snapshot_last_duration_ms {}",
        snapshot.last_duration_ms
    );
    let _ = writeln!(
        text,
        "options_snapshot_last_clone_us {}",
        snapshot.last_clone_us
    );
    let _ = writeln!(
        text,
        "options_snapshot_last_encode_ms {}",
        snapshot.last_encode_ms
    );
    let _ = writeln!(
        text,
        "options_snapshot_last_write_ms {}",
        snapshot.last_write_ms
    );
    let _ = writeln!(text, "options_snapshot_last_bytes {}", snapshot.last_bytes);
    let _ = writeln!(text, "options_apply_cow_clones {}", snapshot.cow_clones);
    let _ = writeln!(
        text,
        "options_apply_cow_last_us {}",
        snapshot.last_cow_clone_us
    );
    let _ = writeln!(text, "options_state_seq {}", stats.seq);
    let _ = writeln!(text, "options_accounts {}", stats.accounts);
    let _ = writeln!(text, "options_holds {}", stats.holds);
    let _ = writeln!(text, "options_contracts {}", stats.contracts);
    let _ = writeln!(
        text,
        "options_contracts_trading {}",
        stats.contracts_trading
    );
    let _ = writeln!(
        text,
        "options_contracts_close_only {}",
        stats.contracts_close_only
    );
    let _ = writeln!(
        text,
        "options_contracts_expired {}",
        stats.contracts_expired
    );
    let _ = writeln!(
        text,
        "options_contracts_settled {}",
        stats.contracts_settled
    );
    let _ = writeln!(text, "options_positions {}", stats.positions);
    let _ = writeln!(text, "options_orders {}", stats.orders);
    let _ = writeln!(text, "options_settlements {}", stats.settlements);
    let _ = writeln!(
        text,
        "options_settlement_records {}",
        stats.settlement_records
    );
    let _ = writeln!(text, "options_margin_decisions {}", stats.margin_decisions);
    let _ = writeln!(text, "options_liquidations {}", stats.liquidations);
    let _ = writeln!(text, "options_transfer_records {}", stats.transfers);
    let _ = writeln!(
        text,
        "options_reduce_only_excess_fills {}",
        stats.reduce_only_excess_fills
    );
    let _ = writeln!(text, "options_ignored_marks {}", stats.ignored_marks);
    let _ = writeln!(
        text,
        "options_terminal_contract_limit {}",
        crate::state::TERMINAL_CONTRACT_LIMIT
    );
    let _ = writeln!(
        text,
        "options_settlement_record_limit {}",
        crate::state::SETTLEMENT_RECORD_LIMIT
    );
    let _ = writeln!(text, "options_pending_outbox {}", stats.pending_outbox);
    let _ = writeln!(text, "options_outbox_leases {}", stats.outbox_leases);
    let _ = writeln!(text, "options_insurance_pools {}", stats.insurance_pools);
    let _ = writeln!(text, "options_bridge_pending {}", stats.bridge_pending);
    let _ = writeln!(text, "options_bridge_complete {}", stats.bridge_complete);
    let _ = writeln!(text, "options_bridge_failed {}", stats.bridge_failed);
    let _ = writeln!(
        text,
        "options_submit_batches {}",
        crate::submit::SUBMIT_BATCHES.load(Ordering::Relaxed)
    );
    let _ = writeln!(
        text,
        "options_submit_commands {}",
        crate::submit::SUBMIT_COMMANDS.load(Ordering::Relaxed)
    );
    let _ = writeln!(
        text,
        "options_submit_writes {}",
        crate::submit::SUBMIT_WRITES.load(Ordering::Relaxed)
    );
    let _ = writeln!(
        text,
        "options_submit_max_entries {}",
        crate::submit::SUBMIT_MAX_ENTRIES.load(Ordering::Relaxed)
    );
    let _ = writeln!(
        text,
        "options_submit_max_write_commands {}",
        crate::submit::SUBMIT_MAX_WRITE_COMMANDS.load(Ordering::Relaxed)
    );
    let _ = writeln!(
        text,
        "options_await_pending_waits {}",
        crate::api::AWAIT_PENDING_WAITS.load(Ordering::Relaxed)
    );
    let _ = writeln!(
        text,
        "options_await_pending_ready {}",
        crate::api::AWAIT_PENDING_READY.load(Ordering::Relaxed)
    );
    let _ = writeln!(
        text,
        "options_await_pending_timeouts {}",
        crate::api::AWAIT_PENDING_TIMEOUTS.load(Ordering::Relaxed)
    );
    let _ = writeln!(
        text,
        "options_await_pending_wakeups {}",
        crate::api::AWAIT_PENDING_WAKEUPS.load(Ordering::Relaxed)
    );
    let _ = writeln!(
        text,
        "options_wait_orders_waits {}",
        crate::api::WAIT_ORDERS_WAITS.load(Ordering::Relaxed)
    );
    let _ = writeln!(
        text,
        "options_wait_orders_ready {}",
        crate::api::WAIT_ORDERS_READY.load(Ordering::Relaxed)
    );
    let _ = writeln!(
        text,
        "options_wait_orders_timeouts {}",
        crate::api::WAIT_ORDERS_TIMEOUTS.load(Ordering::Relaxed)
    );
    let _ = writeln!(
        text,
        "options_wait_orders_wakeups {}",
        crate::api::WAIT_ORDERS_WAKEUPS.load(Ordering::Relaxed)
    );
    (StatusCode::OK, text).into_response()
}

async fn console_index() -> impl IntoResponse {
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            ),
            (
                HeaderName::from_static("content-security-policy"),
                HeaderValue::from_static(CONSOLE_CSP),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
            (header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY")),
        ],
        CONSOLE_INDEX,
    )
}

async fn console_css() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        CONSOLE_CSS,
    )
}

async fn console_js() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        CONSOLE_JS,
    )
}

fn cluster_value(state: &StatusState) -> Value {
    let metrics = state.raft.metrics().borrow_watched().clone();
    let membership = metrics.membership_config.membership();
    let voters: BTreeSet<_> = membership.voter_ids().collect();
    let nodes: Vec<Value> = membership
        .nodes()
        .map(|(id, node)| {
            json!({
                "id": id,
                "addr": node.addr,
                "voter": voters.contains(id),
            })
        })
        .collect();
    json!({
        "node": metrics.id,
        "leader": metrics.current_leader,
        "voters": voters,
        "nodes": nodes,
    })
}

async fn console_summary(State(state): State<Arc<StatusState>>) -> Json<Value> {
    let metrics = state.raft.metrics().borrow_watched().clone();
    let stats = state.state_machine.stats().await;
    let accounts = state.state_machine.accounts_page(200).await;
    let positions: crate::types::OptionPositionPage =
        state.state_machine.positions_page(None, 200).await;
    let orders = state.state_machine.orders_page(100).await;
    let contracts = state.state_machine.contracts_view().await;
    let settlements = state.state_machine.settlements_view().await;
    let outbox = state.state_machine.pending_outbox(100).await;
    let bridge = state.state_machine.bridge_stats().await;
    let bridge_pending: Vec<crate::types::BridgeTransferView> = state
        .state_machine
        .pending_bridge_transfers(50)
        .await
        .iter()
        .map(crate::types::BridgeTransferView::from)
        .collect();
    let voters: BTreeSet<_> = metrics.membership_config.membership().voter_ids().collect();
    let nodes: Vec<Value> = metrics
        .membership_config
        .membership()
        .nodes()
        .map(|(id, node)| {
            json!({
                "id": id,
                "addr": node.addr,
                "voter": voters.contains(id),
            })
        })
        .collect();
    Json(json!({
        "product": "options",
        "node": {
            "id": metrics.id,
            "state": format!("{:?}", metrics.state),
            "leader": metrics.current_leader,
            "term": metrics.current_term,
            "last_log": metrics.last_log_index,
            "applied": metrics.last_applied.map(|id| id.index),
            "local_committed": metrics.local_committed.map(|id| id.index),
            "cluster_committed": metrics.cluster_committed.map(|id| id.index),
            "snapshot": metrics.snapshot.map(|id| id.index),
            "purged": metrics.purged.map(|id| id.index),
            "nodes": nodes,
            "voters": voters,
        },
        "cluster": cluster_value(&state),
        "stats": stats,
        "accounts": accounts,
        "positions": positions,
        "orders": orders,
        "contracts": contracts,
        "settlements": settlements,
        "outbox": outbox,
        "bridge": { "stats": bridge, "pending": bridge_pending },
        "ts_ms": now_ms(),
    }))
}

#[derive(Deserialize)]
struct LookupQuery {
    key: String,
}

fn bad_key(message: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": message }))).into_response()
}

async fn console_lookup(
    State(state): State<Arc<StatusState>>,
    Query(query): Query<LookupQuery>,
) -> Response {
    let parts: Vec<&str> = query.key.split(':').collect();
    let value = match parts.as_slice() {
        ["stats"] => json!(state.state_machine.stats().await),
        ["cluster"] => cluster_value(&state),
        ["state_hash"] | ["state_digest"] => {
            json!(state.state_machine.state_digest().await)
        }
        ["contract", id] => {
            let Ok(id) = id.parse::<u32>() else {
                return bad_key("invalid contract");
            };
            json!(state.state_machine.contract_view(id).await)
        }
        ["account", user, asset] => {
            let Ok(user) = user.parse::<u64>() else {
                return bad_key("invalid user");
            };
            let Ok(asset) = asset.parse::<u32>() else {
                return bad_key("invalid asset");
            };
            json!(state.state_machine.account_view(user, asset).await)
        }
        ["positions", user] => {
            let Ok(user) = user.parse::<u64>() else {
                return bad_key("invalid user");
            };
            json!(state.state_machine.positions_view(user).await)
        }
        ["position", user, contract] => {
            let Ok(user) = user.parse::<u64>() else {
                return bad_key("invalid user");
            };
            let Ok(contract) = contract.parse::<u32>() else {
                return bad_key("invalid contract");
            };
            json!(state.state_machine.position_view(user, contract).await)
        }
        ["order", id] => {
            let Ok(id) = id.parse::<u128>() else {
                return bad_key("invalid order id");
            };
            json!(state.state_machine.order_view(id).await)
        }
        ["order_by_sequence", target, sequence] => {
            let Ok(target) = target.parse::<u64>() else {
                return bad_key("invalid target");
            };
            let Ok(sequence) = sequence.parse::<u64>() else {
                return bad_key("invalid sequence");
            };
            json!(
                state
                    .state_machine
                    .order_by_sequence(target, sequence)
                    .await
            )
        }
        ["mark", contract] => {
            let Ok(contract) = contract.parse::<u32>() else {
                return bad_key("invalid contract");
            };
            json!(state.state_machine.mark_view(contract).await)
        }
        ["risk_checkpoint", underlying] => {
            let Ok(underlying) = underlying.parse::<u32>() else {
                return bad_key("invalid underlying");
            };
            json!(state.state_machine.risk_checkpoint_view(underlying).await)
        }
        ["risk", user, contract] => {
            let Ok(user) = user.parse::<u64>() else {
                return bad_key("invalid user");
            };
            let Ok(contract) = contract.parse::<u32>() else {
                return bad_key("invalid contract");
            };
            json!(state.state_machine.account_risk(user, contract).await)
        }
        ["contract_risk", contract] => {
            let Ok(contract) = contract.parse::<u32>() else {
                return bad_key("invalid contract");
            };
            json!(state.state_machine.contract_risk(contract).await)
        }
        ["settlement", contract] => {
            let Ok(contract) = contract.parse::<u32>() else {
                return bad_key("invalid contract");
            };
            json!(state.state_machine.settlement_view(contract).await)
        }
        ["settlements", user] => {
            let Ok(user) = user.parse::<u64>() else {
                return bad_key("invalid user");
            };
            json!(state.state_machine.settlements_for_user(user).await)
        }
        ["target", id] => {
            let Ok(id) = id.parse::<u64>() else {
                return bad_key("invalid target");
            };
            json!(state.state_machine.target_status(id).await)
        }
        ["bridge_stats"] => json!(state.state_machine.bridge_stats().await),
        ["pending_outbox"] => json!(state.state_machine.pending_outbox(100).await),
        _ => return bad_key("unsupported read key"),
    };
    Json(json!({ "key": query.key, "value": value })).into_response()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}
