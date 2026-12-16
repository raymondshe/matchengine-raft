//! Optional metrics/health listener for the generic ledger ingestor worker.
//!
//! The ledger voter's console `/metrics` reports replicated state (cursors,
//! target gates, outbox). The ingestor is a separate process, so its retry,
//! grace, close-only latch and cursor-lag counters need their own scrape
//! endpoint. `--status-addr` serves `/health`, `/ready` and `/metrics` from a
//! shared [`IngestSnapshot`] updated by the worker after every page/attempt.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

use axum::Router;
use axum::extract::State;
use axum::response::IntoResponse;
use axum::response::Response;
use axum::routing::get;
use matchengine_raft::match_result::EventId;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::ingest::IngestStats;

/// Point-in-time ingestor state shared with the status listener.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IngestSnapshot {
    pub target: u64,
    pub engine_id: u64,
    pub stats: IngestStats,
    pub cursor: Option<EventId>,
    pub engine_tail: Option<EventId>,
    pub stalled: bool,
    pub stall_elapsed_ms: u64,
    pub stall_attempts: u64,
    pub grace_remaining_ms: u64,
}

pub type SharedIngestSnapshot = Arc<Mutex<IngestSnapshot>>;

impl IngestSnapshot {
    /// Prometheus text exposition for the ingestor process.
    pub fn prometheus_text(&self, lease_held: bool) -> String {
        let stats = &self.stats;
        let cursor_log = self.cursor.map_or(0, |cursor| cursor.log_index);
        let cursor_ordinal = self.cursor.map_or(0, |cursor| cursor.ordinal);
        let cursor_present = u8::from(self.cursor.is_some());
        let tail_log = self.engine_tail.map_or(0, |tail| tail.log_index);
        let tail_ordinal = self.engine_tail.map_or(0, |tail| tail.ordinal);
        format!(
            "# TYPE ledger_ingest_target_info gauge\n\
             ledger_ingest_target_info{{target=\"{target}\",engine=\"{engine}\"}} 1\n\
             # TYPE ledger_ingest_lease_held gauge\n\
             ledger_ingest_lease_held {lease}\n\
             # TYPE ledger_ingest_pages_total counter\n\
             ledger_ingest_pages_total {pages}\n\
             # TYPE ledger_ingest_events_total counter\n\
             ledger_ingest_events_total {events}\n\
             # TYPE ledger_ingest_applied_total counter\n\
             ledger_ingest_applied_total {applied}\n\
             # TYPE ledger_ingest_skipped_total counter\n\
             ledger_ingest_skipped_total {skipped}\n\
             # TYPE ledger_ingest_failures_total counter\n\
             ledger_ingest_failures_total {failures}\n\
             # TYPE ledger_ingest_unknown_sequence_retries_total counter\n\
             ledger_ingest_unknown_sequence_retries_total {unknown_sequence_retries}\n\
             # TYPE ledger_ingest_unknown_sequence_grace_expired_total counter\n\
             ledger_ingest_unknown_sequence_grace_expired_total {unknown_sequence_grace_expired}\n\
             # TYPE ledger_ingest_amend_pending_retries_total counter\n\
             ledger_ingest_amend_pending_retries_total {amend_pending_retries}\n\
             # TYPE ledger_ingest_amend_pending_grace_expired_total counter\n\
             ledger_ingest_amend_pending_grace_expired_total {amend_pending_grace_expired}\n\
             # TYPE ledger_ingest_close_only_publishes_total counter\n\
             ledger_ingest_close_only_publishes_total {close_only_publishes}\n\
             # TYPE ledger_ingest_close_only_publish_failures_total counter\n\
             ledger_ingest_close_only_publish_failures_total {close_only_publish_failures}\n\
             # TYPE ledger_ingest_close_only gauge\n\
             ledger_ingest_close_only {close_only}\n\
             # TYPE ledger_ingest_stalled gauge\n\
             ledger_ingest_stalled {stalled}\n\
             # TYPE ledger_ingest_stall_attempts gauge\n\
             ledger_ingest_stall_attempts {stall_attempts}\n\
             # TYPE ledger_ingest_stall_ms gauge\n\
             ledger_ingest_stall_ms {stall_elapsed_ms}\n\
             # TYPE ledger_ingest_grace_remaining_ms gauge\n\
             ledger_ingest_grace_remaining_ms {grace_remaining_ms}\n\
             # TYPE ledger_ingest_stall_warnings_total counter\n\
             ledger_ingest_stall_warnings_total {stall_warnings}\n\
             # TYPE ledger_ingest_suppressed_stall_logs_total counter\n\
             ledger_ingest_suppressed_stall_logs_total {suppressed_stall_logs}\n\
             # TYPE ledger_ingest_stall_recoveries_total counter\n\
             ledger_ingest_stall_recoveries_total {stall_recoveries}\n\
             # TYPE ledger_ingest_standby_polls_total counter\n\
             ledger_ingest_standby_polls_total {standby_polls}\n\
             # TYPE ledger_ingest_cursor_present gauge\n\
             ledger_ingest_cursor_present {cursor_present}\n\
             # TYPE ledger_ingest_cursor_log_index gauge\n\
             ledger_ingest_cursor_log_index {cursor_log}\n\
             # TYPE ledger_ingest_cursor_ordinal gauge\n\
             ledger_ingest_cursor_ordinal {cursor_ordinal}\n\
             # TYPE ledger_ingest_engine_tail_log_index gauge\n\
             ledger_ingest_engine_tail_log_index {tail_log}\n\
             # TYPE ledger_ingest_engine_tail_ordinal gauge\n\
             ledger_ingest_engine_tail_ordinal {tail_ordinal}\n\
             # TYPE ledger_ingest_cursor_lag_logs gauge\n\
             ledger_ingest_cursor_lag_logs {cursor_lag_logs}\n\
             # TYPE ledger_ingest_has_more gauge\n\
             ledger_ingest_has_more {has_more}\n",
            target = self.target,
            engine = self.engine_id,
            lease = u8::from(lease_held),
            pages = stats.pages,
            events = stats.events,
            applied = stats.applied,
            skipped = stats.skipped,
            failures = stats.failures,
            unknown_sequence_retries = stats.unknown_sequence_retries,
            unknown_sequence_grace_expired = stats.unknown_sequence_grace_expired,
            amend_pending_retries = stats.amend_pending_retries,
            amend_pending_grace_expired = stats.amend_pending_grace_expired,
            close_only_publishes = stats.close_only_publishes,
            close_only_publish_failures = stats.close_only_publish_failures,
            close_only = u8::from(stats.close_only_active),
            stalled = u8::from(self.stalled),
            stall_attempts = self.stall_attempts,
            stall_elapsed_ms = self.stall_elapsed_ms,
            grace_remaining_ms = self.grace_remaining_ms,
            stall_warnings = stats.stall_warnings,
            suppressed_stall_logs = stats.suppressed_stall_logs,
            stall_recoveries = stats.stall_recoveries,
            standby_polls = stats.standby_polls,
            cursor_present = cursor_present,
            cursor_log = cursor_log,
            cursor_ordinal = cursor_ordinal,
            tail_log = tail_log,
            tail_ordinal = tail_ordinal,
            cursor_lag_logs = stats.cursor_lag_logs,
            has_more = u8::from(stats.has_more),
        )
    }
}

