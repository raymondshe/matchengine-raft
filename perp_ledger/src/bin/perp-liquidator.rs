//! Perpetual mark-price liquidation worker (#46f).
//!
//! The worker is a proposer, not a position owner. It reads the live mark and a
//! bounded page of the ledger's per-instrument risk index, sizes an incremental
//! reduce-only close, and submits a replicated `StartLiquidation` decision. The
//! ledger validates the mark epoch, position sequence and health, computes the
//! bankruptcy price and creates the order/outbox record; the dispatcher remains
//! the sole engine writer.
//!
//! ```text
//! perp-liquidator --ledger-addr 127.0.0.1:7200 --mark-addr 127.0.0.1:7300 \
//!   --instrument 1 --target-health 1.25 --budget 32 \
//!   --cell-budget 64 --notional-budget 500000
//! ```

use std::collections::HashMap;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use anyhow::Context;
use clap::Parser;
use matchengine_perp_ledger::client::PerpLedgerClient;
use matchengine_perp_ledger::liquidation::liquidation_decision_id;
use matchengine_perp_ledger::liquidation::target_volume;
use matchengine_perp_ledger::mark::MarkHttpClient;
use matchengine_perp_ledger::submit::MAX_BATCH_COMMANDS;
use matchengine_perp_ledger::types::InstrumentSpec;
use matchengine_perp_ledger::types::PerpCommand;
use matchengine_perp_ledger::types::PerpOutcome;
use matchengine_raft::order_book::Fixed;
use matchengine_service::FailureLog;
use tokio::time::MissedTickBehavior;
use tracing::debug;
use tracing::info;
use tracing::warn;

#[derive(Parser, Debug)]
#[command(about = "Perpetual mark-price liquidation proposer")]
struct Opt {
    /// Perp ledger API address.
    #[arg(long, default_value = "127.0.0.1:7200")]
    ledger_addr: String,
    /// Index/mark service address.
    #[arg(long, default_value = "127.0.0.1:7300")]
    mark_addr: String,
    /// Replicated instrument ids; repeat for a multi-instrument cell.
    #[arg(long, default_value = "1", num_args = 1..)]
    instrument: Vec<u32>,
    /// Scan cadence.
    #[arg(long, default_value_t = 1000)]
    interval_ms: u64,
    /// Candidates read per instrument per scan.
    #[arg(long, default_value_t = 128)]
    limit: usize,
    /// New decisions submitted per instrument per scan.
    #[arg(long, default_value_t = 32)]
    budget: usize,
    /// New decisions submitted across the whole cell per scan. 0 keeps the
    /// per-instrument `--budget` as the only decision cap.
    #[arg(long, default_value_t = 0)]
    cell_budget: usize,
    /// Maximum quote notional of new decisions per cell scan, in quote units.
    /// 0 disables the notional cap.
    #[arg(long, default_value = "0")]
    notional_budget: String,
    /// Minimum delay before retrying a user/instrument whose liquidation did
    /// not close the position (for example an IOC with no book liquidity).
    /// `0` disables the backoff.
    #[arg(long, default_value_t = 60_000)]
    retry_ms: u64,
    /// Target health after a partial close (1.05–2.0).
    #[arg(long, default_value = "1.25")]
    target_health: String,
    /// Maximum fraction of the position in one proposal (0.05–1.0).
    #[arg(long, default_value = "1.0")]
    max_fraction: String,
    /// Cancel ADL/backstop auction orders that have rested this long. 0
    /// disables the sweep.
    #[arg(long, default_value_t = 60_000)]
    risk_order_ttl_ms: u64,
    /// Cadence for the stale risk-order sweep.
    #[arg(long, default_value_t = 5_000)]
    risk_sweep_ms: u64,
    /// Log proposals without submitting them.
    #[arg(long, action = clap::ArgAction::SetTrue)]
    dry_run: bool,
}

struct PendingLiquidation {
    user: u64,
    health: Fixed,
    decision_id: u128,
    notional: Fixed,
    command: PerpCommand,
}

