//! Options expiry phase driver.
//!
//! ```text
//! options-expiry --ledger-addr 127.0.0.1:7200 --contract 1 \
//!   --settlement-url https://index-a.example/qqq \
//!   --settlement-url https://index-b.example/qqq \
//!   --min-sources 2
//! ```

use std::path::PathBuf;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use anyhow::Context;
use clap::Parser;
use matchengine_options_ledger::client::OptionLedgerClient;
use matchengine_options_ledger::expiry::ExpiryConfig;
use matchengine_options_ledger::expiry::ExpiryWorker;
use matchengine_options_ledger::expiry::SettlementSource;
use matchengine_raft::order_book::Fixed;
use tokio::time::MissedTickBehavior;

#[derive(Parser, Debug)]
#[command(about = "Options expiry, halt/cancel and cash-settlement worker")]
struct Opt {
    /// Options-ledger API address; repeat for a voter set.
    #[arg(long, default_value = "127.0.0.1:7200", num_args = 1..)]
    ledger_addr: Vec<String>,
    /// Replicated contract id to drive through expiry.
    #[arg(long, default_value_t = 1)]
    contract: u32,
    /// Session open; a Listed contract is promoted to Trading at this time.
    #[arg(long, default_value_t = 0)]
    open_ts: u64,
    /// Enter close-only this long before `last_trade_ts`.
    #[arg(long, default_value_t = 300_000)]
    cutoff_ms: u64,
    /// Settle this long after `settlement_ts`.
    #[arg(long, default_value_t = 0)]
    settlement_delay_ms: u64,
    /// Move the contract to `delisted` this long after settlement; 0 keeps it
    /// `settled`.
    #[arg(long, default_value_t = 0)]
    delist_after_ms: u64,
    /// Positions settled per replicated page.
    #[arg(long, default_value_t = 1_000)]
    max_positions: u32,
    /// Working orders cancelled per scan.
    #[arg(long, default_value_t = 128)]
    page_limit: usize,
    /// Settlement source URLs returning `{ "price": "...", "tsMs": 0 }`.
    #[arg(long = "settlement-url")]
    settlement_urls: Vec<String>,
    /// Settlement source files with the same shape; repeatable.
    #[arg(long = "settlement-file")]
    settlement_files: Vec<PathBuf>,
    /// Static settlement price (one source; demo/tests).
    #[arg(long)]
    settlement_price: Option<String>,
    /// Minimum fresh, mutually consistent sources.
    #[arg(long, default_value_t = 1)]
    min_sources: usize,
    /// Maximum source disagreement from the median, in basis points.
    #[arg(long, default_value_t = 50.0)]
    quorum_bps: f64,
    /// Ignore a settlement source older than this.
    #[arg(long, default_value_t = 5_000)]
    max_source_age_ms: u64,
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
    let mut sources = Vec::new();
    if let Some(price) = &opt.settlement_price {
        sources.push(SettlementSource::Static(
            price.parse::<Fixed>().context("parse --settlement-price")?,
        ));
    }
    for file in opt.settlement_files {
        sources.push(SettlementSource::File(file));
    }
    for url in opt.settlement_urls {
        sources.push(SettlementSource::Http(url));
    }
    if sources.is_empty() {
        anyhow::bail!(
            "at least one --settlement-price, --settlement-file or --settlement-url is required"
        );
    }
    let client = OptionLedgerClient::connect_lazy_uris(&opt.ledger_addr)
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let config = ExpiryConfig {
        contract: opt.contract,
        open_ts: opt.open_ts,
        cutoff_before_last_trade_ms: opt.cutoff_ms,
        settlement_delay_ms: opt.settlement_delay_ms,
        delist_after_ms: opt.delist_after_ms,
        max_positions: opt.max_positions,
        min_sources: opt.min_sources,
        quorum_bps: opt.quorum_bps,
        max_source_age_ms: opt.max_source_age_ms,
        page_limit: opt.page_limit,
    };
    let mut worker =
        ExpiryWorker::new(client, config, sources).map_err(|error| anyhow::anyhow!("{error}"))?;
    println!(
        "options-expiry: contract={} ledger={}",
        opt.contract,
        opt.ledger_addr.join(",")
    );
    let mut ticker = tokio::time::interval(Duration::from_millis(opt.interval_ms.max(50)));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut last_phase: Option<String> = None;
    loop {
        tokio::select! {
            _ = matchengine_options_ledger::shutdown_signal() => break,
            _ = ticker.tick() => {
                match worker.tick(now_ms()).await {
                    Ok(stats) => {
                        // One line per phase change (and while cancelling or
                        // settling) instead of one per poll: a supervisor runs
                        // one child per contract, so per-tick info logs would
                        // dominate a large chain's CPU.
                        let progressed = stats.open_orders_cancelled > 0
                            || stats.pages_settled > 0
                            || last_phase.as_deref() != Some(stats.phase.as_str());
                        if progressed {
                            tracing::info!(?stats, "expiry tick");
                            last_phase = Some(stats.phase.clone());
                        } else {
                            tracing::debug!(?stats, "expiry tick");
                        }
                        if opt.once {
                            println!("{}", serde_json::to_string_pretty(&stats)?);
                            break;
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "expiry tick failed");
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