pub struct IngestStatusHandle {
    pub addr: SocketAddr,
    shutdown: oneshot::Sender<()>,
    join: JoinHandle<io::Result<()>>,
}

impl IngestStatusHandle {
    pub async fn shutdown(self) {
        let _ = self.shutdown.send(());
        let _ = self.join.await;
    }
}

#[derive(Clone)]
struct AppState {
    snapshot: SharedIngestSnapshot,
    lease_held: Arc<AtomicBool>,
}

fn router(snapshot: SharedIngestSnapshot, lease_held: Arc<AtomicBool>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .route("/metrics", get(metrics))
        .with_state(AppState {
            snapshot,
            lease_held,
        })
}

async fn health() -> Response {
    (axum::http::StatusCode::OK, "ok\n").into_response()
}

async fn ready(State(state): State<AppState>) -> Response {
    let lease_held = state.lease_held.load(Ordering::Acquire);
    (
        axum::http::StatusCode::OK,
        format!("ready lease_held={}\n", u8::from(lease_held)),
    )
        .into_response()
}

async fn metrics(State(state): State<AppState>) -> Response {
    let snapshot = state
        .snapshot
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let lease_held = state.lease_held.load(Ordering::Acquire);
    (
        axum::http::StatusCode::OK,
        snapshot.prometheus_text(lease_held),
    )
        .into_response()
}

