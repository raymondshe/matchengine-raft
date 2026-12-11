use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use matchengine_options_ledger::OptionLogStore;
use matchengine_options_ledger::OptionRaft;
use matchengine_options_ledger::OptionStateMachine;
use matchengine_options_ledger::api;
use matchengine_options_ledger::network::grpc::LedgerGrpcNetworkFactory;
use matchengine_options_ledger::network::grpc::MAX_SNAPSHOT_BYTES;
use matchengine_options_ledger::network::grpc::spawn_server_with_snapshot_limit;
use openraft::BasicNode;
use openraft::async_runtime::WatchReceiver;
use tracing::info;
use tracing::warn;

#[derive(Parser, Debug)]
#[command(about = "Raft-replicated options ledger")]
struct Opt {
    /// Raft node id.
    #[arg(long)]
    id: u64,
    /// Option API listen address.
    #[arg(long, default_value = "127.0.0.1:7200")]
    api_addr: SocketAddr,
    /// Raft peer transport listen address.
    #[arg(long, default_value = "127.0.0.1:7201")]
    raft_addr: SocketAddr,
    /// Optional HTTP status/metrics listen address, for example `0.0.0.0:7202`.
    #[arg(long, env = "OPTIONS_STATUS_ADDR")]
    status_addr: Option<SocketAddr>,
    /// Leader API port = leader Raft port - this offset. Omit to use the local
    /// `raft_addr.port() - api_addr.port()` (1 for Kubernetes Raft 7201/API
    /// 7200; 100 for same-host Raft 7200/API 7100). `0` keeps the uniform
    /// API-port fallback.
    #[arg(long, env = "OPTIONS_API_PORT_OFFSET")]
    api_port_offset: Option<u16>,
    /// Root for `<prefix>-<id>/{log,snapshot}`.
    #[arg(long, default_value = "/tmp/matchengine-options-ledger")]
    data_dir: PathBuf,
    /// Directory prefix under `--data-dir`.
    #[arg(long, default_value = "option")]
    instance_prefix: String,
    /// Initialize a fresh cluster from `--members` (or this node if empty).
    #[arg(long)]
    init: bool,
    /// Comma-separated `id=raft_addr` members for `--init`.
    #[arg(long, value_delimiter = ',')]
    members: Vec<String>,
    /// JSON array of contracts to configure once this node is the leader.
    /// Rendered by the Kubernetes control plane and mounted as a ConfigMap.
    #[arg(long)]
    bootstrap_contracts: Option<PathBuf>,
    /// JSON risk policy to configure once this node is the leader.
    #[arg(long)]
    bootstrap_risk_policy: Option<PathBuf>,
    /// Snapshot after this many applied logs.
    #[arg(long, default_value_t = 100_000)]
    snapshot_logs: u64,
    /// Ask Raft for a snapshot on this interval when new entries were applied.
    /// 0 disables the timer; the log-count policy still applies.
    #[arg(long, default_value_t = 30 * 60 * 1000)]
    snapshot_interval_ms: u64,
    /// Maximum received snapshot body in bytes. Raise it for a 1M-position
    /// cell; the default is 256 MiB.
    #[arg(long, default_value_t = MAX_SNAPSHOT_BYTES)]
    max_snapshot_bytes: usize,
    /// Fsync the WAL on every append. The default keeps crash durability.
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    wal_sync: bool,
    /// Fsync every N ms instead of every append. Omitted/0 keeps every-append.
    #[arg(long, env = "OPTIONS_WAL_FSYNC_MS", conflicts_with = "wal_sync")]
    wal_fsync_ms: Option<u64>,
    /// Node-local terminal archive directory. Rows removed by the contract,
    /// settlement, decision or transfer caps are appended to
    /// `<dir>/terminal.jsonl` before they leave replicated state (#56/R3).
    #[arg(long, env = "OPTIONS_ARCHIVE_DIR")]
    archive_dir: Option<PathBuf>,
}

