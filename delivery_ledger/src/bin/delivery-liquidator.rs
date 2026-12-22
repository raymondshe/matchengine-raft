//! Delivery mark-price liquidation worker.
//!
//! The worker is a proposer, not a position owner. It reads the live mark and
//! a bounded page of the ledger's per-contract risk index, sizes an inverse
//! partial-first reduce-only close, and submits `StartLiquidationAuction`
//! decisions in a batch. The ledger validates the mark epoch, position
//! sequence and health, computes the bankruptcy price and creates the
//! auction/ADL/backstop records; the dispatcher remains the sole engine writer.
//!
//! New proposals are only made while the contract is `Trading` or `CloseOnly`;
//! the worker stops on `ExpiryHalt`, `Settling`, `Settled` and `Delisted`.

use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use anyhow::Context;
use clap::Parser;
use matchengine_delivery_ledger::client::DeliveryLedgerClient;
use matchengine_delivery_ledger::liquidation::default_max_fraction;
use matchengine_delivery_ledger::liquidation::default_target_health;
use matchengine_delivery_ledger::liquidation::propose_liquidation;
use matchengine_delivery_ledger::liquidation::status_allows_liquidation;
use matchengine_delivery_ledger::mark::MarkHttpClient;
use matchengine_delivery_ledger::types::DeliveryCommand;
use matchengine_delivery_ledger::types::DeliveryOutcome;
use matchengine_raft::order_book::Fixed;
use matchengine_service::FailureLog;
use tokio::time::MissedTickBehavior;
use tracing::debug;
use tracing::info;
use tracing::warn;

#[derive(Parser, Debug)]
#[command(about = "Delivery mark-price liquidation proposer")]
struct Opt {
    /// Delivery ledger API address (`host:port` or `http://` URI).
    #[arg(long, default_value = "127.0.0.1:7200")]
    ledger_addr: String,
    /// Replicated contract ids (repeatable or space-separated).
    #[arg(long, default_value = "1", num_args = 1..)]
    contract: Vec<u32>,
    /// `delivery-mark` service address.
    #[arg(long, default_value = "127.0.0.1:7500")]
    mark_addr: String,
    /// Scan cadence in milliseconds.
    #[arg(long, default_value_t = 1_000)]
    interval_ms: u64,
    /// Liquidation candidates read per contract per scan.
    #[arg(long, default_value_t = 128)]
    page_limit: usize,
    /// Maximum new decisions submitted across all contracts per scan.
    #[arg(long, default_value_t = 32)]
    max_decisions: usize,
    /// Worker id recorded in decision evidence/logs.
    #[arg(long, default_value_t = 1)]
    worker_id: u64,
}

