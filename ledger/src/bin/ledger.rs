use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use matchengine_ledger::LedgerLogStore;
use matchengine_ledger::LedgerStateMachine;
use matchengine_ledger::api;
use matchengine_ledger::ingest::GrpcEventSource;
use matchengine_ledger::ingest::IngestConfig;
use matchengine_ledger::ingest::Ingestor;
use matchengine_ledger::ingest::RaftLedgerSink;
use matchengine_ledger::network::grpc::LedgerGrpcNetworkFactory;
use matchengine_ledger::network::grpc::spawn_server;
use matchengine_ledger_kit::runtime::build_raft;
use openraft::BasicNode;

#[derive(Parser, Debug)]
#[command(about = "Raft-replicated in-memory asset ledger")]
struct Opt {
    /// Raft node id.
    #[arg(long)]
    id: u64,
    /// Ledger API listen address.
    #[arg(long, default_value = "127.0.0.1:7000")]
    api_addr: SocketAddr,
    /// Raft peer transport listen address.
    #[arg(long, default_value = "127.0.0.1:7001")]
    raft_addr: SocketAddr,
    /// Leader API port = leader Raft port - this offset. Omit to use the local
    /// `raft_addr.port() - api_addr.port()` (1 for Kubernetes Raft 7101/API
    /// 7100; 100 for same-host Raft 7200/API 7100). `0` keeps the uniform
    /// API-port fallback.
    #[arg(long, env = "LEDGER_API_PORT_OFFSET")]
    api_port_offset: Option<u16>,
    /// Optional HTTP status/metrics listen address, for example `0.0.0.0:7002`.
    #[arg(long, env = "LEDGER_STATUS_ADDR")]
    status_addr: Option<SocketAddr>,
    /// Leader status port = leader Raft port + this offset. Omit to use the
    /// local `status_addr.port() - raft_addr.port()` (1 for Kubernetes Raft
    /// 7101/status 7102; 100 for same-host Raft 7200/status 7300).
    #[arg(long, env = "LEDGER_STATUS_PORT_OFFSET")]
    status_port_offset: Option<u16>,
    /// Root for `<prefix>-<id>/{log,snapshot}`.
    #[arg(long, default_value = "/tmp/matchengine-ledger")]
    data_dir: PathBuf,
    /// Directory prefix under `--data-dir`.
    #[arg(long, default_value = "ledger")]
    instance_prefix: String,
    /// Initialize a fresh cluster from `--members` (or this node if empty).
    #[arg(long)]
    init: bool,
    /// Comma-separated `id=raft_addr` members for `--init`.
    #[arg(long, value_delimiter = ',')]
    members: Vec<String>,
    /// Snapshot after this many applied logs.
    #[arg(long, default_value_t = 100_000)]
    snapshot_logs: u64,
    /// Fsync the ledger WAL on every append. Set `false` only for a
    /// deliberately non-durable lab run; the default keeps crash durability.
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    wal_sync: bool,
    /// Fsync the ledger WAL every N ms instead of on every append. Omitted or
    /// `0` keeps the durable every-append default; a positive value bounds the
    /// crash window to N ms and removes the per-append fsync wait.
    #[arg(long, env = "LEDGER_WAL_FSYNC_MS", conflicts_with = "wal_sync")]
    wal_fsync_ms: Option<u64>,
    /// Optional CL1 engine event source, for example 127.0.0.1:21001.
    #[arg(long)]
    engine_addr: Option<String>,
    /// Raft node id used by the engine client.
    #[arg(long, default_value_t = 1)]
    engine_id: u64,
    /// Ledger target id for the ingested engine/symbol.
    #[arg(long, default_value_t = 1)]
    target: u64,
    /// Engine event page size (1..=1000).
    #[arg(long, default_value_t = 1000)]
    ingest_page_limit: usize,
    /// Idle wait per engine event request in milliseconds (0..=1000).
    #[arg(long, default_value_t = 250)]
    ingest_idle_ms: u64,
    /// User-ID range owned by this shard (`from:to`, half-open; omit `to` or
    /// use `max` for an unbounded end). Repeat for pinned users or carve-outs.
    /// Omit on a single-shard deployment.
    #[arg(long = "user-range")]
    user_ranges: Vec<String>,
}

fn main() -> anyhow::Result<()> {
    matchengine_ledger_kit::runtime::limit_glibc_arenas();
    matchengine_service::spawn_glibc_heap_trimmer(std::time::Duration::from_secs(30));
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run())
}