/// Submit one collected page as one ledger `Batch` entry. The notional for
/// every queued decision is reserved before submission and refunded when the
/// ledger rejects it, so the cell budget remains exact.
#[allow(clippy::too_many_arguments)]
async fn submit_pending(
    client: &PerpLedgerClient,
    instrument: u32,
    mark: Fixed,
    pending: &mut Vec<PendingLiquidation>,
    submitted: &mut usize,
    skipped: &mut usize,
    cell_submitted: &mut usize,
    notional_left: &mut Option<Fixed>,
    ledger_failures: &mut FailureLog,
    ledger_failed: &mut bool,
) {
    if pending.is_empty() {
        return;
    }
    let commands: Vec<PerpCommand> = pending.iter().map(|item| item.command.clone()).collect();
    let count = pending.len();
    match client.submit_batch(&commands).await {
        Ok(responses) if responses.len() == count => {
            let mut refund = Fixed::ZERO;
            for (item, response) in pending.drain(..).zip(responses) {
                match response.outcome {
                    PerpOutcome::Liquidation { volume, .. } => {
                        *submitted += 1;
                        *cell_submitted += 1;
                        info!(
                            instrument,
                            user = item.user,
                            volume = %volume,
                            health = %item.health,
                            mark = %mark,
                            decision_id = item.decision_id,
                            "liquidation started"
                        );
                    }
                    PerpOutcome::Rejected { code } => {
                        refund += item.notional;
                        *skipped += 1;
                        debug!(
                            instrument,
                            user = item.user,
                            code = code.as_str(),
                            "liquidation deferred"
                        );
                    }
                    other => {
                        refund += item.notional;
                        *skipped += 1;
                        warn!(
                            instrument,
                            user = item.user,
                            ?other,
                            "unexpected liquidation response"
                        );
                    }
                }
            }
            refund_notional(notional_left, refund);
        }
        Ok(responses) => {
            warn!(
                instrument,
                expected = count,
                actual = responses.len(),
                "liquidation batch response mismatch"
            );
            *skipped += count;
            refund_pending(notional_left, pending);
        }
        Err(error) => {
            *ledger_failed = true;
            if let Some(notice) = ledger_failures.fail() {
                warn!(
                    instrument,
                    decisions = count,
                    %error,
                    attempts = notice.attempts,
                    elapsed_ms = notice.elapsed_ms,
                    suppressed = notice.suppressed,
                    "liquidation batch submission failed; retrying"
                );
            }
            *skipped += count;
            refund_pending(notional_left, pending);
        }
    }
}

fn refund_pending(notional_left: &mut Option<Fixed>, pending: &mut Vec<PendingLiquidation>) {
    let refund = pending
        .iter()
        .fold(Fixed::ZERO, |total, item| total + item.notional);
    refund_notional(notional_left, refund);
    pending.clear();
}

