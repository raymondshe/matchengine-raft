//! Stateless grid observer worker for one spot ledger target.
//!
//! Reads a recorded last-trade observation from a JSON file and submits
//! deterministic evidence-bearing trigger/TP/SL/range decisions. The worker
//! owns no state; duplicate replicas are safe because decision ids and ledger
//! epochs are idempotent and stale observations are rejected.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use matchengine_ledger::client::LedgerClient;
use matchengine_ledger::grid_observer::GridObservation;
use matchengine_ledger::grid_observer::GridObserver;
use matchengine_raft::order_book::Fixed;
use serde::Deserialize;

#[derive(Parser, Debug)]
#[command(about = "Evaluate grid triggers/TP/SL/range from recorded spot observations")]
struct Opt {
    /// Ledger API address (`host:port` or `http://` URI).
    #[arg(long, default_value = "127.0.0.1:7000")]
    ledger_addr: String,
    /// Ledger target id this observer watches.
    #[arg(long)]
    target: u64,
    /// JSON file containing `{ "price": "...", "epoch": 123, "source": 0, "healthy": true }`.
    #[arg(long)]
    observation_file: PathBuf,
    /// Poll interval in milliseconds.
    #[arg(long, default_value_t = 1_000)]
    poll_ms: u64,
    /// Candidate page size (1..=4096).
    #[arg(long, default_value_t = 128)]
    page_limit: u32,
}

#[derive(Deserialize)]
struct ObservationFile {
    price: String,
    epoch: u64,
    #[serde(default)]
    source: u8,
    #[serde(default = "default_healthy")]
    healthy: bool,
}

fn default_healthy() -> bool {
    true
}

fn read_observation(path: &std::path::Path, target: u64) -> anyhow::Result<GridObservation> {
    let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let file: ObservationFile =
        serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?;
    let price: Fixed = file
        .price
        .trim()
        .parse()
        .with_context(|| format!("invalid observation price {:?}", file.price))?;
    Ok(GridObservation {
        target,
        price,
        epoch: file.epoch,
        source: file.source,
        healthy: file.healthy,
    })
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    let opt = Opt::parse();
    anyhow::ensure!(opt.target > 0, "--target must be positive");
    anyhow::ensure!(
        opt.poll_ms > 0 && opt.poll_ms <= 60_000,
        "--poll-ms must be 1..=60000"
    );
    anyhow::ensure!(
        (1..=4096).contains(&opt.page_limit),
        "--page-limit must be 1..=4096"
    );
    let ledger = LedgerClient::connect_uri(&opt.ledger_addr)
        .await
        .context("connect ledger API")?;
    let mut observer = GridObserver::new(ledger, opt.target, opt.page_limit);
    let mut shutdown = Box::pin(matchengine_service::shutdown_signal());
    println!(
        "grid observer: ledger={} target={} observation_file={} poll={}ms page_limit={}",
        opt.ledger_addr,
        opt.target,
        opt.observation_file.display(),
        opt.poll_ms,
        opt.page_limit
    );
    loop {
        match read_observation(&opt.observation_file, opt.target) {
            Ok(observation) => match observer.tick(&observation).await {
                Ok(stats) if stats.decisions > 0 || stats.errors > 0 => {
                    println!(
                        "grid observer tick: epoch={} candidates={} decisions={} submitted={} rejected={} errors={} pages={}",
                        observation.epoch,
                        stats.candidates,
                        stats.decisions,
                        stats.submitted,
                        stats.rejected,
                        stats.errors,
                        stats.pages
                    );
                }
                Ok(_) => {}
                Err(error) => eprintln!("grid observer tick failed: {error}"),
            },
            Err(error) => eprintln!("grid observer observation unavailable: {error:#}"),
        }
        tokio::select! {
            _ = &mut shutdown => break,
            _ = tokio::time::sleep(Duration::from_millis(opt.poll_ms)) => {}
        }
    }
    Ok(())
}