/// True when a new entry has been applied since the last snapshot. The timer
/// uses this so an idle node does not rebuild the same snapshot every tick;
/// this matters now that an idle dispatcher no longer writes claim entries.
fn snapshot_is_due(last_applied: Option<u64>, snapshot: Option<u64>) -> bool {
    last_applied.is_some_and(|applied| applied > snapshot.unwrap_or(0))
}

/// Mirrors the engine's periodic snapshot task. `interval == 0` disables the
/// timer; the log-count policy still applies.
fn spawn_snapshot_timer(
    raft: OptionRaft,
    interval: Duration,
) -> Option<tokio::task::JoinHandle<()>> {
    if interval.is_zero() {
        return None;
    }
    Some(tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let metrics = raft.metrics().borrow_watched().clone();
            let last_applied = metrics.last_applied.map(|id| id.index);
            let snapshot = metrics.snapshot.map(|id| id.index);
            if !snapshot_is_due(last_applied, snapshot) {
                continue;
            }
            match raft.trigger().snapshot().await {
                Ok(()) => info!(
                    last_applied = ?last_applied,
                    snapshot = ?snapshot,
                    "periodic option snapshot requested"
                ),
                Err(error) => {
                    warn!(%error, "periodic option snapshot request failed");
                    return;
                }
            }
        }
    }))
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    let opt = Opt::parse();
    let api_port_offset = opt
        .api_port_offset
        .unwrap_or_else(|| opt.raft_addr.port().saturating_sub(opt.api_addr.port()));
    if opt.api_addr == opt.raft_addr {
        anyhow::bail!("--api-addr and --raft-addr must differ");
    }
    anyhow::ensure!(
        opt.max_snapshot_bytes > 0,
        "--max-snapshot-bytes must be positive"
    );

    let node_dir = opt
        .data_dir
        .join(format!("{}-{}", opt.instance_prefix, opt.id));
    std::fs::create_dir_all(&node_dir).with_context(|| format!("create {}", node_dir.display()))?;
    let fsync = if opt.wal_sync {
        Some(Duration::from_millis(opt.wal_fsync_ms.unwrap_or(0)))
    } else {
        anyhow::ensure!(
            opt.wal_fsync_ms.is_none(),
            "--wal-sync=false conflicts with --wal-fsync-ms"
        );
        None
    };
    let log = OptionLogStore::open_with_segment_size_and_fsync(
        node_dir.join("log"),
        64 * 1024 * 1024,
        fsync,
    )
    .with_context(|| format!("open WAL in {}", node_dir.display()))?;
    log.start_fsync_worker()
        .with_context(|| format!("start WAL fsync task in {}", node_dir.display()))?;
    let state_machine =
        OptionStateMachine::open_with_archive(node_dir.join("snapshot"), opt.archive_dir.clone())
            .with_context(|| format!("open snapshot in {}", node_dir.display()))?;

    let config = openraft::Config {
        cluster_name: "options-ledger".to_string(),
        election_timeout_min: 1500,
        election_timeout_max: 3000,
        heartbeat_interval: 500,
        heartbeat_min_interval: Some(500),
        enable_pre_vote: Some(true),
        snapshot_policy: openraft::SnapshotPolicy::LogsSinceLast(opt.snapshot_logs),
        ..Default::default()
    };
    let config = Arc::new(config.validate().context("validate Raft config")?);
    let raft = openraft::Raft::new(
        opt.id,
        config,
        LedgerGrpcNetworkFactory::new(opt.id),
        log,
        state_machine.clone(),
    )
    .await
    .context("create Raft node")?;

    let snapshot_task = spawn_snapshot_timer(
        raft.clone(),
        Duration::from_millis(opt.snapshot_interval_ms),
    );
    let raft_server =
        spawn_server_with_snapshot_limit(raft.clone(), opt.raft_addr, opt.max_snapshot_bytes)
            .await
            .context("serve Raft transport")?;
    let api_server = api::spawn_at(
        raft.clone(),
        state_machine.clone(),
        opt.api_addr,
        api_port_offset,
    )
    .await
    .context("serve option ledger API")?;
    let status_server = match opt.status_addr {
        Some(addr) => Some(
            matchengine_options_ledger::status::spawn(raft.clone(), state_machine.clone(), addr)
                .await
                .context("serve option ledger status")?,
        ),
        None => None,
    };

    println!(
        "options-ledger id={} api={} raft={} status={:?} data={} snapshot_interval={}ms max_snapshot={}B",
        opt.id,
        api_server.addr,
        raft_server.addr,
        status_server.as_ref().map(|server| server.addr),
        node_dir.display(),
        opt.snapshot_interval_ms,
        opt.max_snapshot_bytes
    );

    if opt.init {
        let mut members = BTreeMap::new();
        if opt.members.is_empty() {
            members.insert(opt.id, BasicNode::new(opt.raft_addr.to_string()));
        } else {
            for entry in &opt.members {
                let (id, addr) = entry
                    .split_once('=')
                    .with_context(|| format!("invalid --members entry {entry:?}"))?;
                let id = id
                    .parse::<u64>()
                    .with_context(|| format!("invalid member id in {entry:?}"))?;
                members.insert(id, BasicNode::new(addr.to_string()));
            }
        }
        if raft
            .is_initialized()
            .await
            .context("read option raft state")?
        {
            println!("options-ledger already initialized; keeping durable membership");
        } else {
            raft.initialize(members)
                .await
                .context("initialize option cluster")?;
            println!(
                "options-ledger initialized with {} voters",
                opt.members.len().max(1)
            );
        }
    }

    if opt.bootstrap_contracts.is_some() || opt.bootstrap_risk_policy.is_some() {
        // Fail fast on a malformed startup file, then watch it for the life of
        // the process. The leader reconciles only missing/changed entries, so a
        // daily listing does not roll the ledger (#56/D2).
        if let Some(path) = &opt.bootstrap_contracts {
            let contracts = matchengine_options_ledger::bootstrap::load(path)?;
            info!(
                contracts = contracts.len(),
                path = %path.display(),
                "watching bootstrap contracts for changes"
            );
        }
        if let Some(path) = &opt.bootstrap_risk_policy {
            let policy = matchengine_options_ledger::bootstrap::load_risk_policy(path)?;
            info!(
                underlying = policy.underlying_id,
                path = %path.display(),
                "watching the bootstrap risk policy for changes"
            );
        }
        tokio::spawn(matchengine_options_ledger::bootstrap::watch(
            raft.clone(),
            opt.id,
            state_machine.clone(),
            opt.bootstrap_contracts.clone(),
            opt.bootstrap_risk_policy.clone(),
        ));
    }

    matchengine_options_ledger::shutdown_signal().await;
    let shutdown_started = std::time::Instant::now();
    println!("options-ledger shutting down");
    // A dispatcher/ingestor channel, a scrape keep-alive or a peer's
    // AppendStream must not hold the process open for the whole termination
    // grace period. Signal graceful shutdown, then cap each wait; the Raft
    // shutdown below is the durable drain.
    if let Some(status) = status_server {
        let _ = tokio::time::timeout(Duration::from_millis(250), status.shutdown()).await;
    }
    if let Some(task) = snapshot_task {
        task.abort();
    }
    let _ = tokio::time::timeout(Duration::from_millis(250), api_server.shutdown()).await;
    let raft_started = std::time::Instant::now();
    raft.shutdown().await.context("shutdown Raft")?;
    let raft_ms = raft_started.elapsed().as_millis();
    let _ = tokio::time::timeout(Duration::from_millis(250), raft_server.shutdown()).await;
    println!(
        "options-ledger stopped in {}ms (raft {}ms)",
        shutdown_started.elapsed().as_millis(),
        raft_ms
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::snapshot_is_due;

    #[test]
    fn periodic_snapshot_skips_idle_and_fires_after_a_new_apply() {
        assert!(!snapshot_is_due(None, None));
        assert!(snapshot_is_due(Some(10), None));
        assert!(snapshot_is_due(Some(10), Some(9)));
        assert!(!snapshot_is_due(Some(10), Some(10)));
        assert!(!snapshot_is_due(Some(10), Some(11)));
    }
}
