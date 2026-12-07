//! Optional HTTP status and operational-console listener for the ledger.
//!
//! `/health`, `/ready` and `/metrics` stay on the optional `--status-addr`;
//! the embedded `/console/` UI and its JSON API share the same listener. The
//! console is internal-only and inherits the ledger's private-network trust
//! model.

use std::io;
use std::net::SocketAddr;

use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::LedgerRaft;
use crate::LedgerStateMachine;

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

/// Binds the status listener and serves health, metrics and the console.
pub async fn spawn(
    raft: LedgerRaft,
    state_machine: LedgerStateMachine,
    addr: SocketAddr,
    status_port_offset: u16,
) -> io::Result<StatusHandle> {
    let listener = TcpListener::bind(addr).await?;
    let addr = listener.local_addr()?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let app = crate::console::router(
        raft,
        state_machine,
        crate::console::now_ms(),
        status_port_offset,
    );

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
