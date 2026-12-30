//! Stateless clearing/settlement ingestor for one engine target.
//!
//! It reads the engine event log in `(log_index, ordinal)` order and submits
//! `ApplyEngineEvents` to the ledger. The ledger stores the durable cursor in
//! the same Raft entry as the postings, so restarting this worker cannot skip
//! a fill. Run one worker per engine target; the ledger's `UnknownSequence`
//! rejection makes duplicate workers safe but wasteful.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use clap::ValueEnum;
use matchengine_ledger::client::LedgerClient;
use matchengine_ledger::ingest::EngineEventSource;
use matchengine_ledger::ingest::GrpcEventSource;
use matchengine_ledger::ingest::IngestConfig;
use matchengine_ledger::ingest::Ingestor;
use matchengine_ledger::ingest::LedgerSink;
use matchengine_ledger::ingest::SpotRouter;
use matchengine_ledger::ingest::SpotRouterCell;
use matchengine_ledger::ingest_status;
use matchengine_ledger::ingest_status::SharedIngestSnapshot;
use matchengine_ledger::lease::LeaseConfig;
use matchengine_ledger::lease::LeaseManager;
use matchengine_ledger::lease::LeasedLedger;
use matchengine_raft::MatchEngineTypeConfig;
use matchengine_raft::client::MatchEngineClient;
use matchengine_raft::match_result::EventId;
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Transport {
    Grpc,
    Http,
}

#[derive(Parser, Debug)]
#[command(about = "Settle engine match events into the Raft ledger")]
struct Opt {
    /// Ledger API address (the leader, or a node that forwards; `host:port` or
    /// an `http://` URI).
    #[arg(long, default_value = "127.0.0.1:7000")]
    ledger_addr: String,
    /// Match-engine HTTP address without a scheme, for example 127.0.0.1:21001.
    #[arg(long)]
    engine_addr: String,
    /// Read pages over the binary gRPC StreamEvents RPC or the JSON /events API.
    /// gRPC targets the engine node derived from --engine-addr; use HTTP for
    /// leader discovery in a multi-node engine.
    #[arg(long, value_enum, default_value_t = Transport::Grpc)]
    transport: Transport,
    /// Raft node id used by the engine client for leader discovery.
    #[arg(long, default_value_t = 1)]
    engine_id: u64,
    /// Ledger target id for this engine/symbol.
    #[arg(long, default_value_t = 1)]
    target: u64,
    /// Engine event page size (1..=1000).
    #[arg(long, default_value_t = 1000)]
    page_limit: usize,
    /// Idle wait per engine event request in milliseconds (0..=1000).
    #[arg(long, default_value_t = 250)]
    idle_wait_ms: u64,
    /// Keep one gRPC `StreamEvents` stream open instead of opening a fresh
    /// one-page stream per page. Opt-in for high event rates.
    #[arg(long, default_value_t = false, action = clap::ArgAction::Set)]
    persistent_event_stream: bool,
    /// How long to retry an unknown fill sequence before closing the target,
    /// covering the normal engine-write/ledger-bind race (0..=60000).
    #[arg(long, default_value_t = 5_000)]
    unknown_sequence_grace_ms: u64,
    /// Minimum spacing between repeated `ledger ingest stalled` warnings in
    /// milliseconds. Repeated retry races are counted and summarized.
    #[arg(long, env = "INGESTOR_STALL_LOG_INTERVAL_MS", default_value_t = 30_000)]
    stall_log_interval_ms: u64,
    /// Optional HTTP status/metrics listener (`host:port` or `http://host:port`)
    /// serving `/health`, `/ready` and Prometheus `/metrics`.
    #[arg(long, env = "INGESTOR_STATUS_ADDR")]
    status_addr: Option<String>,
    /// Override the restored cursor, as `log_index:ordinal`.
    #[arg(long)]
    start_after: Option<String>,
    /// When the ledger has no cursor, start at the engine's current tail
    /// instead of replaying its retained event window. Use this when a fresh
    /// ledger joins an engine that already has history.
    #[arg(long)]
    start_at_tail: bool,
    /// Retry window for the initial gRPC `EventsStatus` lookup. The lookup can
    /// race an engine election or a rolling Service; retries use 100 ms
    /// exponential backoff up to 2 s.
    #[arg(long, default_value_t = 10_000)]
    events_status_timeout_ms: u64,
    /// Kubernetes Lease base name. The target id is appended, so one Lease is
    /// created per `--target`. Omit outside Kubernetes for single-worker mode.
    #[arg(long, env = "INGESTOR_LEASE_NAME")]
    lease_name: Option<String>,
    /// Stable Lease holder identity. Defaults to `HOSTNAME` (the pod name) or
    /// `ingestor-<pid>` outside Kubernetes.
    #[arg(long, env = "INGESTOR_LEASE_IDENTITY")]
    lease_identity: Option<String>,
    /// Lease duration in seconds. Must exceed one page fetch plus apply.
    #[arg(long, env = "INGESTOR_LEASE_TTL_SECS", default_value_t = 15)]
    lease_ttl_secs: u64,
    /// How often the holder renews the Lease.
    #[arg(long, env = "INGESTOR_LEASE_RENEW_MS", default_value_t = 5_000)]
    lease_renew_ms: u64,
    /// Repeatable router shard mapping `cell=ledger_addr`. When present, runs
    /// the multi-shard spot router instead of a single-shard ingestor.
    #[arg(long = "cell", value_parser = parse_cell)]
    cell: Vec<(u32, String)>,
}