async fn run() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    let opt = Opt::parse();
    let api_port_offset = opt
        .api_port_offset
        .unwrap_or_else(|| opt.raft_addr.port().saturating_sub(opt.api_addr.port()));
    let status_port_offset = opt.status_port_offset.unwrap_or_else(|| {
        opt.status_addr.map_or(1, |status| {
            status.port().saturating_sub(opt.raft_addr.port())
        })
    });
    if opt.api_addr == opt.raft_addr {
        anyhow::bail!("--api-addr and --raft-addr must differ");
    }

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
    let log = LedgerLogStore::open_with_segment_size_and_fsync(
        node_dir.join("log"),
        64 * 1024 * 1024,
        fsync,
    )
    .with_context(|| format!("open WAL in {}", node_dir.display()))?;
    log.start_fsync_worker()
        .with_context(|| format!("start WAL fsync task in {}", node_dir.display()))?;
    let state_machine = LedgerStateMachine::open(node_dir.join("snapshot"))
        .with_context(|| format!("open snapshot in {}", node_dir.display()))?;

    let config = openraft::Config {
        cluster_name: "ledger".to_string(),
        // Same production profile as the engine: a 500 ms heartbeat with a
        // 500 ms minimum gap and 1.5-3 s elections. openraft requires
        // `heartbeat_interval + heartbeat_min_interval + tick <
        // election_timeout_min`, so the short 300 ms election window used by
        // the unit tests cannot carry `heartbeat_min_interval`.
        election_timeout_min: 1500,
        election_timeout_max: 3000,
        heartbeat_interval: 500,
        heartbeat_min_interval: Some(500),
        enable_pre_vote: Some(true),
        snapshot_policy: openraft::SnapshotPolicy::LogsSinceLast(opt.snapshot_logs),
        ..Default::default()
    };
    let config = Arc::new(config.validate().context("validate Raft config")?);
    let (raft, raft_runtime) = build_raft(
        opt.id,
        config,
        LedgerGrpcNetworkFactory::new(opt.id),
        log,
        state_machine.clone(),
    )
    .await
    .context("create Raft node")?;

    let raft_server = spawn_server(raft.clone(), opt.raft_addr)
        .await
        .context("serve Raft transport")?;
    let user_ranges = api::UserRangeSet::new(
        opt.user_ranges
            .iter()
            .map(|spec| api::UserRangeSet::parse(spec))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?,
    );
    let api_server = api::spawn_at_with_user_ranges(
        raft.clone(),
        state_machine.clone(),
        opt.api_addr,
        api_port_offset,
        user_ranges,
    )
    .await
    .context("serve ledger API")?;
    let status_server = match opt.status_addr {
        Some(addr) => Some(
            matchengine_ledger::status::spawn(
                raft.clone(),
                state_machine.clone(),
                addr,
                status_port_offset,
            )
            .await
            .context("serve ledger status")?,
        ),
        None => None,
    };

    println!(
        "ledger id={} api={} raft={} status={:?} data={}",
        opt.id,
        api_server.addr,
        raft_server.addr,
        status_server.as_ref().map(|server| server.addr),
        node_dir.display()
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
            .context("read ledger raft state")?
        {
            println!("ledger already initialized; keeping the durable membership");
        } else {
            raft.initialize(members)
                .await
                .context("initialize ledger cluster")?;
            println!(
                "ledger initialized with {} voters",
                opt.members.len().max(1)
            );
        }
    }

    anyhow::ensure!(
        (1..=1000).contains(&opt.ingest_page_limit),
        "--ingest-page-limit must be 1..=1000"
    );
    anyhow::ensure!(
        opt.ingest_idle_ms <= 1000,
        "--ingest-idle-ms must be 0..=1000"
    );
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let ingest_task = if let Some(engine_addr) = &opt.engine_addr {
        let source = GrpcEventSource::connect(engine_addr)
            .await
            .context("connect CL1 engine event stream")?;
        let mut config = IngestConfig::new(opt.target, opt.engine_id);
        config.page_limit = opt.ingest_page_limit;
        config.idle_wait_ms = opt.ingest_idle_ms;
        let mut ingestor = Ingestor::new(
            source,
            RaftLedgerSink {
                raft: raft.clone(),
                state_machine: state_machine.clone(),
            },
            config,
        )
        .await
        .context("start CL1 engine ingestor")?;
        println!(
            "ledger ingestor target={} engine={} at {} cursor={:?}",
            opt.target,
            opt.engine_id,
            engine_addr,
            ingestor.cursor()
        );
        let mut shutdown = shutdown_rx;
        Some(tokio::spawn(async move {
            ingestor
                .run_until(async move {
                    let _ = shutdown.changed().await;
                })
                .await;
            ingestor.stats()
        }))
    } else {
        None
    };

    matchengine_service::shutdown_signal().await;
    let _ = shutdown_tx.send(true);
    if let Some(task) = ingest_task {
        let stats = task.await.context("join ledger ingestor")?;
        println!(
            "ledger ingestor stopped: pages={} events={} applied={} skipped={} failures={}",
            stats.pages, stats.events, stats.applied, stats.skipped, stats.failures
        );
    }
    println!("ledger shutting down");
    if let Some(status) = status_server {
        status.shutdown().await;
    }
    api_server.shutdown().await;
    raft.shutdown().await.context("shutdown Raft")?;
    if let Some(runtime) = raft_runtime {
        runtime.shutdown().await;
    }
    raft_server.shutdown().await;
    Ok(())
}
