//! Optional dedicated Tokio runtime for OpenRaft's core and apply tasks.
//!
//! Every ledger binary serves HTTP/gRPC, workers and Raft from one multi-thread
//! runtime by default. Setting `RAFT_CORE_WORKERS` to a positive integer builds
//! OpenRaft with [`openraft::Raft::build`] and calls [`openraft::Raft::run`] on
//! a dedicated multi-threaded runtime, so RaftCore and the state-machine apply
//! worker do not compete with API, feed or snapshot-timer tasks for workers.
//! Unset or `0` keeps the shared-runtime behavior used by default.

use std::io;
use std::sync::Arc;

use openraft::Config;
use openraft::Raft;
use openraft::RaftTypeConfig;
use openraft::network::NetSnapshot;
use openraft::network::RaftNetworkFactory;
use openraft::storage::RaftLogStorage;
use openraft::storage::RaftStateMachine;
use tokio::sync::oneshot;

/// Caps glibc's per-thread malloc arena count for ledger processes.
///
/// Ledger voters spawn a Tokio worker per host CPU (10 on the OrbStack VM) and
/// glibc otherwise creates up to `8 * CPUs` independent arenas. Snapshot and
/// state rewrites touch each arena, and glibc retains the freed 64 MiB arena
/// heaps for the process lifetime; across the spot/perp/delivery/options
/// voters that pinned ~2.5 GiB of anonymous RSS on a 12 GiB node and pushed it
/// into global OOM. Call this before building the Tokio runtime. Set
/// `MALLOC_ARENA_MAX` to override the two-arena default (glibc-only; no-op on
/// other targets such as macOS test builds).
pub fn limit_glibc_arenas() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        const M_ARENA_MAX: i32 = -8;
        unsafe extern "C" {
            fn mallopt(param: i32, value: i32) -> i32;
        }
        let value = std::env::var("MALLOC_ARENA_MAX")
            .ok()
            .and_then(|raw| raw.parse::<i32>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(2);
        // SAFETY: mallopt(M_ARENA_MAX, n) has scalar arguments and only tunes
        // glibc's allocator; calling it at process startup before worker
        // threads allocate is safe.
        unsafe {
            mallopt(M_ARENA_MAX, value);
        }
    }
}

/// Number of workers for OpenRaft's dedicated runtime from `RAFT_CORE_WORKERS`.
///
/// Unset or `0` returns `None`, keeping Raft on the process runtime. A
/// positive value isolates RaftCore and the state-machine worker.
pub fn core_workers() -> Option<usize> {
    match std::env::var("RAFT_CORE_WORKERS") {
        Ok(value) => parse_core_workers(Some(&value)),
        Err(_) => None,
    }
}

fn parse_core_workers(value: Option<&str>) -> Option<usize> {
    let value = value?;
    match value.parse::<usize>() {
        Ok(0) => None,
        Ok(workers) => Some(workers),
        Err(_) => {
            tracing::warn!(
                value,
                "RAFT_CORE_WORKERS must be a non-negative integer; using the shared runtime"
            );
            None
        }
    }
}

/// Builds a Raft node and optionally starts its dedicated runtime.
pub async fn build_raft<C, SM, N, LS>(
    id: C::NodeId,
    config: Arc<Config>,
    network: N,
    log_store: LS,
    state_machine: SM,
) -> io::Result<(Raft<C, SM>, Option<RaftRuntime>)>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
    N: RaftNetworkFactory<C>,
    N::Network: NetSnapshot<C, SnapshotData = SM::SnapshotData>,
    LS: RaftLogStorage<C>,
{
    let workers = core_workers();
    let raft = if workers.is_some() {
        Raft::build(id, config, network, log_store, state_machine).await
    } else {
        Raft::new(id, config, network, log_store, state_machine).await
    }
    .map_err(|error| io::Error::other(format!("failed to create Raft instance: {error}")))?;
    let runtime = match workers {
        Some(workers) => Some(RaftRuntime::spawn(raft.clone(), workers).await?),
        None => None,
    };
    Ok((raft, runtime))
}

/// A dedicated multi-threaded runtime hosting OpenRaft's tasks.
pub struct RaftRuntime {
    shutdown: Option<oneshot::Sender<()>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl RaftRuntime {
    /// Runs OpenRaft's background tasks on a dedicated runtime with `workers`
    /// worker threads. OpenRaft spawns RaftCore and the state-machine worker
    /// with `tokio::spawn`, so calling `Raft::run` inside this runtime places
    /// both there instead of on the shared process runtime.
    pub async fn spawn<C, SM>(raft: Raft<C, SM>, workers: usize) -> io::Result<Self>
    where
        C: RaftTypeConfig,
        SM: RaftStateMachine<C>,
    {
        tracing::info!(workers, "starting dedicated ledger Raft runtime");
        let (started_tx, started_rx) = oneshot::channel();
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let join = std::thread::Builder::new()
            .name("ledger-raft-core".to_string())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(workers)
                    .thread_name("ledger-raft-worker")
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = started_tx.send(Err(error.to_string()));
                        return;
                    }
                };
                let (stopped_tx, stopped_rx) = std::sync::mpsc::channel();
                runtime.spawn(async move {
                    raft.run();
                    let _ = started_tx.send(Ok(()));
                    let _ = shutdown_rx.await;
                    let _ = stopped_tx.send(());
                });
                // Park this thread until the Raft runtime stops; dropping the
                // runtime outside async avoids the "drop runtime in async
                // context" panic.
                let _ = stopped_rx.recv();
            })
            .map_err(|error| {
                io::Error::other(format!("failed to spawn ledger Raft runtime: {error}"))
            })?;

        match started_rx.await {
            Ok(Ok(())) => Ok(Self {
                shutdown: Some(shutdown_tx),
                join: Some(join),
            }),
            Ok(Err(error)) => {
                let _ = join.join();
                Err(io::Error::other(error))
            }
            Err(error) => {
                let _ = join.join();
                Err(io::Error::other(format!(
                    "ledger Raft runtime failed to start: {error}"
                )))
            }
        }
    }

    /// Stops the dedicated runtime after Raft itself has shut down.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = tokio::task::spawn_blocking(move || join.join()).await;
        }
    }
}

impl Drop for RaftRuntime {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workers_parse_environment_values() {
        assert_eq!(parse_core_workers(None), None);
        assert_eq!(parse_core_workers(Some("0")), None);
        assert_eq!(parse_core_workers(Some("2")), Some(2));
        assert_eq!(parse_core_workers(Some("not-a-number")), None);
    }
}
