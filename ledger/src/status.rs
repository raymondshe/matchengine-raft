//! Minimal HTTP health/readiness/metrics surface for the ledger.
//!
//! The ledger's client API is gRPC. Kubernetes still needs an HTTP probe it
//! can call without a sidecar, and operators need a text metrics endpoint, so
//! this module serves `/health`, `/ready` and `/metrics` on an optional
//! `--status-addr`. It reads the same OpenRaft metrics the Raft core publishes.

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use openraft::async_runtime::WatchReceiver;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::LedgerRaft;
use crate::LedgerStateMachine;
use crate::LedgerTypeConfig;
use crate::state::LedgerStats;

pub struct StatusHandle {
    pub addr: SocketAddr,
    shutdown: oneshot::Sender<()>,
    join: JoinHandle<io::Result<()>>,
}

impl StatusHandle {
    pub async fn shutdown(self) {
        let _ = self.shutdown.send(());
        let _ = self.join.await;
    }
}

/// Binds the status listener and serves one short-lived HTTP request per
/// connection. A status failure never stops the Raft core.
pub async fn spawn(
    raft: LedgerRaft,
    state_machine: LedgerStateMachine,
    addr: SocketAddr,
) -> io::Result<StatusHandle> {
    let listener = TcpListener::bind(addr).await?;
    let addr = listener.local_addr()?;
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel();

    let join = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => return Ok(()),
                accepted = listener.accept() => {
                    let (stream, _) = accepted?;
                    let raft = raft.clone();
                    let state_machine = state_machine.clone();
                    tokio::spawn(async move {
                        if let Err(error) = serve(stream, raft, state_machine).await {
                            tracing::debug!(%error, "ledger status request failed");
                        }
                    });
                }
            }
        }
    });

    Ok(StatusHandle {
        addr,
        shutdown: shutdown_tx,
        join,
    })
}

async fn serve(
    mut stream: TcpStream,
    raft: LedgerRaft,
    state_machine: LedgerStateMachine,
) -> io::Result<()> {
    let mut buf = [0u8; 4096];
    let read = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf)).await;
    let read = match read {
        Ok(result) => result?,
        Err(_) => return Ok(()),
    };
    if read == 0 {
        return Ok(());
    }
    let request = String::from_utf8_lossy(&buf[..read]);
    let path = request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/");
    let metrics = raft.metrics().borrow_watched().clone();
    let (status, body) = match path {
        "/health" => {
            if metrics.running_state.is_ok() {
                ("200 OK", "ok\n".to_string())
            } else {
                ("503 Service Unavailable", "raft stopped\n".to_string())
            }
        }
        "/ready" => {
            let applied = metrics.last_applied.map_or(0, |id| id.index);
            let last = metrics.last_log_index.unwrap_or(0);
            if metrics.current_leader.is_some() && applied >= last {
                ("200 OK", "ready\n".to_string())
            } else {
                (
                    "503 Service Unavailable",
                    format!("leader=false applied={applied} last={last}\n"),
                )
            }
        }
        "/metrics" => (
            "200 OK",
            metrics_text(&metrics, &state_machine.stats().await),
        ),
        _ => ("404 Not Found", "not found\n".to_string()),
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.shutdown().await?;
    Ok(())
}

fn metrics_text(metrics: &openraft::RaftMetrics<LedgerTypeConfig>, stats: &LedgerStats) -> String {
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
         ledger_outbox_leases {outbox_leases}\n",
        term = metrics.current_term,
        last_log = metrics.last_log_index.unwrap_or(0),
        seq = stats.seq,
        account_rows = stats.account_rows,
        holds = stats.holds,
        orders = stats.orders,
        outbox = stats.outbox,
        outbox_leases = stats.outbox_leases,
    )
}
