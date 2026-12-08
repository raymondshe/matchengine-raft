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
use matchengine_perp_ledger::ingest::PerpRouter;
use matchengine_perp_ledger::ingest::RouterCell;
use matchengine_perp_ledger::ingest::RouterSet;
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
    /// Repeatable router cell mapping `cell=ledger_addr`. When present, the
    /// process runs the D21 sequence→cell router instead of a single-cell
    /// ingestor. Every cell is an independent perp Raft group.
    #[arg(long = "cell", value_parser = parse_cell)]
    cell: Vec<(u32, String)>,
    /// Event page size (1..=1000).
    #[arg(long, default_value_t = 500)]
    page_limit: usize,
    /// Idle wait per page in milliseconds (0..=1000).
    #[arg(long, default_value_t = 250)]
    poll_ms: u64,
    /// Maximum target loops polled concurrently in multi-target mode.
    #[arg(long, default_value_t = 256)]
    max_inflight: usize,
    /// Maximum router cell writes applied concurrently for one page.
    #[arg(long, default_value_t = 16)]
    cell_concurrency: usize,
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

fn parse_cell(value: &str) -> Result<(u32, String), String> {
    let mut parts = value.split('=');
    let cell = parts
        .next()
        .ok_or_else(|| "cell must be cell=ledger_addr".to_string())?
        .parse::<u32>()
        .map_err(|error| format!("invalid cell: {error}"))?;
    let addr = parts
        .next()
        .ok_or_else(|| "cell must be cell=ledger_addr".to_string())?
        .to_string();
    if parts.next().is_some() || addr.is_empty() {
        return Err("cell must be cell=ledger_addr".to_string());
    }
    Ok((cell, addr))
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
    anyhow::ensure!(
        (1..=256).contains(&opt.cell_concurrency),
        "--cell-concurrency must be 1..=256"
    );
    let ledger =
        PerpLedgerClient::connect_lazy_uri(&opt.ledger_addr).context("build perp ledger client")?;

    if !opt.cell.is_empty() {
        let mut seen_cells = HashMap::new();
        let mut cells = Vec::with_capacity(opt.cell.len());
        for (cell, addr) in &opt.cell {
            if seen_cells.insert(*cell, ()).is_some() {
                anyhow::bail!("duplicate router cell {cell}");
            }
            let ledger = PerpLedgerClient::connect_lazy_uri(addr)
                .with_context(|| format!("build cell {cell} client"))?;
            cells.push(RouterCell {
                cell: *cell,
                ledger,
            });
        }
        let mappings: Vec<(TargetId, String, u64, u32)> = if opt.ingest.is_empty() {
            let engine_addr = opt
                .engine
                .clone()
                .context("--engine is required unless --ingest is used")?;
            vec![(
                opt.target.unwrap_or(1),
                engine_addr,
                opt.engine_id.unwrap_or(1),
                opt.instrument.unwrap_or(1),
            )]
        } else {
            if opt.engine.is_some() {
                anyhow::bail!("use either --engine or repeated --ingest, not both");
            }
            opt.ingest.clone()
        };
        let mut seen_targets = HashMap::new();
        let mut routers = Vec::with_capacity(mappings.len());
        for (target, engine_addr, engine_id, instrument) in &mappings {
            if seen_targets.insert(*target, *instrument).is_some() {
                anyhow::bail!("duplicate target {target} in --ingest");
            }
            for cell in &cells {
                matchengine_perp_ledger::ingest::verify_instrument(
                    &cell.ledger,
                    *instrument,
                    *target,
                )
                .await
                .with_context(|| {
                    format!(
                        "verify perp instrument {instrument} target {target} in cell {}",
                        cell.cell
                    )
                })?;
            }
            let engine = EngineEvents::connect(engine_addr).context("build engine event client")?;
            let mut router = PerpRouter::new(
                engine,
                cells.clone(),
                *target,
                *engine_id,
                opt.page_limit,
                Duration::from_millis(opt.poll_ms),
            )
            .map_err(|error| anyhow::anyhow!(error.to_string()))?
            .with_cell_concurrency(opt.cell_concurrency);
            router
                .start(!opt.start_at_oldest)
                .await
                .with_context(|| format!("start perp router target {target}"))?;
            routers.push(router);
        }
        let mut set = RouterSet::new(routers).with_max_inflight(opt.max_inflight);
        println!(
            "perp router: cells={} targets={} cell_concurrency={} cursors={:?}",
            cells.len(),
            set.len(),
            opt.cell_concurrency,
            set.cursors()
        );
        set.run_until(async {
            matchengine_perp_ledger::shutdown_signal().await;
        })
        .await;
        let stats = set.stats();
        println!(
            "perp router stopped: pages={} events={} applied={} postings={} cross_cell={} failures={} unbound_retries={} bindings_pruned={} halted={}",
            stats.pages,
            stats.events,
            stats.events_applied,
            stats.postings,
            stats.cross_cell,
            stats.failures,
            stats.unbound_retries,
            stats.bindings_pruned,
            stats.halted
        );
        return Ok(());
    }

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
            matchengine_perp_ledger::shutdown_signal().await;
        })
        .await;
        let stats = set.stats();
        println!(
            "perp ingestor set stopped: pages={} events={} applied={} skipped={} failures={} unbound_retries={} halted={}",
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
            matchengine_perp_ledger::shutdown_signal().await;
        })
        .await;
    let stats = ingestor.stats();
    println!(
        "perp ingestor stopped: pages={} events={} applied={} skipped={} failures={} unbound_retries={} halted={}",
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
