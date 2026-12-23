//! Options expiry phase driver.
//!
//! ```text
//! options-expiry --ledger-addr 127.0.0.1:7200 --contract 1 \
//!   --settlement-url https://index-a.example/qqq \
//!   --settlement-url https://index-b.example/qqq \
//!   --min-sources 2
//! ```
//!
//! One process drives every contract in the cell, or the per-contract terms
//! rendered into `--contracts-file`:
//!
//! ```text
//! options-expiry --ledger-addr 127.0.0.1:7200 \
//!   --contracts-file /etc/options/expiry-0.json
//! ```
//!
//! Each contract keeps an independent phase/settlement state; a failing
//! series never blocks the rest of the cell.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use anyhow::Context;
use clap::Parser;
use matchengine_options_ledger::client::OptionLedgerClient;
use matchengine_options_ledger::expiry::ExpiryConfig;
use matchengine_options_ledger::expiry::ExpiryConfigFile;
use matchengine_options_ledger::expiry::ExpiryWorkerSet;
use matchengine_options_ledger::expiry::SettlementSource;
use matchengine_raft::order_book::Fixed;
use matchengine_service::FailureLog;
use tokio::time::MissedTickBehavior;

#[derive(Parser, Debug)]
#[command(about = "Options expiry, halt/cancel and cash-settlement worker")]
struct Opt {
    /// Options-ledger API address; repeat for a voter set.
    #[arg(long, default_value = "127.0.0.1:7200", num_args = 1..)]
    ledger_addr: Vec<String>,
    /// Replicated contract ids to drive. Every id shares the timing and
    /// settlement flags below; use `--contracts-file` for per-contract terms.
    #[arg(long, default_value = "1", num_args = 1..)]
    contract: Vec<u32>,
    /// Per-contract config rendered by the control plane (one child per
    /// cell). Takes precedence over `--contract` and the timing flags.
    #[arg(long)]
    contracts_file: Option<PathBuf>,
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
    /// Contracts advanced concurrently. Bounds a stalled settlement-source
    /// tail across contracts in one batched child.
    #[arg(long, default_value_t = 8)]
    concurrency: usize,
    /// Run one tick, print the stats and exit.
    #[arg(long, action = clap::ArgAction::SetTrue)]
    once: bool,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

fn template_sources(opt: &Opt) -> anyhow::Result<Vec<SettlementSource>> {
    let mut sources = Vec::new();
    if let Some(price) = &opt.settlement_price {
        sources.push(SettlementSource::Static(
            price.parse::<Fixed>().context("parse --settlement-price")?,
        ));
    }
    for file in &opt.settlement_files {
        sources.push(SettlementSource::File(file.clone()));
    }
    for url in &opt.settlement_urls {
        sources.push(SettlementSource::Http(url.clone()));
    }
    if sources.is_empty() {
        anyhow::bail!(
            "at least one --settlement-price, --settlement-file or --settlement-url is required \
             (or pass --contracts-file)"
        );
    }
    Ok(sources)
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    let opt = Opt::parse();
    let client = OptionLedgerClient::connect_lazy_uris(&opt.ledger_addr)
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let mut worker = if let Some(path) = &opt.contracts_file {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let file: ExpiryConfigFile =
            serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
        ExpiryWorkerSet::from_file(client, file, opt.page_limit, opt.max_positions)
            .map_err(|error| anyhow::anyhow!("{error}"))?
            .with_discovery()
    } else {
        let sources = template_sources(&opt)?;
        let template = ExpiryConfig {
            contract: opt.contract.first().copied().unwrap_or(1),
            open_ts: opt.open_ts,
            cutoff_before_last_trade_ms: opt.cutoff_ms,
            settlement_delay_ms: opt.settlement_delay_ms,
            delist_after_ms: opt.delist_after_ms,
            max_positions: opt.max_positions,
            min_sources: opt.min_sources,
            quorum_bps: opt.quorum_bps,
            max_source_age_ms: opt.max_source_age_ms,
            page_limit: opt.page_limit,
            admin_close: false,
            admin_close_price: String::new(),
        };
        ExpiryWorkerSet::from_template(client, opt.contract.clone(), template, sources)
            .map_err(|error| anyhow::anyhow!("{error}"))?
            .with_discovery()
    };
    println!(
        "options-expiry: contracts={:?} ledger={}",
        worker.contracts(),
        opt.ledger_addr.join(",")
    );
    let mut ticker = tokio::time::interval(Duration::from_millis(opt.interval_ms.max(50)));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    // One phase per contract: a chain-wide 146-contract child logs only the
    // transitions, never one line per contract per poll.
    let mut last_phase: BTreeMap<u32, String> = BTreeMap::new();
    let mut failure_logs: BTreeMap<String, FailureLog> = BTreeMap::new();
    loop {
        tokio::select! {
            _ = matchengine_options_ledger::shutdown_signal() => break,
            _ = ticker.tick() => {
                let results = worker.tick_concurrent(now_ms(), opt.concurrency).await;
                let mut rows = Vec::new();
                let mut failures = Vec::new();
                let mut failure_classes: BTreeMap<String, (u32, usize)> = BTreeMap::new();
                for (contract, result) in results {
                    match result {
                        Ok(stats) => {
                            let changed = last_phase.get(&contract) != Some(&stats.phase);
                            let progressed = stats.open_orders_cancelled > 0
                                || stats.open_orders_expired > 0
                                || stats.pages_settled > 0
                                || changed;
                            if changed {
                                last_phase.insert(contract, stats.phase.clone());
                            }
                            if progressed {
                                tracing::info!(?stats, "expiry tick");
                            } else {
                                tracing::debug!(?stats, "expiry tick");
                            }
                            rows.push(stats);
                        }
                        Err(error) => {
                            let message = error.to_string();
                            let entry = failure_classes
                                .entry(message.clone())
                                .or_insert((contract, 0));
                            entry.1 += 1;
                            failures.push((contract, message));
                        }
                    }
                }
                let mut active_classes = std::collections::BTreeSet::new();
                for (error, (contract, contracts)) in failure_classes {
                    active_classes.insert(error.clone());
                    let log = failure_logs
                        .entry(error.clone())
                        .or_insert_with(|| FailureLog::new(Duration::from_secs(30)));
                    if let Some(notice) = log.fail() {
                        tracing::warn!(
                            contract,
                            contracts,
                            %error,
                            attempts = notice.attempts,
                            elapsed_ms = notice.elapsed_ms,
                            suppressed = notice.suppressed,
                            "expiry tick failed; retrying"
                        );
                    }
                }
                failure_logs.retain(|error, log| {
                    if active_classes.contains(error) {
                        return true;
                    }
                    if let Some(recovered) = log.succeed() {
                        tracing::info!(
                            %error,
                            attempts = recovered.attempts,
                            elapsed_ms = recovered.elapsed_ms,
                            suppressed = recovered.suppressed,
                            "expiry tick recovered"
                        );
                    }
                    false
                });
                if failure_logs.len() > 64 {
                    failure_logs.clear();
                }
                if opt.once {
                    if rows.len() == 1 && failures.is_empty() {
                        println!("{}", serde_json::to_string_pretty(&rows[0])?);
                    } else {
                        println!("{}", serde_json::to_string_pretty(&rows)?);
                    }
                    if rows.is_empty() && !failures.is_empty() {
                        return Err(anyhow::anyhow!(
                            "every contract failed: {}",
                            failures
                                .iter()
                                .map(|(contract, error)| format!("{contract}: {error}"))
                                .collect::<Vec<_>>()
                                .join("; ")
                        ));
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