#[derive(Debug, Clone, Copy, Default)]
struct LiquidatorStats {
    scans: u64,
    candidates: u64,
    submitted: u64,
    skipped: u64,
    failures: u64,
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
        (1..=4_096).contains(&opt.page_limit),
        "--page-limit must be 1..=4096"
    );
    anyhow::ensure!(opt.max_decisions > 0, "--max-decisions must be positive");
    anyhow::ensure!(!opt.contract.is_empty(), "--contract is required");
    let mut contracts = opt.contract.clone();
    contracts.sort_unstable();
    contracts.dedup();
    let client = DeliveryLedgerClient::connect_lazy_uri(&opt.ledger_addr)
        .with_context(|| format!("connect delivery ledger {}", opt.ledger_addr))?;
    let mark = MarkHttpClient::new(&opt.mark_addr).map_err(anyhow::Error::msg)?;
    let evidence = format!("delivery-liquidator:{}", opt.worker_id);
    let target_health = default_target_health();
    let max_fraction = default_max_fraction();
    info!(
        ledger = %opt.ledger_addr,
        mark = %opt.mark_addr,
        contracts = ?contracts,
        interval_ms = opt.interval_ms,
        page_limit = opt.page_limit,
        max_decisions = opt.max_decisions,
        worker_id = opt.worker_id,
        "delivery liquidator starting"
    );

    let mut stats = LiquidatorStats::default();
    let mut mark_failures = FailureLog::new(Duration::from_secs(30));
    let mut ledger_failures = FailureLog::new(Duration::from_secs(30));
    let mut batch_failures = FailureLog::new(Duration::from_secs(30));
    let mut ticker = tokio::time::interval(Duration::from_millis(opt.interval_ms.max(10)));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            _ = matchengine_delivery_ledger::shutdown_signal() => {
                info!("delivery liquidator shutting down");
                break;
            }
        }
        stats.scans += 1;
        let now = now_ms();
        let mut proposals = Vec::new();
        'contracts: for contract in &contracts {
            if proposals.len() >= opt.max_decisions {
                break;
            }
            let spec = match client.contract(*contract).await {
                Ok(Some(spec)) => spec,
                Ok(None) => {
                    debug!(
                        contract,
                        "delivery liquidator skipped unconfigured contract"
                    );
                    continue;
                }
                Err(error) => {
                    stats.failures += 1;
                    if let Some(notice) = ledger_failures.fail() {
                        warn!(
                            contract,
                            %error,
                            attempts = notice.attempts,
                            elapsed_ms = notice.elapsed_ms,
                            suppressed = notice.suppressed,
                            "delivery liquidator contract read failed"
                        );
                    }
                    continue;
                }
            };
            if !status_allows_liquidation(spec.status) {
                debug!(
                    contract,
                    status = spec.status.as_str(),
                    "delivery liquidator stopped for contract lifecycle phase"
                );
                continue;
            }
            let view = match mark.view(*contract).await {
                Ok(Some(view)) => view,
                Ok(None) => {
                    if let Some(notice) = mark_failures.fail() {
                        warn!(
                            contract,
                            attempts = notice.attempts,
                            elapsed_ms = notice.elapsed_ms,
                            suppressed = notice.suppressed,
                            "delivery mark not published; contract scan skipped"
                        );
                    }
                    continue;
                }
                Err(error) => {
                    stats.failures += 1;
                    if let Some(notice) = mark_failures.fail() {
                        warn!(
                            contract,
                            %error,
                            attempts = notice.attempts,
                            elapsed_ms = notice.elapsed_ms,
                            suppressed = notice.suppressed,
                            "delivery mark unavailable; contract scan skipped"
                        );
                    }
                    continue;
                }
            };
            if !view.healthy || view.mark <= Fixed::ZERO {
                if let Some(notice) = mark_failures.fail() {
                    warn!(
                        contract,
                        reason = %view.reason,
                        attempts = notice.attempts,
                        elapsed_ms = notice.elapsed_ms,
                        suppressed = notice.suppressed,
                        "delivery mark unhealthy; new liquidation decisions halted"
                    );
                }
                continue;
            }
            if view.live && !view.has_live_source() {
                if let Some(notice) = mark_failures.fail() {
                    warn!(
                        contract,
                        sources = ?view.sources,
                        attempts = notice.attempts,
                        elapsed_ms = notice.elapsed_ms,
                        suppressed = notice.suppressed,
                        "delivery mark lacks live source provenance; new liquidation decisions halted"
                    );
                }
                continue;
            }
            if now.saturating_sub(view.timestamp_ms) > spec.max_mark_age_ms {
                if let Some(notice) = mark_failures.fail() {
                    warn!(
                        contract,
                        max_mark_age_ms = spec.max_mark_age_ms,
                        attempts = notice.attempts,
                        elapsed_ms = notice.elapsed_ms,
                        suppressed = notice.suppressed,
                        "delivery mark stale; new liquidation decisions halted"
                    );
                }
                continue;
            }
            if let Some(recovered) = mark_failures.succeed() {
                info!(
                    contract,
                    attempts = recovered.attempts,
                    elapsed_ms = recovered.elapsed_ms,
                    suppressed = recovered.suppressed,
                    "delivery mark view recovered"
                );
            }
            let candidates = match client
                .liquidations(*contract, view.mark, opt.page_limit)
                .await
            {
                Ok(candidates) => candidates,
                Err(error) => {
                    stats.failures += 1;
                    if let Some(notice) = ledger_failures.fail() {
                        warn!(
                            contract,
                            %error,
                            attempts = notice.attempts,
                            elapsed_ms = notice.elapsed_ms,
                            suppressed = notice.suppressed,
                            "delivery liquidation scan failed; retrying"
                        );
                    }
                    continue;
                }
            };
            stats.candidates += candidates.len() as u64;
            for risk in candidates {
                if proposals.len() >= opt.max_decisions {
                    break 'contracts;
                }
                let position = match client.position(risk.user, *contract).await {
                    Ok(Some(view)) => view.position,
                    Ok(None) => {
                        stats.skipped += 1;
                        continue;
                    }
                    Err(error) => {
                        stats.failures += 1;
                        stats.skipped += 1;
                        if let Some(notice) = ledger_failures.fail() {
                            warn!(
                                contract,
                                user = risk.user,
                                %error,
                                attempts = notice.attempts,
                                elapsed_ms = notice.elapsed_ms,
                                suppressed = notice.suppressed,
                                "delivery liquidation candidate position read failed"
                            );
                        }
                        continue;
                    }
                };
                match propose_liquidation(
                    &risk,
                    &position,
                    &spec,
                    view.epoch,
                    view.mark,
                    target_health,
                    max_fraction,
                ) {
                    Some(proposal) => proposals.push(proposal),
                    None => stats.skipped += 1,
                }
            }
        }
        if proposals.is_empty() {
            continue;
        }
        let commands: Vec<DeliveryCommand> = proposals
            .iter()
            .map(|proposal| proposal.command(&evidence))
            .collect();
        let count = commands.len();
        match client.submit_batch(&commands).await {
            Ok(responses) if responses.len() == count => {
                if let Some(recovered) = ledger_failures.succeed() {
                    info!(
                        attempts = recovered.attempts,
                        elapsed_ms = recovered.elapsed_ms,
                        suppressed = recovered.suppressed,
                        "delivery liquidation ledger recovered"
                    );
                }
                for (proposal, response) in proposals.iter().zip(responses) {
                    match response.outcome {
                        DeliveryOutcome::Liquidation {
                            volume,
                            bankruptcy_price,
                            ..
                        } => {
                            stats.submitted += 1;
                            info!(
                                contract = proposal.contract,
                                user = proposal.user,
                                volume = %volume,
                                bankruptcy_price = %bankruptcy_price,
                                mark = %proposal.mark,
                                decision_id = proposal.decision_id,
                                "delivery liquidation started"
                            );
                        }
                        DeliveryOutcome::Rejected { code } => {
                            stats.skipped += 1;
                            debug!(
                                contract = proposal.contract,
                                user = proposal.user,
                                code = code.as_str(),
                                "delivery liquidation deferred"
                            );
                        }
                        other => {
                            stats.failures += 1;
                            warn!(
                                contract = proposal.contract,
                                user = proposal.user,
                                ?other,
                                "unexpected delivery liquidation response"
                            );
                        }
                    }
                }
            }
            Ok(responses) => {
                stats.failures += 1;
                warn!(
                    expected = count,
                    actual = responses.len(),
                    "delivery liquidation batch response mismatch"
                );
            }
            Err(error) => {
                stats.failures += 1;
                if let Some(notice) = batch_failures.fail() {
                    warn!(
                        %error,
                        decisions = count,
                        attempts = notice.attempts,
                        elapsed_ms = notice.elapsed_ms,
                        suppressed = notice.suppressed,
                        "delivery liquidation batch submission failed; retrying"
                    );
                }
            }
        }
    }
    println!(
        "delivery liquidator stopped: scans={} candidates={} submitted={} skipped={} failures={}",
        stats.scans, stats.candidates, stats.submitted, stats.skipped, stats.failures
    );
    Ok(())
}