fn refund_notional(notional_left: &mut Option<Fixed>, notional: Fixed) {
    if let Some(left) = notional_left {
        *left += notional;
    }
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    let opt = Opt::parse();
    anyhow::ensure!(opt.interval_ms > 0, "--interval-ms must be positive");
    anyhow::ensure!(
        opt.limit > 0 && opt.limit <= 4096,
        "--limit must be 1..=4096"
    );
    anyhow::ensure!(opt.budget > 0, "--budget must be positive");
    let notional_budget = opt
        .notional_budget
        .parse::<Fixed>()
        .context("--notional-budget")?;
    anyhow::ensure!(
        notional_budget >= Fixed::ZERO,
        "--notional-budget must be non-negative"
    );
    let target_health = opt
        .target_health
        .parse::<Fixed>()
        .context("--target-health")?;
    anyhow::ensure!(
        target_health > Fixed::from_units(1) && target_health <= Fixed::from_units(2),
        "--target-health must be in (1, 2]"
    );
    let max_fraction = opt
        .max_fraction
        .parse::<Fixed>()
        .context("--max-fraction")?;
    anyhow::ensure!(
        max_fraction > Fixed::ZERO && max_fraction <= Fixed::from_units(1),
        "--max-fraction must be in (0, 1]"
    );

    let client = PerpLedgerClient::connect_lazy_uri(&opt.ledger_addr)
        .with_context(|| format!("connect perp ledger {}", opt.ledger_addr))?;
    let mark = MarkHttpClient::new(&opt.mark_addr).map_err(anyhow::Error::msg)?;
    let mut instruments = Vec::new();
    for id in &opt.instrument {
        let spec = wait_for_instrument(&client, *id).await?;
        info!(
            instrument = id,
            max_order = %spec.max_order,
            price_band_bps = spec.price_band_bps,
            "liquidation worker tracking instrument"
        );
        instruments.push(spec);
    }

    let mut last_attempt: HashMap<(u32, u64), u64> = HashMap::new();
    let mut risk_first_seen: HashMap<String, u64> = HashMap::new();
    let mut last_risk_sweep = 0u64;
    let mut mark_failures = FailureLog::new(Duration::from_secs(30));
    let mut ledger_failures = FailureLog::new(Duration::from_secs(30));
    let mut sweep_failures = FailureLog::new(Duration::from_secs(30));
    let mut ticker = tokio::time::interval(Duration::from_millis(opt.interval_ms));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            _ = matchengine_perp_ledger::shutdown_signal() => {
                info!("liquidation worker shutting down");
                return Ok(());
            }
        }
        let now = now_ms();
        if opt.retry_ms > 0 {
            let horizon = opt.retry_ms.saturating_mul(4).max(60_000);
            last_attempt.retain(|_, at| now.saturating_sub(*at) < horizon);
        }
        let mut cell_submitted = 0usize;
        let mut notional_left = (notional_budget > Fixed::ZERO).then_some(notional_budget);
        'instruments: for spec in &instruments {
            if opt.cell_budget > 0 && cell_submitted >= opt.cell_budget {
                break;
            }
            let mut ledger_failed = false;
            let view = match mark.view(spec.instrument_id).await {
                Ok(Some(view)) => view,
                Ok(None) => {
                    if let Some(notice) = mark_failures.fail() {
                        warn!(
                            instrument = spec.instrument_id,
                            attempts = notice.attempts,
                            elapsed_ms = notice.elapsed_ms,
                            suppressed = notice.suppressed,
                            "mark not published; scan skipped"
                        );
                    }
                    continue;
                }
                Err(error) => {
                    if let Some(notice) = mark_failures.fail() {
                        warn!(
                            instrument = spec.instrument_id,
                            %error,
                            attempts = notice.attempts,
                            elapsed_ms = notice.elapsed_ms,
                            suppressed = notice.suppressed,
                            "mark unavailable; scan skipped"
                        );
                    }
                    continue;
                }
            };
            if !view.healthy {
                if let Some(notice) = mark_failures.fail() {
                    warn!(
                        instrument = spec.instrument_id,
                        reason = %view.reason,
                        attempts = notice.attempts,
                        elapsed_ms = notice.elapsed_ms,
                        suppressed = notice.suppressed,
                        "mark unhealthy; new liquidation decisions halted"
                    );
                }
                continue;
            }
            if !view.fresh_at(now, spec.max_mark_age_ms) {
                if let Some(notice) = mark_failures.fail() {
                    warn!(
                        instrument = spec.instrument_id,
                        max_mark_age_ms = spec.max_mark_age_ms,
                        attempts = notice.attempts,
                        elapsed_ms = notice.elapsed_ms,
                        suppressed = notice.suppressed,
                        "mark stale; new liquidation decisions halted"
                    );
                }
                continue;
            }
            if let Some(recovered) = mark_failures.succeed() {
                info!(
                    instrument = spec.instrument_id,
                    attempts = recovered.attempts,
                    elapsed_ms = recovered.elapsed_ms,
                    suppressed = recovered.suppressed,
                    "mark view recovered"
                );
            }
            let candidates = match client
                .liquidations(spec.instrument_id, view.mark, opt.limit)
                .await
            {
                Ok(candidates) => candidates,
                Err(error) => {
                    if let Some(notice) = ledger_failures.fail() {
                        warn!(
                            instrument = spec.instrument_id,
                            %error,
                            attempts = notice.attempts,
                            elapsed_ms = notice.elapsed_ms,
                            suppressed = notice.suppressed,
                            "liquidation scan failed; retrying"
                        );
                    }
                    continue;
                }
            };
            let mut submitted = 0usize;
            let mut skipped = 0usize;
            let mut pending: Vec<PendingLiquidation> = Vec::new();
            for risk in candidates {
                if submitted + pending.len() >= opt.budget {
                    break;
                }
                if opt.cell_budget > 0 && cell_submitted + pending.len() >= opt.cell_budget {
                    break;
                }
                if risk.health > Fixed::from_units(1) {
                    skipped += 1;
                    continue;
                }
                let key = (spec.instrument_id, risk.user);
                if opt.retry_ms > 0
                    && last_attempt
                        .get(&key)
                        .is_some_and(|last| now.saturating_sub(*last) < opt.retry_ms)
                {
                    skipped += 1;
                    continue;
                }
                let position = match client.position(risk.user, spec.instrument_id).await {
                    Ok(Some(position)) => position,
                    Ok(None) => {
                        skipped += 1;
                        continue;
                    }
                    Err(error) => {
                        ledger_failed = true;
                        if let Some(notice) = ledger_failures.fail() {
                            warn!(
                                instrument = spec.instrument_id,
                                user = risk.user,
                                %error,
                                attempts = notice.attempts,
                                elapsed_ms = notice.elapsed_ms,
                                suppressed = notice.suppressed,
                                "liquidation candidate read failed"
                            );
                        }
                        skipped += 1;
                        if matches!(
                            &error,
                            matchengine_perp_ledger::client::ClientError::Status(status)
                                if status.code() == tonic::Code::ResourceExhausted
                        ) {
                            break;
                        }
                        continue;
                    }
                };
                let volume = target_volume(&risk, spec, target_health, max_fraction);
                if volume <= Fixed::ZERO {
                    skipped += 1;
                    continue;
                }
                let Some(notional) = Fixed::notional(view.mark, volume) else {
                    skipped += 1;
                    continue;
                };
                if !notional_fits(notional_left, notional) {
                    skipped += 1;
                    continue;
                }
                let decision_id = liquidation_decision_id(
                    spec.instrument_id,
                    position.position.updated_seq,
                    view.epoch,
                );
                if opt.dry_run {
                    info!(
                        instrument = spec.instrument_id,
                        user = risk.user,
                        health = %risk.health,
                        volume = %volume,
                        decision_id,
                        mark = %view.mark,
                        "liquidation proposal (dry run)"
                    );
                    submitted += 1;
                    cell_submitted += 1;
                    consume_notional(&mut notional_left, notional);
                    continue;
                }
                if opt.retry_ms > 0 {
                    // Record the attempt before the write so a transport error
                    // cannot turn into a once-per-tick retry storm.
                    last_attempt.insert(key, now);
                }
                // Reserve the notional now; a rejected command refunds it.
                consume_notional(&mut notional_left, notional);
                pending.push(PendingLiquidation {
                    user: risk.user,
                    health: risk.health,
                    decision_id,
                    notional,
                    command: PerpCommand::StartLiquidationAuction {
                        decision_id,
                        user: risk.user,
                        instrument: spec.instrument_id,
                        position_seq: position.position.updated_seq,
                        volume,
                        mark_epoch: view.epoch,
                        mark: view.mark,
                        reason: "mark_price_liquidation".to_string(),
                        evidence: "perp-liquidator".to_string(),
                    },
                });
                if pending.len() >= MAX_BATCH_COMMANDS {
                    submit_pending(
                        &client,
                        spec.instrument_id,
                        view.mark,
                        &mut pending,
                        &mut submitted,
                        &mut skipped,
                        &mut cell_submitted,
                        &mut notional_left,
                        &mut ledger_failures,
                        &mut ledger_failed,
                    )
                    .await;
                }
            }
            submit_pending(
                &client,
                spec.instrument_id,
                view.mark,
                &mut pending,
                &mut submitted,
                &mut skipped,
                &mut cell_submitted,
                &mut notional_left,
                &mut ledger_failures,
                &mut ledger_failed,
            )
            .await;
            if !ledger_failed && let Some(recovered) = ledger_failures.succeed() {
                info!(
                    instrument = spec.instrument_id,
                    attempts = recovered.attempts,
                    elapsed_ms = recovered.elapsed_ms,
                    suppressed = recovered.suppressed,
                    "liquidation ledger recovered"
                );
            }
            if submitted > 0 || skipped > 0 {
                info!(
                    instrument = spec.instrument_id,
                    submitted,
                    skipped,
                    mark = %view.mark,
                    epoch = view.epoch,
                    "liquidation scan complete"
                );
            }
            if opt.cell_budget > 0 && cell_submitted >= opt.cell_budget {
                break 'instruments;
            }
        }
        if cell_submitted > 0 || notional_left.is_some_and(|left| left != notional_budget) {
            let used = notional_left.map_or(Fixed::ZERO, |left| notional_budget - left);
            info!(
                decisions = cell_submitted,
                notional_used = %used,
                notional_budget = %notional_budget,
                "liquidation cell budget"
            );
        }
        if opt.risk_order_ttl_ms > 0 && now.saturating_sub(last_risk_sweep) >= opt.risk_sweep_ms {
            last_risk_sweep = now;
            sweep_stale_risk_orders(
                &client,
                &instruments,
                &mut risk_first_seen,
                now,
                opt.risk_order_ttl_ms,
                &mut sweep_failures,
            )
            .await;
        }
    }
}

