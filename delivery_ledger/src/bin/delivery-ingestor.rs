//! Ordered delivery event ingestor: engine fills/lifecycle → delivery ledger.
//!
//! One process can ingest one target (`--engine`) or many targets with a
//! repeated `--ingest target=engine_addr=engine_id=contract` mapping.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use matchengine_delivery_ledger::client::DeliveryLedgerClient;
use matchengine_delivery_ledger::ingest::DeliveryIngestor;
use matchengine_delivery_ledger::ingest::DeliveryIngestorSet;
use matchengine_delivery_ledger::ingest::EngineEvents;
use matchengine_delivery_ledger::types::TargetId;
use matchengine_service::Backoff;
use matchengine_service::FailureLog;
use tracing::info;
use tracing::warn;

#[derive(Parser, Debug)]
#[command(about = "Apply ordered engine events to the delivery ledger")]
struct Opt {
    /// Delivery ledger API address (`host:port` or `http://` URI).
    #[arg(long, default_value = "127.0.0.1:7200")]
    ledger_addr: String,
    /// Engine HTTP/member address; the gRPC port is derived as port + 1000.
    #[arg(long)]
    engine: Option<String>,
    /// Engine Raft node id.
    #[arg(long)]
    engine_id: Option<u64>,
    /// Delivery-ledger target id (the contract's replicated target).
    #[arg(long)]
    target: Option<u64>,
    /// Replicated delivery contract id.
    #[arg(long)]
    contract: Option<u32>,
    /// Repeatable multi-target mapping:
    /// `target=engine_http_addr=engine_id=contract`.
    #[arg(long = "ingest", value_parser = parse_ingest)]
    ingest: Vec<(TargetId, String, u64, u32)>,
    /// Event page size (1..=1000).
    #[arg(long, default_value_t = 500)]
    page_limit: usize,
    /// Idle wait per page in milliseconds (0..=1000).
    #[arg(long, default_value_t = 250)]
    poll_ms: u64,
    /// Maximum target loops polled concurrently in multi-target mode.
    #[arg(long, default_value_t = 256)]
    max_inflight: usize,
    /// Start at the oldest retained event instead of the current tail when no
    /// persisted cursor exists.
    #[arg(long)]
    start_at_oldest: bool,
}

fn parse_ingest(value: &str) -> Result<(TargetId, String, u64, u32), String> {
    let mut parts = value.split('=');
    let target = parts
        .next()
        .ok_or_else(|| "ingest must be target=addr=engine_id=contract".to_string())?
        .parse::<u64>()
        .map_err(|error| format!("invalid target: {error}"))?;
    let http_addr = parts
        .next()
        .ok_or_else(|| "ingest must be target=addr=engine_id=contract".to_string())?
        .to_string();
    let engine_id = parts
        .next()
        .ok_or_else(|| "ingest must be target=addr=engine_id=contract".to_string())?
        .parse::<u64>()
        .map_err(|error| format!("invalid engine id: {error}"))?;
    let contract = parts
        .next()
        .ok_or_else(|| "ingest must be target=addr=engine_id=contract".to_string())?
        .parse::<u32>()
        .map_err(|error| format!("invalid contract: {error}"))?;
    if parts.next().is_some() || http_addr.is_empty() {
        return Err("ingest must be target=addr=engine_id=contract".to_string());
    }
    Ok((target, http_addr, engine_id, contract))
}