fn parse_cell(value: &str) -> Result<(u32, String), String> {
    let mut parts = value.split('=');
    let cell = parts
        .next()
        .ok_or_else(|| "cell must be cell=ledger_addr".to_string())?
        .parse::<u32>()
        .map_err(|error| format!("invalid cell: {error}"))?;
    let addr = parts
        .next()
        .ok_or_else(|| "cell must be cell=ledger_addr".to_string())?
        .to_string();
    if parts.next().is_some() || addr.is_empty() {
        return Err("cell must be cell=ledger_addr".to_string());
    }
    Ok((cell, addr))
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    let opt = Opt::parse();
    anyhow::ensure!(
        (1..=1000).contains(&opt.page_limit),
        "--page-limit must be 1..=1000"
    );
    anyhow::ensure!(opt.idle_wait_ms <= 1000, "--idle-wait-ms must be 0..=1000");
    anyhow::ensure!(
        opt.unknown_sequence_grace_ms <= 60_000,
        "--unknown-sequence-grace-ms must be 0..=60000"
    );
    anyhow::ensure!(
        opt.events_status_timeout_ms <= 60_000,
        "--events-status-timeout-ms must be 0..=60000"
    );
    anyhow::ensure!(
        opt.stall_log_interval_ms <= 600_000,
        "--stall-log-interval-ms must be 0..=600000"
    );
    anyhow::ensure!(
        opt.lease_ttl_secs >= 5,
        "--lease-ttl-secs must be at least 5"
    );
    anyhow::ensure!(
        opt.lease_renew_ms >= 1_000
            && opt.lease_renew_ms < opt.lease_ttl_secs.saturating_mul(1_000),
        "--lease-renew-ms must be at least 1000 and below the lease TTL"
    );

    if !opt.cell.is_empty() {
        return run_spot_router(opt).await;
    }

    let ledger = LedgerClient::connect_uri(&opt.ledger_addr)
        .await
        .context("connect ledger API")?;

    let (lease_stop_tx, lease_stop_rx) = watch::channel(false);
    let (lease, owned) = if let Some(name) = &opt.lease_name {
        let identity = opt
            .lease_identity
            .clone()
            .or_else(|| std::env::var("HOSTNAME").ok())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| format!("ingestor-{}", std::process::id()));
        let lease_config = LeaseConfig::from_env(
            name.clone(),
            identity,
            opt.lease_ttl_secs,
            opt.lease_renew_ms,
        )?;
        let manager =
            LeaseManager::acquire_all(&lease_config, &[opt.target.to_string()], lease_stop_rx)
                .await
                .context("acquire ledger ingestor Lease")?;
        let owned = manager.owns(&opt.target.to_string());
        (
            Some(LeaseRuntime {
                manager,
                stop: lease_stop_tx,
                owned: owned.clone(),
            }),
            owned,
        )
    } else {
        (None, Arc::new(AtomicBool::new(true)))
    };
    let snapshot = SharedIngestSnapshot::default();
    let status = match opt.status_addr.as_deref() {
        Some(addr) => {
            let addr = parse_status_addr(addr)?;
            Some(
                ingest_status::spawn(addr, snapshot.clone(), owned.clone())
                    .await
                    .context("bind ingestor status listener")?,
            )
        }
        None => None,
    };
    let ledger = LeasedLedger::new(ledger, owned);

    let mut config = IngestConfig::new(opt.target, opt.engine_id);
    config.page_limit = opt.page_limit;
    config.idle_wait_ms = opt.idle_wait_ms;
    config.unknown_sequence_grace = Duration::from_millis(opt.unknown_sequence_grace_ms);
    config.stall_log_interval = Duration::from_millis(opt.stall_log_interval_ms);

    let start_after = opt.start_after.as_deref().map(parse_event_id).transpose()?;
    let start_at_tail = if opt.start_at_tail && start_after.is_none() {
        match opt.transport {
            Transport::Grpc => GrpcEventSource::tail_with_timeout(
                &opt.engine_addr,
                Duration::from_millis(opt.events_status_timeout_ms),
            )
            .await
            .context("read engine events status over gRPC")?,
            Transport::Http => engine_tail(&opt.engine_addr, opt.engine_id).await?,
        }
    } else {
        None
    };

    let result = match opt.transport {
        Transport::Grpc => {
            let source = GrpcEventSource::connect(&opt.engine_addr)
                .await
                .context("connect engine gRPC event stream")?
                .with_persistent_stream(opt.persistent_event_stream);
            run(
                source,
                ledger,
                config,
                start_after,
                start_at_tail,
                lease,
                snapshot,
            )
            .await
        }
        Transport::Http => {
            let source = MatchEngineClient::<MatchEngineTypeConfig>::new(
                opt.engine_id,
                opt.engine_addr.clone(),
            );
            run(
                source,
                ledger,
                config,
                start_after,
                start_at_tail,
                lease,
                snapshot,
            )
            .await
        }
    };
    if let Some(status) = status {
        status.shutdown().await;
    }
    result
}