async fn sweep_stale_risk_orders(
    client: &PerpLedgerClient,
    instruments: &[InstrumentSpec],
    first_seen: &mut HashMap<String, u64>,
    now: u64,
    ttl_ms: u64,
    sweep_failures: &mut FailureLog,
) {
    let horizon = ttl_ms.saturating_mul(4).max(60_000);
    first_seen.retain(|_, at| now.saturating_sub(*at) < horizon);
    let mut failed = false;
    for spec in instruments {
        let orders = match client.risk_orders(spec.instrument_id, 256).await {
            Ok(orders) => orders,
            Err(error) => {
                failed = true;
                if let Some(notice) = sweep_failures.fail() {
                    warn!(
                        instrument = spec.instrument_id,
                        %error,
                        attempts = notice.attempts,
                        elapsed_ms = notice.elapsed_ms,
                        suppressed = notice.suppressed,
                        "risk-order sweep failed"
                    );
                }
                continue;
            }
        };
        for order in orders {
            let Ok(order_id) = order.id.parse::<u128>() else {
                warn!(instrument = spec.instrument_id, id = %order.id, "invalid auction order id");
                continue;
            };
            let first = *first_seen.entry(order.id.clone()).or_insert(now);
            if now.saturating_sub(first) < ttl_ms {
                continue;
            }
            match client.cancel_intent(order_id).await {
                Ok(response) => {
                    first_seen.remove(&order.id);
                    info!(
                        instrument = spec.instrument_id,
                        order = %order.id,
                        state = ?response.outcome,
                        "cancelled stale auction order"
                    );
                }
                Err(error) => {
                    failed = true;
                    if let Some(notice) = sweep_failures.fail() {
                        warn!(
                            instrument = spec.instrument_id,
                            order = %order.id,
                            %error,
                            attempts = notice.attempts,
                            elapsed_ms = notice.elapsed_ms,
                            suppressed = notice.suppressed,
                            "stale auction cancel failed"
                        );
                    }
                }
            }
        }
    }
    if !failed && let Some(recovered) = sweep_failures.succeed() {
        info!(
            attempts = recovered.attempts,
            elapsed_ms = recovered.elapsed_ms,
            suppressed = recovered.suppressed,
            "risk-order sweep recovered"
        );
    }
}