/// Binds the optional ingestor status listener and serves health/readiness and
/// Prometheus metrics.
pub async fn spawn(
    addr: SocketAddr,
    snapshot: SharedIngestSnapshot,
    lease_held: Arc<AtomicBool>,
) -> io::Result<IngestStatusHandle> {
    let listener = TcpListener::bind(addr).await?;
    let addr = listener.local_addr()?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let app = router(snapshot, lease_held);
    let join = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });
    Ok(IngestStatusHandle {
        addr,
        shutdown: shutdown_tx,
        join,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn status_listener_serves_health_and_prometheus_metrics() {
        let snapshot = SharedIngestSnapshot::default();
        {
            let mut state = snapshot.lock().unwrap();
            state.target = 1;
            state.engine_id = 0;
            state.stats = IngestStats {
                pages: 7,
                events: 21,
                applied: 20,
                skipped: 1,
                failures: 4,
                unknown_sequence_retries: 3,
                close_only_publishes: 1,
                close_only_active: true,
                stall_warnings: 1,
                suppressed_stall_logs: 3,
                stall_recoveries: 2,
                cursor_lag_logs: 12,
                ..IngestStats::default()
            };
            state.cursor = Some(EventId {
                log_index: 100,
                ordinal: 0,
            });
            state.engine_tail = Some(EventId {
                log_index: 112,
                ordinal: 2,
            });
            state.stalled = true;
            state.stall_elapsed_ms = 1500;
            state.stall_attempts = 4;
            state.grace_remaining_ms = 250;
        }
        let owned = Arc::new(AtomicBool::new(true));
        let status = spawn("127.0.0.1:0".parse().unwrap(), snapshot, owned)
            .await
            .unwrap();
        let base = format!("http://{}", status.addr);
        assert_eq!(
            reqwest::get(format!("{base}/health"))
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
            "ok\n"
        );
        assert!(
            reqwest::get(format!("{base}/ready"))
                .await
                .unwrap()
                .text()
                .await
                .unwrap()
                .contains("lease_held=1")
        );
        let metrics = reqwest::get(format!("{base}/metrics"))
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(metrics.contains("ledger_ingest_pages_total 7"), "{metrics}");
        assert!(
            metrics.contains("ledger_ingest_unknown_sequence_retries_total 3"),
            "{metrics}"
        );
        assert!(metrics.contains("ledger_ingest_close_only 1"), "{metrics}");
        assert!(metrics.contains("ledger_ingest_stalled 1"), "{metrics}");
        assert!(
            metrics.contains("ledger_ingest_grace_remaining_ms 250"),
            "{metrics}"
        );
        assert!(
            metrics.contains("ledger_ingest_cursor_lag_logs 12"),
            "{metrics}"
        );
        assert!(metrics.contains("ledger_ingest_lease_held 1"), "{metrics}");
        assert!(
            metrics.contains("ledger_ingest_target_info{target=\"1\",engine=\"0\"} 1"),
            "{metrics}"
        );
        status.shutdown().await;
    }
}
