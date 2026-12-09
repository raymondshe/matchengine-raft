//! Options risk-close worker.
//!
//! ```text
//! options-risk --ledger-addr 127.0.0.1:7200 --contract 1 --interval-ms 1000
//! ```

use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use anyhow::Context;
use clap::Parser;
use matchengine_options_ledger::client::OptionLedgerClient;
use matchengine_options_ledger::risk_close::RiskConfig;
use matchengine_options_ledger::risk_close::RiskWorker;
use tokio::time::MissedTickBehavior;

#[derive(Parser, Debug)]
#[command(about = "Options margin-call and risk-close worker")]
struct Opt {
    /// Options-ledger API address; repeat for a voter set.
    #[arg(long, default_value = "127.0.0.1:7200", num_args = 1..)]
    ledger_addr: Vec<String>,
    /// Replicated contract id to monitor.
    #[arg(long, default_value_t = 1)]
    contract: u32,
    /// Positions read per risk page.
    #[arg(long, default_value_t = 128)]
    page_limit: usize,
    /// Maximum forced closes proposed per scan.
    #[arg(long, default_value_t = 32)]
    max_decisions: usize,
    /// Execution premium over the option mark, in basis points.
    #[arg(long, default_value_t = 0)]
    execution_bps: u32,
    /// Scan cadence.
    #[arg(long, default_value_t = 1_000)]
    interval_ms: u64,
    /// Run one tick, print the stats and exit.
    #[arg(long, action = clap::ArgAction::SetTrue)]
    once: bool,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    let opt = Opt::parse();
    let client = OptionLedgerClient::connect_lazy_uris(&opt.ledger_addr)
        .context("connect options ledger")?;
    let config = RiskConfig {
        contract: opt.contract,
        page_limit: opt.page_limit,
        max_decisions: opt.max_decisions,
        execution_bps: opt.execution_bps,
    };
    let mut worker = RiskWorker::new(client, config).map_err(|error| anyhow::anyhow!("{error}"))?;
    println!(
        "options-risk: contract={} ledger={}",
        opt.contract,
        opt.ledger_addr.join(",")
    );
    let mut ticker = tokio::time::interval(Duration::from_millis(opt.interval_ms.max(50)));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = matchengine_options_ledger::shutdown_signal() => break,
            _ = ticker.tick() => {
                match worker.tick(now_ms()).await {
                    Ok(stats) => {
                        tracing::info!(?stats, "risk tick");
                        if opt.once {
                            println!("{}", serde_json::to_string_pretty(&stats)?);
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "risk tick failed");
                        if opt.once {
                            return Err(anyhow::anyhow!("{error}"));
                        }
                    }
                }
            }
        }
        if opt.once {
            break;
        }
    }
    Ok(())
}