/// Waits for the replicated contract and the engine status/cursor read before
/// starting the ingestor. A ledger rollout can make both temporarily
/// unavailable; the supervisor no longer needs to restart the child process
/// while it waits.
#[allow(clippy::too_many_arguments)]
async fn start_ingestor_when_ready(
    ledger: &DeliveryLedgerClient,
    engine_addr: &str,
    target: TargetId,
    engine_id: u64,
    contract: u32,
    page_limit: usize,
    poll: Duration,
    at_tail_if_empty: bool,
) -> anyhow::Result<DeliveryIngestor> {
    let engine = EngineEvents::connect(engine_addr).context("build engine event client")?;
    let mut ingestor =
        DeliveryIngestor::new(ledger.clone(), engine, target, engine_id, page_limit, poll);
    let mut backoff = Backoff::new(Duration::from_millis(250), Duration::from_secs(5));
    let mut failures = FailureLog::new(Duration::from_secs(30));
    loop {
        let attempt = async {
            matchengine_delivery_ledger::ingest::verify_contract(ledger, contract, target).await?;
            ingestor.start(at_tail_if_empty).await
        }
        .await;
        match attempt {
            Ok(()) => {
                if let Some(recovered) = failures.succeed() {
                    info!(
                        target,
                        contract,
                        attempts = recovered.attempts,
                        elapsed_ms = recovered.elapsed_ms,
                        suppressed = recovered.suppressed,
                        "delivery ingestor startup recovered"
                    );
                }
                return Ok(ingestor);
            }
            Err(error) => {
                if let Some(notice) = failures.fail() {
                    warn!(
                        %error,
                        target,
                        contract,
                        attempts = notice.attempts,
                        elapsed_ms = notice.elapsed_ms,
                        suppressed = notice.suppressed,
                        "delivery ingestor waiting for ledger/engine readiness"
                    );
                }
                tokio::time::sleep(backoff.next_delay()).await;
            }
        }
    }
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
    anyhow::ensure!(opt.max_inflight > 0, "--max-inflight must be positive");
    let ledger = DeliveryLedgerClient::connect_lazy_uri(&opt.ledger_addr)
        .context("build delivery ledger client")?;

    if !opt.ingest.is_empty() {
        if opt.engine.is_some() {
            anyhow::bail!("use either --engine or repeated --ingest, not both");
        }
        let poll = Duration::from_millis(opt.poll_ms);
        let startup = async {
            let mut seen = HashMap::new();
            let mut ingestors = Vec::with_capacity(opt.ingest.len());
            for (target, engine_addr, engine_id, contract) in &opt.ingest {
                if seen.insert(*target, *contract).is_some() {
                    anyhow::bail!("duplicate target {target} in --ingest");
                }
                let ingestor = start_ingestor_when_ready(
                    &ledger,
                    engine_addr,
                    *target,
                    *engine_id,
                    *contract,
                    opt.page_limit,
                    poll,
                    !opt.start_at_oldest,
                )
                .await?;
                ingestors.push(ingestor);
            }
            Ok::<_, anyhow::Error>(ingestors)
        };
        let ingestors = tokio::select! {
            result = startup => result?,
            _ = matchengine_delivery_ledger::shutdown_signal() => return Ok(()),
        };
        let mut set = DeliveryIngestorSet::new(ingestors).with_max_inflight(opt.max_inflight);
        println!(
            "delivery ingestor set: ledger={} targets={} cursors={:?}",
            opt.ledger_addr,
            set.len(),
            set.cursors()
        );
        set.run_until(async {
            matchengine_delivery_ledger::shutdown_signal().await;
        })
        .await;
        let stats = set.stats();
        println!(
            "delivery ingestor set stopped: pages={} events={} applied={} skipped={} failures={} unbound_retries={} halted={}",
            stats.pages,
            stats.events,
            stats.applied,
            stats.skipped,
            stats.failures,
            stats.unbound_retries,
            stats.halted
        );
        return Ok(());
    }

    let engine_addr = opt
        .engine
        .as_deref()
        .context("--engine is required unless --ingest is used")?;
    let engine_id = opt.engine_id.unwrap_or(1);
    let target = opt.target.unwrap_or(1);
    let contract = opt.contract.unwrap_or(1);
    let startup = start_ingestor_when_ready(
        &ledger,
        engine_addr,
        target,
        engine_id,
        contract,
        opt.page_limit,
        Duration::from_millis(opt.poll_ms),
        !opt.start_at_oldest,
    );
    let mut ingestor = tokio::select! {
        result = startup => result?,
        _ = matchengine_delivery_ledger::shutdown_signal() => return Ok(()),
    };
    println!(
        "delivery ingestor: ledger={} engine={} target={} engine_id={} contract={} cursor={:?}",
        opt.ledger_addr,
        engine_addr,
        target,
        engine_id,
        contract,
        ingestor.cursor()
    );
    ingestor
        .run_until(async {
            matchengine_delivery_ledger::shutdown_signal().await;
        })
        .await;
    let stats = ingestor.stats();
    println!(
        "delivery ingestor stopped: pages={} events={} applied={} skipped={} failures={} unbound_retries={} halted={}",
        stats.pages,
        stats.events,
        stats.applied,
        stats.skipped,
        stats.failures,
        stats.unbound_retries,
        stats.halted
    );
    Ok(())
}
