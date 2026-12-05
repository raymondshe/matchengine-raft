//! Ordered perp event ingestor: engine fills/lifecycle → perp ledger.
//!
//! One process can ingest one target (`--engine`) or many targets with a
//! repeated `--ingest target=engine_addr=engine_id=instrument` mapping.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use matchengine_perp_ledger::client::PerpLedgerClient;
use matchengine_perp_ledger::ingest::EngineEvents;
use matchengine_perp_ledger::ingest::PerpIngestor;
use matchengine_perp_ledger::ingest::PerpIngestorSet;
use matchengine_perp_ledger::types::TargetId;

#[derive(Parser, Debug)]
#[command(about = "Apply ordered engine events to the perpetual ledger")]
struct Opt {
    /// Perp ledger API address (`host:port` or `http://` URI).
    #[arg(long, default_value = "127.0.0.1:7200")]
    ledger_addr: String,
    /// Engine HTTP/member address; the gRPC port is derived as port + 1000.
    #[arg(long)]
    engine: Option<String>,
    /// Engine Raft node id.
    #[arg(long)]
    engine_id: Option<u64>,
    /// Perp-ledger target id (the instrument's replicated target).
    #[arg(long)]
    target: Option<u64>,
    /// Replicated perp instrument id.
    #[arg(long)]
    instrument: Option<u32>,
    /// Repeatable multi-target mapping:
    /// `target=engine_http_addr=engine_id=instrument`.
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
        .ok_or_else(|| "ingest must be target=addr=engine_id=instrument".to_string())?
        .parse::<u64>()
        .map_err(|error| format!("invalid target: {error}"))?;
    let http_addr = parts
        .next()
        .ok_or_else(|| "ingest must be target=addr=engine_id=instrument".to_string())?
        .to_string();
    let engine_id = parts
        .next()
        .ok_or_else(|| "ingest must be target=addr=engine_id=instrument".to_string())?
        .parse::<u64>()
        .map_err(|error| format!("invalid engine id: {error}"))?;
    let instrument = parts
        .next()
        .ok_or_else(|| "ingest must be target=addr=engine_id=instrument".to_string())?
        .parse::<u32>()
        .map_err(|error| format!("invalid instrument: {error}"))?;
    if parts.next().is_some() || http_addr.is_empty() {
        return Err("ingest must be target=addr=engine_id=instrument".to_string());
    }
    Ok((target, http_addr, engine_id, instrument))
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
    let ledger =
        PerpLedgerClient::connect_lazy_uri(&opt.ledger_addr).context("build perp ledger client")?;

    if !opt.ingest.is_empty() {
        if opt.engine.is_some() {
            anyhow::bail!("use either --engine or repeated --ingest, not both");
        }
        let mut seen = HashMap::new();
        let mut ingestors = Vec::with_capacity(opt.ingest.len());
        for (target, engine_addr, engine_id, instrument) in &opt.ingest {
            if seen.insert(*target, *instrument).is_some() {
                anyhow::bail!("duplicate target {target} in --ingest");
            }
            matchengine_perp_ledger::ingest::verify_instrument(&ledger, *instrument, *target)
                .await
                .with_context(|| format!("verify perp instrument {instrument} target {target}"))?;
            let engine = EngineEvents::connect(engine_addr).context("build engine event client")?;
            let mut ingestor = PerpIngestor::new(
                ledger.clone(),
                engine,
                *target,
                *engine_id,
                opt.page_limit,
                Duration::from_millis(opt.poll_ms),
            );
            ingestor
                .start(!opt.start_at_oldest)
                .await
                .with_context(|| format!("start perp ingestor target {target}"))?;
            ingestors.push(ingestor);
        }
        let mut set = PerpIngestorSet::new(ingestors).with_max_inflight(opt.max_inflight);
        println!(
            "perp ingestor set: ledger={} targets={} cursors={:?}",
            opt.ledger_addr,
            set.len(),
            set.cursors()
        );
        set.run_until(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await;
        let stats = set.stats();
        println!(
            "perp ingestor set stopped: pages={} events={} applied={} skipped={} failures={} unbound_retries={}",
            stats.pages,
            stats.events,
            stats.applied,
            stats.skipped,
            stats.failures,
            stats.unbound_retries
        );
        return Ok(());
    }

    let engine_addr = opt
        .engine
        .as_deref()
        .context("--engine is required unless --ingest is used")?;
    let engine_id = opt.engine_id.unwrap_or(1);
    let target = opt.target.unwrap_or(1);
    let instrument = opt.instrument.unwrap_or(1);
    let engine = EngineEvents::connect(engine_addr).context("build engine event client")?;
    matchengine_perp_ledger::ingest::verify_instrument(&ledger, instrument, target)
        .await
        .context("verify perp instrument")?;
    let mut ingestor = PerpIngestor::new(
        ledger,
        engine,
        target,
        engine_id,
        opt.page_limit,
        Duration::from_millis(opt.poll_ms),
    );
    ingestor
        .start(!opt.start_at_oldest)
        .await
        .context("start perp ingestor")?;
    println!(
        "perp ingestor: ledger={} engine={} target={} engine_id={} instrument={} cursor={:?}",
        opt.ledger_addr,
        engine_addr,
        target,
        engine_id,
        instrument,
        ingestor.cursor()
    );
    ingestor
        .run_until(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await;
    let stats = ingestor.stats();
    println!(
        "perp ingestor stopped: pages={} events={} applied={} skipped={} failures={} unbound_retries={}",
        stats.pages,
        stats.events,
        stats.applied,
        stats.skipped,
        stats.failures,
        stats.unbound_retries
    );
    Ok(())
}
