//! Option-ledger outbox dispatcher: the sole engine writer for option intents.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use matchengine_options_ledger::client::OptionLedgerClient;
use matchengine_options_ledger::dispatch::EngineTarget;
use matchengine_options_ledger::dispatch::OptionDispatcher;
use matchengine_options_ledger::targets::OptionTargetsFile;
use matchengine_options_ledger::targets::revision_is_stale;

#[derive(Parser, Debug)]
#[command(about = "Dispatch pending options-ledger intents to the match engine")]
struct Opt {
    /// Option ledger API address (`host:port` or `http://` URI).
    #[arg(long, default_value = "127.0.0.1:7200")]
    ledger_addr: String,
    /// Repeatable `options_target=engine_http_addr=engine_id`.
    #[arg(long = "engine", value_parser = parse_engine)]
    engines: Vec<(u64, EngineTarget)>,
    /// Dynamic target file rendered by the control plane. When set, it replaces
    /// `--engine` and is reloaded on a content hash so a new date does not roll
    /// the Deployment.
    #[arg(long)]
    targets: Option<PathBuf>,
    /// Target-file poll interval.
    #[arg(long, default_value_t = 5_000)]
    targets_reload_ms: u64,
    /// Pending outbox page size.
    #[arg(long, default_value_t = 128)]
    page_limit: usize,
    /// Idle poll interval in milliseconds.
    #[arg(long, default_value_t = 25)]
    poll_ms: u64,
    /// Idle wait for a claimable outbox page in milliseconds. 0 falls back to
    /// the fixed poll; the server caps one wait at 5,000 ms.
    #[arg(long, default_value_t = 1_000)]
    await_pending_ms: u64,
    /// Replicated lease owner id. Defaults to a hostname/pid hash.
    #[arg(long)]
    worker_id: Option<u64>,
    /// Replicated lease length in milliseconds (1,000..=300,000).
    #[arg(long, default_value_t = 30_000)]
    lease_ms: u64,
}

fn parse_engine(value: &str) -> Result<(u64, EngineTarget), String> {
    let mut parts = value.split('=');
    let target = parts
        .next()
        .ok_or_else(|| "engine must be target=addr=engine_id".to_string())?
        .parse::<u64>()
        .map_err(|error| format!("invalid target: {error}"))?;
    let http_addr = parts
        .next()
        .ok_or_else(|| "engine must be target=addr=engine_id".to_string())?
        .to_string();
    let engine_id = parts
        .next()
        .ok_or_else(|| "engine must be target=addr=engine_id".to_string())?
        .parse::<u64>()
        .map_err(|error| format!("invalid engine id: {error}"))?;
    if parts.next().is_some() || http_addr.is_empty() {
        return Err("engine must be target=addr=engine_id".to_string());
    }
    Ok((
        target,
        EngineTarget {
            http_addr,
            engine_id,
        },
    ))
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    let opt = Opt::parse();
    anyhow::ensure!(
        (1..=4096).contains(&opt.page_limit),
        "--page-limit must be 1..=4096"
    );
    anyhow::ensure!(
        opt.targets.is_some() || !opt.engines.is_empty(),
        "at least one --engine or --targets is required"
    );
    let mut targets = std::collections::HashMap::new();
    if let Some(path) = &opt.targets {
        anyhow::ensure!(
            opt.engines.is_empty(),
            "--engine and --targets are mutually exclusive"
        );
        for (target, engine) in OptionTargetsFile::load(path)
            .context("load option target file")?
            .engines()
        {
            targets.insert(target, engine);
        }
    } else {
        for (target, engine) in &opt.engines {
            if targets.insert(*target, engine.clone()).is_some() {
                anyhow::bail!("duplicate option target {target} in --engine");
            }
        }
    }
    let ledger = OptionLedgerClient::connect_lazy_uri(&opt.ledger_addr)
        .context("build option ledger client")?;
    let mut dispatcher = OptionDispatcher::new(
        ledger,
        targets,
        opt.page_limit,
        Duration::from_millis(opt.poll_ms),
    )
    .map_err(|error| anyhow::anyhow!(error))?;
    if let Some(worker) = opt.worker_id {
        dispatcher = dispatcher.with_lease(worker, opt.lease_ms);
    }
    dispatcher = dispatcher.with_await_pending(Duration::from_millis(opt.await_pending_ms));
    println!(
        "option dispatcher: ledger={} targets={} page_limit={} poll={}ms await_pending={}ms worker={} lease={}ms",
        opt.ledger_addr,
        dispatcher.targets().count(),
        opt.page_limit,
        opt.poll_ms,
        dispatcher.await_pending().as_millis(),
        dispatcher.worker(),
        opt.lease_ms
    );
    let shutdown = matchengine_options_ledger::shutdown_signal();
    tokio::pin!(shutdown);
    let mut reload = tokio::time::interval(Duration::from_millis(
        opt.targets_reload_ms.clamp(500, 60_000),
    ));
    reload.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut observed_hash: Option<u64> = None;
    let mut observed_revision = 0u64;
    loop {
        tokio::select! {
            _ = &mut shutdown => break,
            _ = dispatcher.tick() => {}
            _ = reload.tick(), if opt.targets.is_some() => {
                let Some(path) = &opt.targets else { continue };
                let bytes = match std::fs::read(path) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        eprintln!("option dispatcher: cannot read targets {}: {error}", path.display());
                        continue;
                    }
                };
                let hash = u64::from_le_bytes(
                    blake3::hash(&bytes).as_bytes()[..8]
                        .try_into()
                        .expect("8-byte hash"),
                );
                if observed_hash == Some(hash) {
                    continue;
                }
                match OptionTargetsFile::load(path) {
                    Ok(file) => {
                        let revision = file.catalog_revision;
                        if revision_is_stale(observed_revision, revision) {
                            observed_hash = Some(hash);
                            eprintln!(
                                "option dispatcher: ignoring stale catalog revision {revision} (applied {observed_revision})"
                            );
                            continue;
                        }
                        let groups = file.groups.len();
                        let desired: std::collections::BTreeMap<_, _> = file
                            .engines()
                            .into_iter()
                            .collect();
                        if dispatcher.target_configs() == desired {
                            // A phase/readiness annotation changed but the
                            // engine mapping did not: no lane to re-key, and
                            // the ledger cursor stays valid (#53c).
                            observed_hash = Some(hash);
                            observed_revision = revision;
                            continue;
                        }
                        match dispatcher.set_targets(desired.into_iter().collect()) {
                        Ok(()) => {
                            observed_hash = Some(hash);
                            observed_revision = revision;
                            println!(
                                "option dispatcher: reloaded {} targets in {groups} groups (catalog revision {revision})",
                                dispatcher.targets().count()
                            );
                        }
                        Err(error) => eprintln!(
                            "option dispatcher: target reload rejected: {error}"
                        ),
                        }
                    }
                    Err(error) => eprintln!(
                        "option dispatcher: target file rejected: {error}"
                    ),
                }
            }
        }
    }
    let stats = dispatcher.stats();
    println!(
        "option dispatcher stopped: scanned={} submitted={} cancelled={} amended={} rejected={} expired={} failures={} batches={} await_waits={} await_ready={} await_timeouts={} await_errors={}",
        stats.scanned,
        stats.submitted,
        stats.cancelled,
        stats.amended,
        stats.rejected,
        stats.expired,
        stats.failures,
        stats.batches,
        stats.await_waits,
        stats.await_ready,
        stats.await_timeouts,
        stats.await_errors
    );
    Ok(())
}