async fn run_spot_router(opt: Opt) -> anyhow::Result<()> {
    anyhow::ensure!(
        matches!(opt.transport, Transport::Grpc),
        "the multi-shard router requires --transport grpc"
    );
    let source = GrpcEventSource::connect(&opt.engine_addr)
        .await
        .context("connect engine gRPC event stream")?
        .with_persistent_stream(opt.persistent_event_stream);
    let mut cells = Vec::with_capacity(opt.cell.len());
    for (cell, addr) in &opt.cell {
        let ledger = LedgerClient::connect_uri(addr)
            .await
            .with_context(|| format!("connect spot shard {cell} at {addr}"))?;
        cells.push(SpotRouterCell {
            cell: *cell,
            ledger,
        });
    }
    let start_at_tail = if opt.start_at_tail {
        GrpcEventSource::tail_with_timeout(
            &opt.engine_addr,
            Duration::from_millis(opt.events_status_timeout_ms),
        )
        .await
        .context("read engine events status over gRPC")?
    } else {
        None
    };
    let mut router = SpotRouter::new(
        source,
        cells,
        opt.target,
        opt.engine_id,
        opt.page_limit,
        Duration::from_millis(opt.idle_wait_ms),
    )
    .map_err(|error| anyhow::anyhow!(error.to_string()))?
    .with_unbound_grace(Duration::from_millis(opt.unknown_sequence_grace_ms));
    router
        .start(start_at_tail)
        .await
        .context("restore spot shard cursors")?;
    println!(
        "spot router: target={} engine={} cells={} cursor={:?} grace_ms={}",
        opt.target,
        opt.engine_id,
        opt.cell.len(),
        router.cursor(),
        opt.unknown_sequence_grace_ms
    );
    router
        .run_until(matchengine_service::shutdown_signal())
        .await;
    let stats = router.stats();
    println!(
        "spot router stopped: pages={} events={} applied={} postings={} cross_cell={} skipped={} failures={} unbound_retries={} close_only_publishes={} close_only_publish_failures={} halted={}",
        stats.pages,
        stats.events,
        stats.applied,
        stats.postings,
        stats.cross_cell,
        stats.skipped,
        stats.failures,
        stats.unbound_retries,
        stats.close_only_publishes,
        stats.close_only_publish_failures,
        stats.halted
    );
    Ok(())
}

