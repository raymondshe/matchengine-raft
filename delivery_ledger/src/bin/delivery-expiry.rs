//! Delivery expiry phase driver.
//!
//! ```text
//! delivery-expiry --ledger-addr 127.0.0.1:7200 --contract 1 \
//!   --mark-addr 127.0.0.1:7500
//! ```
//!
//! One process drives every contract in the cell. `delivery-mark`'s
//! `/v1/settlement/{contract}` is the primary settlement source; an optional
//! `--settlement-price` is a static lab/DR fallback with a synthesized sample
//! window from `--settlement-window-ms`/`--settlement-samples`. Each contract
//! keeps independent phase/cancel/settlement state; a failing contract never
//! blocks the rest of the cell.

use std::collections::BTreeMap;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use anyhow::Context;
use clap::Parser;
use matchengine_delivery_ledger::client::DeliveryLedgerClient;
use matchengine_delivery_ledger::expiry::ExpiryConfig;
use matchengine_delivery_ledger::expiry::ExpiryWorkerSet;
use matchengine_delivery_ledger::mark::DEFAULT_SETTLEMENT_SAMPLES;
use matchengine_delivery_ledger::mark::DEFAULT_SETTLEMENT_WINDOW_MS;
use matchengine_raft::order_book::Fixed;
use matchengine_service::FailureLog;
use tokio::time::MissedTickBehavior;

