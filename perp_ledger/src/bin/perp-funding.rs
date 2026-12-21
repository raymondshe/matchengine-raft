//! Perpetual funding producer (#46f).
//!
//! At each funding boundary the worker reads the live mark, computes the next
//! price-weighted cumulative index and drives the ledger's bounded sweep:
//!
//! ```text
//! BeginFundingSweep -> SettleFundingChunk* -> EndFundingSweep
//! ```
//!
//! The rate is the venue funding rate plus the instrument interest rate,
//! clamped by the instrument cap and normalized from 8 h to the actual
//! settlement interval. Funding ticks never enter the ledger as marks; the
//! command carries only the cumulative index and the epoch.
//!
//! ```text
//! perp-funding --ledger-addr 127.0.0.1:7200 --mark-addr 127.0.0.1:7300 \
//!   --instrument 1 --interval-ms 60000 --settle-on-start --rate 0.01
//! ```

use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use anyhow::Context;
use clap::Parser;
use matchengine_perp_ledger::client::PerpLedgerClient;
use matchengine_perp_ledger::funding::funding_plan;
use matchengine_perp_ledger::funding::next_funding_boundary;
use matchengine_perp_ledger::mark::MarkHttpClient;
use matchengine_perp_ledger::types::FundingState;
use matchengine_perp_ledger::types::InstrumentSpec;
use matchengine_perp_ledger::types::PerpOutcome;
use matchengine_raft::order_book::Fixed;
use matchengine_service::Backoff;
use matchengine_service::FailureLog;
use tokio::time::MissedTickBehavior;
use tracing::info;
use tracing::warn;

#[derive(Parser, Debug)]
#[command(about = "Perpetual funding schedule and bounded settlement worker")]
struct Opt {
    /// Perp ledger API address (`host:port` or an `http://` URI).
    #[arg(long, default_value = "127.0.0.1:7200")]
    ledger_addr: String,
    /// Index/mark service address.
    #[arg(long, default_value = "127.0.0.1:7300")]
    mark_addr: String,
    /// Replicated instrument ids; repeat for a multi-instrument cell.
    #[arg(long, default_value = "1", num_args = 1..)]
    instrument: Vec<u32>,
    /// Settlement cadence override; 0 uses the instrument interval.
    #[arg(long, default_value_t = 0)]
    interval_ms: u64,
    /// Positions settled per `SettleFundingChunk`.
    #[arg(long, default_value_t = 10_000)]
    chunk: u32,
    /// Worker tick.
    #[arg(long, default_value_t = 250)]
    tick_ms: u64,
    /// Settle once at startup instead of waiting for the next boundary.
    #[arg(long, action = clap::ArgAction::SetTrue)]
    settle_on_start: bool,
    /// Funding rate override (signed fraction per 8 h). Omit to use the live
    /// venue rate from the mark service.
    #[arg(long)]
    rate: Option<String>,
    /// Do not apply the 8/N normalization. Lab/demo only.
    #[arg(long, action = clap::ArgAction::SetTrue)]
    no_normalize: bool,
}

struct InstrumentState {
    spec: InstrumentSpec,
    next_due: u64,
    failures: FailureLog,
    retry_backoff: Backoff,
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    let opt = Opt::parse();
    anyhow::ensure!(opt.tick_ms > 0, "--tick-ms must be positive");
    anyhow::ensure!(
        (1..=10_000).contains(&opt.chunk),
        "--chunk must be 1..=10000"
    );
    let rate_override = opt
        .rate
        .as_deref()
        .map(|value| value.parse::<Fixed>())
        .transpose()
        .context("--rate")?;

    let client = PerpLedgerClient::connect_lazy_uri(&opt.ledger_addr)
        .with_context(|| format!("connect perp ledger {}", opt.ledger_addr))?;
    let mark = MarkHttpClient::new(&opt.mark_addr).map_err(anyhow::Error::msg)?;

