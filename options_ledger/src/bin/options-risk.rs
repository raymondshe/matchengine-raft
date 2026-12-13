//! Options risk-close worker.
//!
//! ```text
//! options-risk --ledger-addr 127.0.0.1:7200 --contract 1 --contract 2
//! ```
//!
//! One process drives every `--contract` in the cell (or one bounded shard of
//! it). The shared decision budget and a rotating contract cursor keep a
//! liquidation burst from starving later contracts across ticks.

use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use anyhow::Context;
use clap::Parser;
use matchengine_options_ledger::client::OptionLedgerClient;
use matchengine_options_ledger::risk_close::RiskSetConfig;
use matchengine_options_ledger::risk_close::RiskWorkerSet;
use tokio::time::MissedTickBehavior;

#[derive(Parser, Debug)]
#[command(about = "Options margin-call and risk-close worker")]
struct Opt {
    /// Options-ledger API address; repeat for a voter set.
    #[arg(long, default_value = "127.0.0.1:7200", num_args = 1..)]
    ledger_addr: Vec<String>,
    /// Replicated contract ids to monitor; repeat for a batched worker.
    #[arg(long, default_value = "1", num_args = 1..)]
    contract: Vec<u32>,
    /// Positions read per risk page.
    #[arg(long, default_value_t = 128)]
    page_limit: usize,
    /// Maximum forced closes proposed per scan across every contract.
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
    let config = RiskSetConfig {
        contracts: opt.contract.clone(),
        page_limit: opt.page_limit,
        max_decisions: opt.max_decisions,
        execution_bps: opt.execution_bps,
    };
    let mut worker =
        RiskWorkerSet::new(client, config).map_err(|error| anyhow::anyhow!("{error}"))?;
    println!(
        "options-risk: contracts={:?} ledger={}",
        worker.contracts(),
        opt.ledger_addr.join(",")
    );
    let mut ticker = tokio::time::interval(Duration::from_millis(opt.interval_ms.max(50)));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = matchengine_options_ledger::shutdown_signal() => break,
            _ = ticker.tick() => {
                let stats = worker.tick(now_ms()).await;
                if stats.contract_errors > 0 {
                    tracing::debug!(?stats, "risk tick finished with contract errors");
                } else {
                    tracing::info!(?stats, "risk tick");
                }
                if opt.once {
                    println!("{}", serde_json::to_string_pretty(&stats)?);
                }
            }
        }
        if opt.once {
            break;
        }
    }
    Ok(())
}