#[derive(Parser, Debug)]
#[command(about = "Delivery expiry, halt/cancel and settlement worker")]
struct Opt {
    /// Delivery-ledger API address; repeat for a voter set.
    #[arg(long, default_value = "127.0.0.1:7200", num_args = 1..)]
    ledger_addr: Vec<String>,
    /// Replicated contract ids to drive (repeatable or space-separated).
    #[arg(long, default_value = "1", num_args = 1..)]
    contract: Vec<u32>,
    /// Scan cadence in milliseconds.
    #[arg(long, default_value_t = 1_000)]
    interval_ms: u64,
    /// Positions settled per replicated page.
    #[arg(long, default_value_t = 1_000)]
    max_positions: u32,
    /// Working orders cancelled per scan.
    #[arg(long, default_value_t = 128)]
    page_limit: usize,
    /// `delivery-mark` service address for the primary settlement window.
    #[arg(long)]
    mark_addr: Option<String>,
    /// Optional static fallback settlement price (lab/DR).
    #[arg(long)]
    settlement_price: Option<String>,
    /// Contract ids to administratively close instead of following the expiry
    /// calendar (repeatable/comma-separated).
    #[arg(long = "admin-close", value_delimiter = ',')]
    admin_close: Vec<u32>,
    /// Explicit administrative-close prices as `contract=price`
    /// (repeatable/comma-separated).
    #[arg(long = "admin-close-price", value_delimiter = ',')]
    admin_close_prices: Vec<String>,
    /// Rolling settlement window length for the static fallback.
    #[arg(long, default_value_t = DEFAULT_SETTLEMENT_WINDOW_MS)]
    settlement_window_ms: u64,
    /// Minimum samples synthesized for the static fallback.
    #[arg(long, default_value_t = DEFAULT_SETTLEMENT_SAMPLES)]
    settlement_samples: u32,
    /// Grace before force-expiring working orders after ExpiryHalt.
    #[arg(long, default_value_t = 30_000)]
    cancel_grace_ms: u64,
    /// Contracts advanced concurrently per tick.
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

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    let opt = Opt::parse();
    anyhow::ensure!(opt.interval_ms > 0, "--interval-ms must be positive");
    anyhow::ensure!(
        (1..=4_096).contains(&opt.max_positions),
        "--max-positions must be 1..=4096"
    );
    anyhow::ensure!(
        (1..=4_096).contains(&opt.page_limit),
        "--page-limit must be 1..=4096"
    );
    anyhow::ensure!(
        opt.settlement_window_ms > 0,
        "--settlement-window-ms must be positive"
    );
    anyhow::ensure!(
        opt.settlement_samples > 0,
        "--settlement-samples must be positive"
    );
    anyhow::ensure!(!opt.contract.is_empty(), "--contract is required");
    let settlement_price = opt
        .settlement_price
        .as_deref()
        .map(|value| {
            value
                .parse::<Fixed>()
                .with_context(|| format!("parse --settlement-price {value:?}"))
        })
        .transpose()?;
    if let Some(price) = settlement_price {
        anyhow::ensure!(price > Fixed::ZERO, "--settlement-price must be positive");
    }
    let admin_close: std::collections::BTreeSet<u32> = opt.admin_close.iter().copied().collect();
    let mut admin_close_prices: std::collections::BTreeMap<u32, Fixed> =
        std::collections::BTreeMap::new();
    for entry in &opt.admin_close_prices {
        let (contract, price) = entry.split_once('=').ok_or_else(|| {
            anyhow::anyhow!("--admin-close-price expects contract=price, got {entry:?}")
        })?;
        let contract: u32 = contract
            .trim()
            .parse()
            .with_context(|| format!("invalid --admin-close-price contract in {entry:?}"))?;
        let price: Fixed = price
            .trim()
            .parse()
            .with_context(|| format!("invalid --admin-close-price price in {entry:?}"))?;
        anyhow::ensure!(price > Fixed::ZERO, "--admin-close-price must be positive");
        anyhow::ensure!(
            admin_close.contains(&contract),
            "--admin-close-price contract {contract} is not listed in --admin-close"
        );
        if let Some(previous) = admin_close_prices.insert(contract, price) {
            anyhow::ensure!(
                previous == price,
                "--admin-close-price repeats contract {contract} with a conflicting price"
            );
        }
    }
    for contract in &admin_close {
        anyhow::ensure!(
            opt.contract.contains(contract),
            "--admin-close contract {contract} is not listed in --contract"
        );
    }
    let client = DeliveryLedgerClient::connect_lazy_uris(&opt.ledger_addr)
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let configs: Vec<ExpiryConfig> = opt
        .contract
        .iter()
        .copied()
        .map(|contract| ExpiryConfig {
            contract,
            mark_addr: opt.mark_addr.clone(),
            settlement_price,
            admin_close: admin_close.contains(&contract),
            admin_close_price: admin_close_prices.get(&contract).copied(),
            settlement_window_ms: opt.settlement_window_ms,
            settlement_samples: opt.settlement_samples,
            max_positions: opt.max_positions,
            page_limit: opt.page_limit,
            cancel_grace_ms: opt.cancel_grace_ms,
        })
        .collect();
    let mut workers = ExpiryWorkerSet::new(client, configs).map_err(anyhow::Error::msg)?;
    println!(
        "delivery-expiry: contracts={:?} admin_close={:?} ledger={} mark={:?} fallback_price={:?} window_ms={} samples={}",
        workers.contracts(),
        admin_close,
        opt.ledger_addr.join(","),
        opt.mark_addr,
        settlement_price,
        opt.settlement_window_ms,
        opt.settlement_samples
    );
    let mut ticker = tokio::time::interval(Duration::from_millis(opt.interval_ms.max(50)));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut last_phase: BTreeMap<u32, String> = BTreeMap::new();
    let mut failure_logs: BTreeMap<String, FailureLog> = BTreeMap::new();
    loop {
        tokio::select! {
            _ = matchengine_delivery_ledger::shutdown_signal() => break,
            _ = ticker.tick() => {
                let results = workers.tick_concurrent(now_ms(), opt.concurrency).await;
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
                                || stats.positions_settled > 0
                                || stats.conditionals_cancelled > 0
                                || changed;
                            if changed {
                                last_phase.insert(contract, stats.phase.clone());
                            }
                            if progressed {
                                tracing::info!(?stats, "delivery expiry tick");
                            } else {
                                tracing::debug!(?stats, "delivery expiry tick");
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
                            "delivery expiry tick failed; retrying"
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
                            "delivery expiry tick recovered"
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