    let now = now_ms();
    let mut instruments = Vec::new();
    for id in &opt.instrument {
        let spec = wait_for_instrument(&client, *id).await?;
        let interval = if opt.interval_ms > 0 {
            opt.interval_ms
        } else {
            spec.funding_interval_ms
        };
        let next_due = if opt.settle_on_start {
            now
        } else {
            next_funding_boundary(now.saturating_add(1), interval)
        };
        info!(
            instrument = id,
            interval_ms = interval,
            next_due,
            settle_on_start = opt.settle_on_start,
            normalize = !opt.no_normalize,
            "funding worker tracking instrument"
        );
        instruments.push(InstrumentState {
            spec,
            next_due,
            failures: FailureLog::new(Duration::from_secs(30)),
            retry_backoff: Backoff::new(Duration::from_millis(250), Duration::from_secs(5)),
        });
    }

    let mut ticker = tokio::time::interval(Duration::from_millis(opt.tick_ms));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            _ = matchengine_perp_ledger::shutdown_signal() => {
                info!("funding worker shutting down");
                return Ok(());
            }
        }
        let now = now_ms();
        for state in &mut instruments {
            if now < state.next_due {
                continue;
            }
            let interval = if opt.interval_ms > 0 {
                opt.interval_ms
            } else {
                state.spec.funding_interval_ms
            };
            let view = match load_view(&mark, state.spec.instrument_id).await {
                Ok(view) => view,
                Err(error) => {
                    state.next_due =
                        now.saturating_add(state.retry_backoff.next_delay().as_millis() as u64);
                    if let Some(notice) = state.failures.fail() {
                        warn!(
                            instrument = state.spec.instrument_id,
                            %error,
                            attempts = notice.attempts,
                            elapsed_ms = notice.elapsed_ms,
                            suppressed = notice.suppressed,
                            "funding tick deferred; retrying with backoff"
                        );
                    }
                    continue;
                }
            };
            let current = match client.funding(state.spec.instrument_id).await {
                Ok(Some(current)) => current,
                Ok(None) => {
                    state.next_due =
                        now.saturating_add(state.retry_backoff.next_delay().as_millis() as u64);
                    if let Some(notice) = state.failures.fail() {
                        warn!(
                            instrument = state.spec.instrument_id,
                            attempts = notice.attempts,
                            elapsed_ms = notice.elapsed_ms,
                            suppressed = notice.suppressed,
                            "funding state missing; retrying with backoff"
                        );
                    }
                    continue;
                }
                Err(error) => {
                    state.next_due =
                        now.saturating_add(state.retry_backoff.next_delay().as_millis() as u64);
                    if let Some(notice) = state.failures.fail() {
                        warn!(
                            instrument = state.spec.instrument_id,
                            %error,
                            attempts = notice.attempts,
                            elapsed_ms = notice.elapsed_ms,
                            suppressed = notice.suppressed,
                            "funding state read failed; retrying with backoff"
                        );
                    }
                    continue;
                }
            };
            let epoch = current.epoch.saturating_add(1);
            let mut plan_view = view;
            if let Some(rate) = rate_override {
                plan_view.funding_rate = rate;
            }
            let Some(plan) = funding_plan(
                &state.spec,
                &current,
                &plan_view,
                epoch,
                interval,
                !opt.no_normalize,
            ) else {
                state.next_due =
                    now.saturating_add(state.retry_backoff.next_delay().as_millis() as u64);
                if let Some(notice) = state.failures.fail() {
                    warn!(
                        instrument = state.spec.instrument_id,
                        attempts = notice.attempts,
                        elapsed_ms = notice.elapsed_ms,
                        suppressed = notice.suppressed,
                        "funding plan rejected (stale epoch or unhealthy view); retrying with backoff"
                    );
                }
                continue;
            };
            match settle(&client, &state.spec, &current, &plan, opt.chunk).await {
                Ok(settled) => {
                    state.retry_backoff.reset();
                    if let Some(recovered) = state.failures.succeed() {
                        info!(
                            instrument = state.spec.instrument_id,
                            attempts = recovered.attempts,
                            elapsed_ms = recovered.elapsed_ms,
                            suppressed = recovered.suppressed,
                            "funding worker recovered"
                        );
                    }
                    info!(
                        instrument = state.spec.instrument_id,
                        epoch = plan.epoch,
                        index = %plan.index,
                        delta = %plan.delta,
                        rate = %plan.rate,
                        basis = %plan.basis_price,
                        settled,
                        "funding epoch settled"
                    );
                    state.next_due = now.saturating_add(interval);
                }
                Err(error) => {
                    state.next_due =
                        now.saturating_add(state.retry_backoff.next_delay().as_millis() as u64);
                    if let Some(notice) = state.failures.fail() {
                        warn!(
                            instrument = state.spec.instrument_id,
                            epoch = plan.epoch,
                            %error,
                            attempts = notice.attempts,
                            elapsed_ms = notice.elapsed_ms,
                            suppressed = notice.suppressed,
                            "funding sweep failed; retrying with backoff"
                        );
                    }
                }
            }
        }
    }
}

