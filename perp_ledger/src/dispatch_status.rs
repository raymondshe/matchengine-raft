//! Optional HTTP status/metrics listener for the perp outbox dispatcher.
//!
//! The ledger voter's `/metrics` reports replicated state, while the
//! dispatcher is a separate process. This listener exposes the dispatcher's
//! per-reason rejection counters (including the expected crossing rejections
//! that stay at INFO) plus the ordinary scan/dispatch/failure counters.

use std::fmt::Write as _;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::Mutex;

use axum::Router;
use axum::extract::State;
use axum::response::IntoResponse;
use axum::routing::get;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::dispatch::DispatchStats;

/// Point-in-time dispatcher state shared with the status listener.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DispatchSnapshot {
    pub worker: u64,
    pub cell: u32,
    pub stats: DispatchStats,
}

pub type SharedDispatchSnapshot = Arc<Mutex<DispatchSnapshot>>;

impl DispatchSnapshot {
    /// Prometheus text exposition for the dispatcher process.
    pub fn prometheus_text(&self) -> String {
        let stats = &self.stats;
        let mut text = String::with_capacity(2048);
        let _ = writeln!(
            text,
            "# TYPE perp_dispatcher_info gauge\nperp_dispatcher_info{{worker=\"{}\",cell=\"{}\"}} 1",
            self.worker, self.cell
        );
        let counters: [(&str, u64); 14] = [
            ("perp_dispatcher_scanned_total", stats.scanned),
            ("perp_dispatcher_submitted_total", stats.submitted),
            ("perp_dispatcher_cancelled_total", stats.cancelled),
            ("perp_dispatcher_amended_total", stats.amended),
            ("perp_dispatcher_rejected_total", stats.rejected),
            (
                "perp_dispatcher_rejected_unexpected_total",
                stats.rejected_unexpected,
            ),
            (
                "perp_dispatcher_rejected_amend_would_cross_total",
                stats.rejected_amend_would_cross,
            ),
            (
                "perp_dispatcher_rejected_post_only_would_cross_total",
                stats.rejected_post_only_would_cross,
            ),
            ("perp_dispatcher_failures_total", stats.failures),
            ("perp_dispatcher_batches_total", stats.batches),
            ("perp_dispatcher_await_waits_total", stats.await_waits),
            ("perp_dispatcher_await_ready_total", stats.await_ready),
            ("perp_dispatcher_await_timeouts_total", stats.await_timeouts),
            ("perp_dispatcher_await_errors_total", stats.await_errors),
        ];
        for (name, value) in counters {
            let _ = writeln!(text, "# TYPE {name} counter\n{name} {value}");
        }
        text
    }
}

pub struct DispatchStatusHandle {
    pub addr: SocketAddr,
    shutdown: oneshot::Sender<()>,
    join: JoinHandle<io::Result<()>>,
}

impl DispatchStatusHandle {
    pub async fn shutdown(self) {
        let _ = self.shutdown.send(());
        let _ = self.join.await;
    }
}

fn router(snapshot: SharedDispatchSnapshot) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .route("/metrics", get(metrics))
        .with_state(snapshot)
}

async fn health() -> impl IntoResponse {
    (axum::http::StatusCode::OK, "ok\n")
}

async fn ready() -> impl IntoResponse {
    (axum::http::StatusCode::OK, "ready\n")
}

async fn metrics(State(snapshot): State<SharedDispatchSnapshot>) -> impl IntoResponse {
    let snapshot = *snapshot
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    (axum::http::StatusCode::OK, snapshot.prometheus_text())
}

/// Binds the optional dispatcher status listener and serves health, readiness
/// and Prometheus metrics.
pub async fn spawn(
    addr: SocketAddr,
    snapshot: SharedDispatchSnapshot,
) -> io::Result<DispatchStatusHandle> {
    let listener = TcpListener::bind(addr).await?;
    let addr = listener.local_addr()?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let app = router(snapshot);
    let join = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });
    Ok(DispatchStatusHandle {
        addr,
        shutdown: shutdown_tx,
        join,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prometheus_text_exposes_reason_counters() {
        let snapshot = DispatchSnapshot {
            worker: 7,
            cell: 2,
            stats: DispatchStats {
                scanned: 11,
                submitted: 3,
                cancelled: 2,
                amended: 4,
                rejected: 5,
                rejected_unexpected: 1,
                rejected_amend_would_cross: 3,
                rejected_post_only_would_cross: 1,
                failures: 6,
                batches: 2,
                await_waits: 9,
                await_ready: 7,
                await_timeouts: 8,
                await_errors: 1,
            },
        };
        let text = snapshot.prometheus_text();
        assert!(text.contains("perp_dispatcher_info{worker=\"7\",cell=\"2\"} 1"));
        assert!(text.contains("perp_dispatcher_scanned_total 11"));
        assert!(text.contains("perp_dispatcher_rejected_total 5"));
        assert!(text.contains("perp_dispatcher_rejected_unexpected_total 1"));
        assert!(text.contains("perp_dispatcher_rejected_amend_would_cross_total 3"));
        assert!(text.contains("perp_dispatcher_rejected_post_only_would_cross_total 1"));
        assert!(text.contains("perp_dispatcher_failures_total 6"));
        assert!(text.contains("perp_dispatcher_await_errors_total 1"));
    }

    #[tokio::test]
    async fn status_listener_serves_health_ready_and_metrics() {
        let snapshot = SharedDispatchSnapshot::default();
        {
            let mut state = snapshot.lock().unwrap();
            state.worker = 9;
            state.stats.rejected_amend_would_cross = 2;
            state.stats.rejected_post_only_would_cross = 3;
        }
        let status = spawn("127.0.0.1:0".parse().unwrap(), snapshot)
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
        assert_eq!(
            reqwest::get(format!("{base}/ready"))
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
            "ready\n"
        );
        let metrics = reqwest::get(format!("{base}/metrics"))
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(
            metrics.contains("perp_dispatcher_rejected_amend_would_cross_total 2"),
            "{metrics}"
        );
        assert!(
            metrics.contains("perp_dispatcher_rejected_post_only_would_cross_total 3"),
            "{metrics}"
        );
        status.shutdown().await;
    }
}