async fn wait_for_instrument(
    client: &PerpLedgerClient,
    instrument: u32,
) -> anyhow::Result<InstrumentSpec> {
    let mut backoff = Duration::from_millis(250);
    let mut failures = FailureLog::new(Duration::from_secs(30));
    loop {
        match client.instrument(instrument).await {
            Ok(Some(spec)) => return Ok(spec),
            Ok(None) => {}
            Err(error) => {
                if let Some(notice) = failures.fail() {
                    warn!(
                        %error,
                        attempts = notice.attempts,
                        elapsed_ms = notice.elapsed_ms,
                        suppressed = notice.suppressed,
                        "waiting for perp instrument"
                    );
                }
            }
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(5));
    }
}

fn notional_fits(remaining: Option<Fixed>, notional: Fixed) -> bool {
    remaining.is_none_or(|left| notional <= left)
}

fn consume_notional(remaining: &mut Option<Fixed>, notional: Fixed) {
    if let Some(left) = remaining {
        *left = (*left - notional).max(Fixed::ZERO);
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notional_budget_is_optional_and_exact() {
        assert!(notional_fits(None, Fixed::from_units(100)));
        assert!(notional_fits(
            Some(Fixed::from_units(100)),
            Fixed::from_units(100)
        ));
        assert!(!notional_fits(
            Some(Fixed::from_units(99)),
            Fixed::from_units(100)
        ));
        let mut remaining = Some(Fixed::from_units(100));
        consume_notional(&mut remaining, Fixed::from_units(40));
        assert_eq!(remaining, Some(Fixed::from_units(60)));
        consume_notional(&mut remaining, Fixed::from_units(60));
        assert_eq!(remaining, Some(Fixed::ZERO));
    }

    #[test]
    fn refunded_batch_decisions_restore_the_notional_budget() {
        let mut remaining = Some(Fixed::from_units(100));
        consume_notional(&mut remaining, Fixed::from_units(30));
        refund_notional(&mut remaining, Fixed::from_units(30));
        assert_eq!(remaining, Some(Fixed::from_units(100)));
        let mut disabled = None;
        refund_notional(&mut disabled, Fixed::from_units(1));
        assert!(disabled.is_none());
    }
}