async fn load_view(
    mark: &MarkHttpClient,
    instrument: u32,
) -> Result<matchengine_perp_ledger::mark::MarkView, String> {
    match mark.view(instrument).await {
        Ok(Some(view)) if view.healthy => Ok(view),
        Ok(Some(view)) => Err(format!("mark unhealthy: {}", view.reason)),
        Ok(None) => Err("mark not published".to_string()),
        Err(error) => Err(format!("mark unavailable: {error}")),
    }
}

async fn settle(
    client: &PerpLedgerClient,
    spec: &InstrumentSpec,
    current: &FundingState,
    plan: &matchengine_perp_ledger::funding::FundingPlan,
    chunk: u32,
) -> anyhow::Result<u32> {
    let instrument = spec.instrument_id;
    // Resume an interrupted epoch instead of starting a second one.
    let existing = client.funding_sweep(instrument, plan.epoch).await?;
    let mut chunk_id = existing.as_ref().map_or(1, |sweep| sweep.last_chunk + 1);
    let mut done = existing.as_ref().is_some_and(|sweep| sweep.done);
    if existing.is_none() {
        let response = client
            .begin_funding_sweep(instrument, plan.epoch, plan.index, now_ms())
            .await?;
        match response.outcome {
            PerpOutcome::Funding { .. } => {}
            PerpOutcome::Rejected { code } => {
                if code != matchengine_perp_ledger::types::PerpErrorCode::StaleFunding {
                    anyhow::bail!("begin funding rejected: {}", code.as_str());
                }
                // Another worker/retry already opened the epoch.
                if let Some(sweep) = client.funding_sweep(instrument, plan.epoch).await? {
                    chunk_id = sweep.last_chunk + 1;
                    done = sweep.done;
                }
            }
            other => anyhow::bail!("unexpected begin funding outcome: {other:?}"),
        }
    } else if current.epoch >= plan.epoch {
        anyhow::bail!("funding epoch {} already applied", plan.epoch);
    }
    if !done {
        loop {
            let response = client
                .settle_funding_chunk(instrument, plan.epoch, chunk_id, plan.index, chunk)
                .await?;
            match response.outcome {
                PerpOutcome::Funding { done: finished, .. } => {
                    if finished {
                        break;
                    }
                }
                PerpOutcome::Rejected { code } => {
                    anyhow::bail!("settle chunk {chunk_id} rejected: {}", code.as_str());
                }
                other => anyhow::bail!("unexpected funding chunk outcome: {other:?}"),
            }
            chunk_id = chunk_id.saturating_add(1);
        }
    }
    let response = client.end_funding_sweep(instrument, plan.epoch).await?;
    match response.outcome {
        PerpOutcome::Funding { settled, .. } => Ok(settled),
        PerpOutcome::Rejected { code } => {
            anyhow::bail!("end funding rejected: {}", code.as_str());
        }
        other => anyhow::bail!("unexpected end funding outcome: {other:?}"),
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

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}
