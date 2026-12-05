//! Ordered perp event ingestor: engine fills/lifecycle → perp ledger.

use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use matchengine_perp_ledger::client::PerpLedgerClient;
use matchengine_perp_ledger::ingest::EngineEvents;
use matchengine_perp_ledger::ingest::PerpIngestor;

#[derive(Parser, Debug)]
#[command(about = "Apply ordered engine events to the perpetual ledger")]
struct Opt {
    /// Perp ledger API address (`host:port` or `http://` URI).
    #[arg(long, default_value = "127.0.0.1:7200")]
    ledger_addr: String,
    /// Engine HTTP/member address; the gRPC port is derived as port + 1000.
    #[arg(long)]
    engine: String,
    /// Engine Raft node id.
    #[arg(long, default_value_t = 1)]
    engine_id: u64,
    /// Perp-ledger target id (the instrument's replicated target).
    #[arg(long, default_value_t = 1)]
    target: u64,
    /// Replicated perp instrument id.
    #[arg(long, default_value_t = 1)]
    instrument: u32,
    /// Event page size (1..=1000).
    #[arg(long, default_value_t = 500)]
    page_limit: usize,
    /// Idle wait per page in milliseconds (0..=1000).
    #[arg(long, default_value_t = 250)]
    poll_ms: u64,
    /// Start at the oldest retained event instead of the current tail when no
    /// persisted cursor exists.
    #[arg(long)]
    start_at_oldest: bool,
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
    anyhow::ensure!(opt.poll_ms <= 1000, "--poll-ms must be 0..=1000");
    let ledger =
        PerpLedgerClient::connect_lazy_uri(&opt.ledger_addr).context("build perp ledger client")?;
    let engine = EngineEvents::connect(&opt.engine).context("build engine event client")?;
    matchengine_perp_ledger::ingest::verify_instrument(&ledger, opt.instrument, opt.target)
        .await
        .context("verify perp instrument")?;
    let mut ingestor = PerpIngestor::new(
        ledger,
        engine,
        opt.target,
        opt.engine_id,
        opt.page_limit,
        Duration::from_millis(opt.poll_ms),
    );
    ingestor
        .start(!opt.start_at_oldest)
        .await
        .context("start perp ingestor")?;
    println!(
        "perp ingestor: ledger={} engine={} target={} engine_id={} instrument={} cursor={:?}",
        opt.ledger_addr,
        opt.engine,
        opt.target,
        opt.engine_id,
        opt.instrument,
        ingestor.cursor()
    );
    ingestor
        .run_until(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await;
    let stats = ingestor.stats();
    println!(
        "perp ingestor stopped: pages={} events={} applied={} skipped={} failures={} unbound_retries={}",
        stats.pages,
        stats.events,
        stats.applied,
        stats.skipped,
        stats.failures,
        stats.unbound_retries
    );
    Ok(())
}
