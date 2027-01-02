//! Perp-ledger outbox dispatcher: the sole engine writer for perp intents.

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use matchengine_perp_ledger::client::PerpLedgerClient;
use matchengine_perp_ledger::dispatch::EngineTarget;
use matchengine_perp_ledger::dispatch::PerpDispatcher;
use matchengine_perp_ledger::dispatch_status;

#[derive(Parser, Debug)]
#[command(about = "Dispatch pending perp-ledger intents to the match engine")]
struct Opt {
    /// Perp ledger API address (`host:port` or `http://` URI).
    #[arg(long, default_value = "127.0.0.1:7200")]
    ledger_addr: String,
    /// Repeatable `perp_target=engine_http_addr=engine_id`.
    #[arg(long = "engine", value_parser = parse_engine)]
    engines: Vec<(u64, EngineTarget)>,
    /// Pending outbox page size.
    #[arg(long, default_value_t = 128)]
    page_limit: usize,
    /// Idle poll interval in milliseconds.
    #[arg(long, default_value_t = 25)]
    poll_ms: u64,
    /// Idle wait for a claimable outbox page in milliseconds. 0 falls back to
    /// the fixed poll; the server caps one wait at 5,000 ms.
    #[arg(long, default_value_t = 1_000)]
    await_pending_ms: u64,
    /// Replicated lease owner id. Defaults to a hostname/pid hash.
    #[arg(long)]
    worker_id: Option<u64>,
    /// Replicated lease length in milliseconds (1,000..=300,000).
    #[arg(long, default_value_t = 30_000)]
    lease_ms: u64,
    /// Owner cell recorded on every bind (default 0, the one-cell mode).
    #[arg(long, default_value_t = 0)]
    cell: u32,
    /// Optional HTTP status listener serving `/health`, `/ready` and `/metrics`
    /// (including per-reason rejection counters).
    #[arg(long)]
    status_addr: Option<SocketAddr>,
}

fn parse_engine(value: &str) -> Result<(u64, EngineTarget), String> {
    let mut parts = value.split('=');
    let target = parts
        .next()
        .ok_or_else(|| "engine must be target=addr=engine_id".to_string())?
        .parse::<u64>()
        .map_err(|error| format!("invalid target: {error}"))?;
    let http_addr = parts
        .next()
        .ok_or_else(|| "engine must be target=addr=engine_id".to_string())?
        .to_string();
    let engine_id = parts
        .next()
        .ok_or_else(|| "engine must be target=addr=engine_id".to_string())?
        .parse::<u64>()
        .map_err(|error| format!("invalid engine id: {error}"))?;
    if parts.next().is_some() || http_addr.is_empty() {
        return Err("engine must be target=addr=engine_id".to_string());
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
    anyhow::ensure!(!opt.engines.is_empty(), "at least one --engine is required");
    let mut targets = std::collections::HashMap::new();
    for (target, engine) in &opt.engines {
        if targets.insert(*target, engine.clone()).is_some() {
            anyhow::bail!("duplicate perp target {target} in --engine");
        }
    }
    let ledger =
        PerpLedgerClient::connect_lazy_uri(&opt.ledger_addr).context("build perp ledger client")?;
    let mut dispatcher = PerpDispatcher::new(
        ledger,
        targets,
        opt.page_limit,
        Duration::from_millis(opt.poll_ms),
    )
    .map_err(|error| anyhow::anyhow!(error))?;
    if let Some(worker) = opt.worker_id {
        dispatcher = dispatcher.with_lease(worker, opt.lease_ms);
    }
    dispatcher = dispatcher.with_cell(opt.cell);
    dispatcher = dispatcher.with_await_pending(Duration::from_millis(opt.await_pending_ms));
    let status_server = match opt.status_addr {
        Some(addr) => Some(
            dispatch_status::spawn(addr, dispatcher.status_snapshot())
                .await
                .context("bind perp dispatcher status listener")?,
        ),
        None => None,
    };
    println!(
        "perp dispatcher: ledger={} targets={} page_limit={} poll={}ms await_pending={}ms worker={} lease={}ms cell={}",
        opt.ledger_addr,
        opt.engines.len(),
        opt.page_limit,
        opt.poll_ms,
        dispatcher.await_pending().as_millis(),
        dispatcher.worker(),
        opt.lease_ms,
        opt.cell
    );
    dispatcher
        .run_until(async {
            matchengine_perp_ledger::shutdown_signal().await;
        })
        .await;
    if let Some(server) = status_server {
        server.shutdown().await;
    }
    let stats = dispatcher.stats();
    println!(
        "perp dispatcher stopped: scanned={} submitted={} cancelled={} amended={} rejected={} rejected_unexpected={} rejected_amend_would_cross={} rejected_post_only_would_cross={} failures={} batches={} await_waits={} await_ready={} await_timeouts={} await_errors={}",
        stats.scanned,
        stats.submitted,
        stats.cancelled,
        stats.amended,
        stats.rejected,
        stats.rejected_unexpected,
        stats.rejected_amend_would_cross,
        stats.rejected_post_only_would_cross,
        stats.failures,
        stats.batches,
        stats.await_waits,
        stats.await_ready,
        stats.await_timeouts,
        stats.await_errors
    );
    Ok(())
}