fn parse_status_addr(value: &str) -> anyhow::Result<SocketAddr> {
    let raw = value
        .strip_prefix("http://")
        .or_else(|| value.strip_prefix("https://"))
        .unwrap_or(value);
    raw.parse()
        .with_context(|| format!("invalid --status-addr {value:?}; expected host:port"))
}

fn parse_event_id(value: &str) -> anyhow::Result<EventId> {
    let (log_index, ordinal) = value
        .split_once(':')
        .with_context(|| format!("invalid --start-after {value:?}; expected log_index:ordinal"))?;
    Ok(EventId {
        log_index: log_index
            .parse()
            .with_context(|| format!("invalid log_index in {value:?}"))?,
        ordinal: ordinal
            .parse()
            .with_context(|| format!("invalid ordinal in {value:?}"))?,
    })
}

async fn engine_tail(engine_addr: &str, engine_id: u64) -> anyhow::Result<Option<EventId>> {
    let client =
        MatchEngineClient::<MatchEngineTypeConfig>::new(engine_id, engine_addr.to_string());
    let status = client
        .events_status()
        .await
        .context("read engine events status")?;
    Ok(status.last_event_id)
}

struct LeaseRuntime {
    manager: LeaseManager,
    stop: watch::Sender<bool>,
    owned: Arc<AtomicBool>,
}

#[allow(clippy::too_many_arguments)]
async fn run<S, L>(
    source: S,
    ledger: L,
    config: IngestConfig,
    start_after: Option<EventId>,
    start_at_tail: Option<EventId>,
    lease: Option<LeaseRuntime>,
    snapshot: SharedIngestSnapshot,
) -> anyhow::Result<()>
where
    S: EngineEventSource,
    L: LedgerSink,
{
    let mut ingestor = Ingestor::new(source, ledger, config)
        .await
        .context("restore ledger cursor")?
        .with_snapshot(snapshot);
    if let Some(event_id) = start_after {
        ingestor.set_cursor(Some(event_id));
        println!(
            "ledger ingest cursor overridden to {}:{}",
            event_id.log_index, event_id.ordinal
        );
    } else if let Some(event_id) = start_at_tail
        && ingestor.cursor().is_none()
    {
        ingestor.set_cursor(Some(event_id));
        println!(
            "fresh ledger ingest cursor starts at engine tail {}:{}",
            event_id.log_index, event_id.ordinal
        );
    }

    ingestor.publish_snapshot();
    println!(
        "ledger ingestor target={} engine={} cursor={:?} lease_held={} grace_ms={} stall_log_interval_ms={}",
        config.target,
        config.engine_id,
        ingestor.cursor(),
        lease
            .as_ref()
            .is_none_or(|runtime| runtime.owned.load(Ordering::Acquire)),
        config.unknown_sequence_grace.as_millis(),
        config.stall_log_interval.as_millis(),
    );

    let stop = lease.as_ref().map(|runtime| runtime.stop.clone());
    ingestor
        .run_until(async move {
            matchengine_service::shutdown_signal().await;
            if let Some(stop) = stop {
                let _ = stop.send(true);
            }
        })
        .await;

    if let Some(runtime) = lease {
        let _ = runtime.stop.send(true);
        runtime.manager.shutdown().await;
    }

    let stats = ingestor.stats();
    println!(
        "ledger ingestor stopped: pages={} events={} applied={} skipped={} failures={} unknown_sequence_retries={} unknown_sequence_grace_expired={} amend_pending_retries={} amend_pending_grace_expired={} close_only_publishes={} close_only_active={} stall_warnings={} suppressed_stall_logs={} stall_recoveries={} standby_polls={} cursor_lag_logs={}",
        stats.pages,
        stats.events,
        stats.applied,
        stats.skipped,
        stats.failures,
        stats.unknown_sequence_retries,
        stats.unknown_sequence_grace_expired,
        stats.amend_pending_retries,
        stats.amend_pending_grace_expired,
        stats.close_only_publishes,
        stats.close_only_active,
        stats.stall_warnings,
        stats.suppressed_stall_logs,
        stats.stall_recoveries,
        stats.standby_polls,
        stats.cursor_lag_logs,
    );
    tokio::time::sleep(Duration::from_millis(10)).await;
    Ok(())
}
