//! Ordered option event ingestor: engine fills/lifecycle → option ledger.
//!
//! One process can ingest one target (`--engine`) or many targets with a
//! repeated `--ingest target=engine_addr=engine_id=contract` mapping.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use matchengine_options_ledger::client::OptionLedgerClient;
use matchengine_options_ledger::ingest::EngineEvents;
use matchengine_options_ledger::ingest::IngestStats;
use matchengine_options_ledger::ingest::OptionIngestor;
use matchengine_options_ledger::ingest::OptionIngestorSet;
use matchengine_options_ledger::ingest::OptionIngestorTasks;
use matchengine_options_ledger::targets::OptionTargetEntry;
use matchengine_options_ledger::targets::OptionTargetsFile;
use matchengine_options_ledger::targets::revision_is_stale;
use matchengine_options_ledger::types::TargetId;

#[derive(Parser, Debug)]
#[command(about = "Apply ordered engine events to the options ledger")]
struct Opt {
    /// Option ledger API address (`host:port` or `http://` URI).
    #[arg(long, default_value = "127.0.0.1:7200")]
    ledger_addr: String,
    /// Engine HTTP/member address; the gRPC port is derived as port + 1000.
    #[arg(long)]
    engine: Option<String>,
    /// Engine Raft node id.
    #[arg(long)]
    engine_id: Option<u64>,
    /// Option-ledger target id (the contract's replicated target).
    #[arg(long)]
    target: Option<u64>,
    /// Replicated option contract id.
    #[arg(long)]
    contract: Option<u32>,
    /// Repeatable multi-target mapping:
    /// `target=engine_http_addr=engine_id=contract`.
    #[arg(long = "ingest", value_parser = parse_ingest)]
    ingest: Vec<(TargetId, String, u64, u32)>,
    /// Dynamic target file rendered by the control plane. When set, it
    /// replaces `--ingest` and is reconciled on a content hash so a new date
    /// does not roll the Deployment.
    #[arg(long)]
    targets: Option<PathBuf>,
    /// Target-file poll interval.
    #[arg(long, default_value_t = 5_000)]
    targets_reload_ms: u64,
    /// Event page size (1..=1000).
    #[arg(long, default_value_t = 500)]
    page_limit: usize,
    /// Idle wait per page in milliseconds (0..=1000).
    #[arg(long, default_value_t = 250)]
    poll_ms: u64,
    /// Retry window for an engine page that references an unbound order
    /// sequence before the target is moved close-only (0..=60000).
    #[arg(long, default_value_t = 30_000)]
    unknown_sequence_grace_ms: u64,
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

async fn build_ingestor(
    ledger: &OptionLedgerClient,
    entry: &OptionTargetEntry,
    page_limit: usize,
    poll: Duration,
    unknown_sequence_grace: Duration,
    at_tail_if_empty: bool,
) -> anyhow::Result<OptionIngestor> {
    matchengine_options_ledger::ingest::verify_contract(ledger, entry.contract, entry.target)
        .await
        .with_context(|| {
            format!(
                "verify option contract {} target {}",
                entry.contract, entry.target
            )
        })?;
    let engine = EngineEvents::connect(&entry.engine).context("build engine event client")?;
    let mut ingestor = OptionIngestor::new(
        ledger.clone(),
        engine,
        entry.target,
        entry.engine_id,
        page_limit,
        poll,
    )
    .with_unknown_sequence_grace(unknown_sequence_grace);
    ingestor
        .start(at_tail_if_empty)
        .await
        .with_context(|| format!("start option ingestor target {}", entry.target))?;
    Ok(ingestor)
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
    anyhow::ensure!(
        opt.unknown_sequence_grace_ms <= 60_000,
        "--unknown-sequence-grace-ms must be 0..=60000"
    );
    anyhow::ensure!(opt.max_inflight > 0, "--max-inflight must be positive");
    let ledger = OptionLedgerClient::connect_lazy_uri(&opt.ledger_addr)
        .context("build option ledger client")?;

    if let Some(path) = &opt.targets {
        if opt.engine.is_some() || !opt.ingest.is_empty() {
            anyhow::bail!("use either --targets, --engine or repeated --ingest, not a mix");
        }
        let file = OptionTargetsFile::load(path).context("load option target file")?;
        let mut ingestors = Vec::with_capacity(file.targets.len());
        let mut current = std::collections::BTreeMap::new();
        let mut pending: std::collections::BTreeMap<TargetId, OptionTargetEntry> =
            std::collections::BTreeMap::new();
        let poll = Duration::from_millis(opt.poll_ms);
        let unknown_sequence_grace = Duration::from_millis(opt.unknown_sequence_grace_ms);
        for entry in &file.targets {
            match build_ingestor(
                &ledger,
                entry,
                opt.page_limit,
                poll,
                unknown_sequence_grace,
                !opt.start_at_oldest,
            )
            .await
            {
                Ok(ingestor) => {
                    current.insert(
                        entry.target,
                        (entry.engine.clone(), entry.engine_id, entry.contract),
                    );
                    ingestors.push(ingestor);
                }
                Err(error) => {
                    pending.insert(entry.target, entry.clone());
                    eprintln!(
                        "option ingestor: target {} not ready yet: {error:#}",
                        entry.target
                    );
                }
            }
        }
        let cursors: Vec<_> = ingestors
            .iter()
            .map(|ingestor| (ingestor.target(), ingestor.cursor()))
            .collect();
        println!(
            "option ingestor set: ledger={} targets={} cursors={:?}",
            opt.ledger_addr,
            ingestors.len(),
            cursors
        );
        let mut tasks = OptionIngestorTasks::new(opt.max_inflight);
        for ingestor in ingestors {
            tasks.insert(ingestor);
        }
        let shutdown = matchengine_options_ledger::shutdown_signal();
        tokio::pin!(shutdown);
        let mut reload = tokio::time::interval(Duration::from_millis(
            opt.targets_reload_ms.clamp(500, 60_000),
        ));
        reload.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut observed_hash: Option<u64> = None;
        let mut observed_revision: Option<u64> = None;
        loop {
            tokio::select! {
                _ = &mut shutdown => break,
                _ = reload.tick() => {
                    let bytes = match std::fs::read(path) {
                        Ok(bytes) => bytes,
                        Err(error) => {
                            eprintln!(
                                "option ingestor: cannot read targets {}: {error}",
                                path.display()
                            );
                            continue;
                        }
                    };
                    let hash = u64::from_le_bytes(
                        blake3::hash(&bytes).as_bytes()[..8]
                            .try_into()
                            .expect("8-byte hash"),
                    );
                    if observed_hash != Some(hash) {
                        match OptionTargetsFile::load(path) {
                            Ok(file) => {
                                let revision = file.catalog_revision;
                                if revision_is_stale(observed_revision.unwrap_or(0), revision) {
                                    observed_hash = Some(hash);
                                    eprintln!(
                                        "option ingestor: ignoring stale catalog revision {revision} (applied {})",
                                        observed_revision.unwrap_or(0)
                                    );
                                    continue;
                                }
                                let desired: std::collections::BTreeMap<TargetId, (String, u64, u32)> = file
                                    .targets
                                    .iter()
                                    .map(|entry| {
                                        (
                                            entry.target,
                                            (entry.engine.clone(), entry.engine_id, entry.contract),
                                        )
                                    })
                                    .collect();
                                for target in tasks.targets() {
                                    if !desired.contains_key(&target) {
                                        let drained = if let Some(mut ingestor) =
                                            tasks.stop_target(target).await
                                        {
                                            ingestor.drain_bounded(16).await
                                        } else {
                                            0
                                        };
                                        pending.remove(&target);
                                        current.remove(&target);
                                        println!(
                                            "option ingestor: retired target {target} (drained_pages={drained})"
                                        );
                                    }
                                }
                                pending.retain(|target, _| desired.contains_key(target));
                                let mut changed_any = false;
                                for entry in &file.targets {
                                    let changed = current.get(&entry.target)
                                        != Some(&(
                                            entry.engine.clone(),
                                            entry.engine_id,
                                            entry.contract,
                                        ));
                                    if changed {
                                        changed_any = true;
                                        let _ = tasks.stop_target(entry.target).await;
                                        pending.insert(entry.target, entry.clone());
                                    }
                                }
                                observed_hash = Some(hash);
                                let revision_changed = observed_revision != Some(revision);
                                observed_revision = Some(revision);
                                if changed_any || revision_changed {
                                    println!(
                                        "option ingestor: reloaded {} targets in {} groups (catalog revision {revision})",
                                        desired.len(),
                                        file.groups.len()
                                    );
                                }
                            }
                            Err(error) => {
                                eprintln!("option ingestor: target file rejected: {error}");
                            }
                        }
                    }
                    // Retry contracts that the ledger had not configured yet.
                    // This runs on every reload tick, not only on a file hash
                    // change, so a slow ledger bootstrap cannot strand a target.
                    let retry: Vec<OptionTargetEntry> = pending.values().cloned().collect();
                    for entry in retry {
                        match build_ingestor(
                            &ledger,
                            &entry,
                            opt.page_limit,
                            poll,
                            unknown_sequence_grace,
                            !opt.start_at_oldest,
                        )
                        .await
                        {
                            Ok(ingestor) => {
                                pending.remove(&entry.target);
                                current.insert(
                                    entry.target,
                                    (entry.engine.clone(), entry.engine_id, entry.contract),
                                );
                                println!("option ingestor: added target {}", entry.target);
                                tasks.insert(ingestor);
                            }
                            Err(error) => eprintln!(
                                "option ingestor: target {} not ready yet: {error:#}",
                                entry.target
                            ),
                        }
                    }
                }
            }
        }
        let mut stats = IngestStats::default();
        for ingestor in tasks.stop_all().await {
            let ingestor_stats = ingestor.stats();
            stats.pages = stats.pages.saturating_add(ingestor_stats.pages);
            stats.events = stats.events.saturating_add(ingestor_stats.events);
            stats.applied = stats.applied.saturating_add(ingestor_stats.applied);
            stats.skipped = stats.skipped.saturating_add(ingestor_stats.skipped);
            stats.failures = stats.failures.saturating_add(ingestor_stats.failures);
            stats.unbound_retries = stats
                .unbound_retries
                .saturating_add(ingestor_stats.unbound_retries);
            stats.halted |= ingestor_stats.halted;
        }
        println!(
            "option ingestor set stopped: pages={} events={} applied={} skipped={} failures={} unbound_retries={} halted={}",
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

    if !opt.ingest.is_empty() {
        if opt.engine.is_some() {
            anyhow::bail!("use either --engine or repeated --ingest, not both");
        }
        let mut seen = HashMap::new();
        let mut ingestors = Vec::with_capacity(opt.ingest.len());
        for (target, engine_addr, engine_id, contract) in &opt.ingest {
            if seen.insert(*target, *contract).is_some() {
                anyhow::bail!("duplicate target {target} in --ingest");
            }
            matchengine_options_ledger::ingest::verify_contract(&ledger, *contract, *target)
                .await
                .with_context(|| format!("verify option contract {contract} target {target}"))?;
            let engine = EngineEvents::connect(engine_addr).context("build engine event client")?;
            let mut ingestor = OptionIngestor::new(
                ledger.clone(),
                engine,
                *target,
                *engine_id,
                opt.page_limit,
                Duration::from_millis(opt.poll_ms),
            )
            .with_unknown_sequence_grace(Duration::from_millis(opt.unknown_sequence_grace_ms));
            ingestor
                .start(!opt.start_at_oldest)
                .await
                .with_context(|| format!("start option ingestor target {target}"))?;
            ingestors.push(ingestor);
        }
        let mut set = OptionIngestorSet::new(ingestors).with_max_inflight(opt.max_inflight);
        println!(
            "option ingestor set: ledger={} targets={} cursors={:?}",
            opt.ledger_addr,
            set.len(),
            set.cursors()
        );
        set.run_until(async {
            matchengine_options_ledger::shutdown_signal().await;
        })
        .await;
        let stats = set.stats();
        println!(
            "option ingestor set stopped: pages={} events={} applied={} skipped={} failures={} unbound_retries={} halted={}",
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
    let engine = EngineEvents::connect(engine_addr).context("build engine event client")?;
    matchengine_options_ledger::ingest::verify_contract(&ledger, contract, target)
        .await
        .context("verify option contract")?;
    let mut ingestor = OptionIngestor::new(
        ledger,
        engine,
        target,
        engine_id,
        opt.page_limit,
        Duration::from_millis(opt.poll_ms),
    )
    .with_unknown_sequence_grace(Duration::from_millis(opt.unknown_sequence_grace_ms));
    ingestor
        .start(!opt.start_at_oldest)
        .await
        .context("start option ingestor")?;
    println!(
        "option ingestor: ledger={} engine={} target={} engine_id={} contract={} cursor={:?}",
        opt.ledger_addr,
        engine_addr,
        target,
        engine_id,
        contract,
        ingestor.cursor()
    );
    ingestor
        .run_until(async {
            matchengine_options_ledger::shutdown_signal().await;
        })
        .await;
    let stats = ingestor.stats();
    println!(
        "option ingestor stopped: pages={} events={} applied={} skipped={} failures={} unbound_retries={} halted={}",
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
