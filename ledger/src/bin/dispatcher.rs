//! Recovery dispatcher for ledger order intents.
//!
//! Runs beside the ledger leader (or points at it) and drains `PendingOutbox`
//! records through the engine gRPC `MatchEngineApi`. The BFF's inline dispatch
//! is the low-latency path; this binary is the crash-recovery path.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use matchengine_ledger::client::LedgerClient;
use matchengine_ledger::dispatch::DispatchError;
use matchengine_ledger::dispatch::Dispatcher;
use matchengine_ledger::dispatch::EngineTarget;
use matchengine_ledger::dispatch::default_worker_id;

#[derive(Parser, Debug)]
#[command(about = "Dispatch pending ledger order intents to the match engine")]
struct Opt {
    /// Ledger API address (point at the leader; `host:port` or `http://` URI).
    #[arg(long, default_value = "127.0.0.1:7000")]
    ledger_addr: String,
    /// Repeatable `ledger_target=engine_http_addr=engine_id`.
    #[arg(long = "engine", value_parser = parse_engine)]
    engines: Vec<(u64, EngineTarget)>,
    /// Pending outbox page size.
    #[arg(long, default_value_t = 128)]
    page_limit: u32,
    /// Maximum engine requests coalesced into one `Batch` per target. 1 keeps
    /// the per-record path; the claim page is already the coalescing window.
    #[arg(long, default_value_t = 1)]
    batch_max: usize,
    /// Maximum target groups whose engine Batch writes run concurrently.
    #[arg(long, default_value_t = 8)]
    target_concurrency: usize,
    /// Idle poll interval in milliseconds.
    #[arg(long, default_value_t = 25)]
    poll_ms: u64,
    /// Wait up to this many milliseconds for a claimable outbox record via the
    /// ledger's applied-sequence watch. 0 keeps the fixed idle poll.
    #[arg(long, default_value_t = 1_000)]
    await_pending_ms: u64,
    /// Leave a newly observed outbox record to a migration-era inline BFF for
    /// this many milliseconds before dispatching it. Ledger-only entry uses 0.
    #[arg(long, default_value_t = 0)]
    grace_ms: u64,
    /// Quarantine a Pending outbox record once it is this many ledger
    /// sequences behind the current applied sequence. 0 disables the guard.
    #[arg(long, default_value_t = 100_000)]
    quarantine_after_seqs: u64,
    /// Compare each target's ledger cursor with the engine event window every
    /// this many milliseconds and close a target that fell behind. 0 disables
    /// the monitor.
    #[arg(long, default_value_t = 5_000)]
    retention_interval_ms: u64,
    /// Advisory outbox lease in milliseconds. It must outlive one engine
    /// dispatch attempt (three 5s RPC attempts) so another replica does not
    /// duplicate work while this one is still waiting.
    #[arg(long, default_value_t = 30_000)]
    lease_ms: u64,
    /// Stable dispatcher id for lease ownership. Defaults to a hash of the
    /// hostname and process id.
    #[arg(long)]
    worker_id: Option<u64>,
}

fn parse_engine(value: &str) -> Result<(u64, EngineTarget), String> {
    let mut parts = value.split('=');
    let target = parts
        .next()
        .ok_or_else(|| "engine must be ledger_target=addr=engine_id".to_string())?
        .parse::<u64>()
        .map_err(|error| format!("invalid ledger target: {error}"))?;
    let http_addr = parts
        .next()
        .ok_or_else(|| "engine must be ledger_target=addr=engine_id".to_string())?
        .to_string();
    let engine_id = parts
        .next()
        .ok_or_else(|| "engine must be ledger_target=addr=engine_id".to_string())?
        .parse::<u64>()
        .map_err(|error| format!("invalid engine id: {error}"))?;
    if parts.next().is_some() || http_addr.is_empty() {
        return Err("engine must be ledger_target=addr=engine_id".to_string());
    }
    Ok((
        target,
        EngineTarget {
            http_addr,
            engine_id,
        },
    ))
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    let opt = Opt::parse();
    anyhow::ensure!(
        (1..=4096).contains(&opt.page_limit),
        "--page-limit must be 1..=4096"
    );
    anyhow::ensure!(
        (1..=128).contains(&opt.batch_max),
        "--batch-max must be 1..=128"
    );
    anyhow::ensure!(
        (1..=64).contains(&opt.target_concurrency),
        "--target-concurrency must be 1..=64"
    );
    anyhow::ensure!(!opt.engines.is_empty(), "at least one --engine is required");
    anyhow::ensure!(
        (1..=300_000).contains(&opt.lease_ms),
        "--lease-ms must be 1..=300000"
    );
    anyhow::ensure!(opt.grace_ms <= 60_000, "--grace-ms must be at most 60000");
    anyhow::ensure!(
        opt.retention_interval_ms <= 300_000,
        "--retention-interval-ms must be at most 300000"
    );
    anyhow::ensure!(opt.worker_id != Some(0), "--worker-id must be non-zero");

    let ledger = LedgerClient::connect_uri(&opt.ledger_addr)
        .await
        .context("connect ledger API")?;
    let targets: HashMap<u64, EngineTarget> = opt
        .engines
        .iter()
        .map(|(target, config)| (*target, config.clone()))
        .collect();
    if targets.len() != opt.engines.len() {
        anyhow::bail!("duplicate ledger target in --engine");
    }
    let worker_id = opt.worker_id.unwrap_or_else(default_worker_id);
    let mut dispatcher = Dispatcher::new(
        ledger,
        targets,
        opt.page_limit,
        Duration::from_millis(opt.poll_ms),
    )
    .map_err(|error: DispatchError| anyhow::anyhow!(error))?
    .with_lease(worker_id, opt.lease_ms)
    .with_grace(opt.grace_ms)
    .with_batch_max(opt.batch_max)
    .with_target_concurrency(opt.target_concurrency)
    .with_await_pending(Duration::from_millis(opt.await_pending_ms))
    .with_quarantine_after(opt.quarantine_after_seqs)
    .with_retention_interval(Duration::from_millis(opt.retention_interval_ms));

    println!(
        "ledger dispatcher: ledger={} targets={} poll={}ms await_pending={}ms worker={} lease={}ms grace={}ms batch_max={} target_concurrency={} quarantine_after={}seqs retention_interval={}ms",
        opt.ledger_addr,
        opt.engines.len(),
        opt.poll_ms,
        opt.await_pending_ms,
        dispatcher.worker_id(),
        opt.lease_ms,
        opt.grace_ms,
        opt.batch_max,
        opt.target_concurrency,
        opt.quarantine_after_seqs,
        opt.retention_interval_ms
    );
    dispatcher
        .run_until(async {
            matchengine_service::shutdown_signal().await;
        })
        .await;
    let stats = dispatcher.stats();
    println!(
        "ledger dispatcher stopped: scanned={} submitted={} cancelled={} amended={} rejected={} recovered={} quarantined={} retention_closed={} batched={} failures={} await_waits={} await_ready={} await_timeouts={} await_errors={}",
        stats.scanned,
        stats.submitted,
        stats.cancelled,
        stats.amended,
        stats.rejected,
        stats.recovered,
        stats.quarantined,
        stats.retention_closed,
        stats.batched,
        stats.failures,
        stats.await_waits,
        stats.await_ready,
        stats.await_timeouts,
        stats.await_errors
    );
    Ok(())
}
