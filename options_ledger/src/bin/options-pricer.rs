//! Off-ledger options pricer and risk service (`options-pricer`).
//!
//! Reads underlying and option quotes from files/HTTP, computes Black-Scholes
//! marks, IVs and Greeks, evaluates the stress checkpoint, and publishes:
//!
//! - a replicated `SetRiskCheckpoint` to the options ledger (when configured);
//! - a latest-value mark/IV/Greeks view on NATS;
//! - `GET /v1/chain`, `GET /v1/mark/{underlying}`, `/health`, `/ready` and
//!   `/metrics` for the terminal/chain read model.
//!
//! It never writes order-book state. One pricer is expected per underlying.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::extract::Path as AxumPath;
use axum::extract::Query;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use clap::Parser;
use matchengine_options_ledger::OptionCommand;
use matchengine_options_ledger::OptionOutcome;
use matchengine_options_ledger::client::OptionLedgerClient;
use matchengine_options_ledger::risk::ChainRow;
use matchengine_options_ledger::risk::EvaluatedOption;
use matchengine_options_ledger::risk::OptionQuote;
use matchengine_options_ledger::risk::RiskContract;
use matchengine_options_ledger::risk::RiskParams;
use matchengine_options_ledger::risk::SourceSample;
use matchengine_options_ledger::risk::chain_page;
use matchengine_options_ledger::risk::checkpoint;
use matchengine_options_ledger::risk::evaluate_contract;
use matchengine_options_ledger::risk::move_allowed;
use matchengine_options_ledger::risk::quorum_price;
use matchengine_options_ledger::risk::surfaces;
use matchengine_options_ledger::types::OptionErrorCode;
use matchengine_options_ledger::types::OptionRight;
use matchengine_options_ledger::types::OptionRiskCheckpoint;
use matchengine_options_ledger::types::OptionRiskPolicy;
use matchengine_raft::order_book::Fixed;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;
use tokio::sync::RwLock;
use tokio::sync::watch;

#[derive(Parser, Debug, Clone)]
#[clap(about = "Off-ledger options pricer, stress checkpoint and chain read model")]
struct Opt {
    /// HTTP chain/mark listener.
    #[clap(long, default_value = "127.0.0.1:24810")]
    addr: String,

    /// Options ledger API address; repeat for voters. Enables checkpoint writes.
    #[clap(long = "ledger-addr")]
    ledger_addrs: Vec<String>,

    /// Underlying id shared by the configured contracts.
    #[clap(long, default_value_t = 1)]
    underlying_id: u32,

    /// Static underlying price (one source). Prefer `--underlying-url` in production.
    #[clap(long)]
    underlying_price: Option<String>,

    /// JSON file with `{ "price": "...", "tsMs": 0 }`.
    #[clap(long)]
    underlying_file: Option<PathBuf>,

    /// HTTP JSON endpoints returning `{ "price": "..." }`; repeatable.
    #[clap(long = "underlying-url")]
    underlying_urls: Vec<String>,

    /// Minimum fresh, mutually consistent underlying sources.
    #[clap(long, default_value_t = 1)]
    min_underlying_sources: usize,

    /// Maximum source disagreement from the median, in basis points.
    #[clap(long, default_value_t = 50.0)]
    underlying_quorum_bps: f64,

    /// A source older than this is ignored.
    #[clap(long, default_value_t = 5_000)]
    underlying_max_age_ms: u64,

    /// Reject a jump larger than this from the previous accepted price; 0 disables.
    #[clap(long, default_value_t = 0.0)]
    underlying_max_move_bps: f64,

    /// Continuously compounded risk-free rate.
    #[clap(long, default_value_t = 0.0)]
    risk_free_rate: f64,

    /// Continuous dividend/carry yield.
    #[clap(long, default_value_t = 0.0)]
    dividend_yield: f64,

    /// Adverse spot move for the stress grid (0.20 = 20%).
    #[clap(long, default_value_t = 0.20)]
    stress_spot: f64,

    /// Adverse volatility move in vol points (0.10 = +10 points).
    #[clap(long, default_value_t = 0.10)]
    stress_vol: f64,

    /// Time stress for the grid, in milliseconds.
    #[clap(long, default_value_t = 86_400_000)]
    stress_time_ms: u64,

    /// Optional replicated risk policy file (OptionRiskPolicy JSON). When set,
    /// the policy is validated and published to the ledger before checkpoints.
    #[clap(long)]
    risk_policy_file: Option<PathBuf>,

    /// Contract terms file (array of RiskContract JSON).
    #[clap(long)]
    contracts_file: PathBuf,

    /// Option quote file (array of OptionQuote JSON).
    #[clap(long)]
    quotes_file: Option<PathBuf>,

    /// Option quote HTTP endpoints returning the same array; repeatable.
    #[clap(long = "quotes-url")]
    quotes_urls: Vec<String>,

    /// Ignore quotes older than this.
    #[clap(long, default_value_t = 5_000)]
    quote_max_age_ms: u64,

    /// Refresh cadence.
    #[clap(long, default_value_t = 1_000)]
    refresh_ms: u64,

    /// Minimum time between replicated checkpoints even when prices move.
    #[clap(long, default_value_t = 2_000)]
    checkpoint_refresh_ms: u64,

    /// Ledger risk-checkpoint freshness window; the pricer refreshes at half.
    #[clap(long, default_value_t = 5_000)]
    risk_max_age_ms: u64,

    /// NATS server for the latest-value mark view.
    #[clap(long, env = "NATS_URL")]
    nats_url: Option<String>,

    /// Subject prefix; the mark subject is `<prefix>.mark.<underlying>`.
    #[clap(long, default_value = "options")]
    nats_prefix: String,

    /// Build one snapshot, print it, and exit (no ledger/NATS writes).
    #[clap(long)]
    once: bool,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum RightFile {
    Call,
    Put,
}

impl From<RightFile> for OptionRight {
    fn from(right: RightFile) -> Self {
        match right {
            RightFile::Call => Self::Call,
            RightFile::Put => Self::Put,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContractFile {
    contract: u32,
    #[serde(default, alias = "underlyingId", alias = "underlying_id")]
    underlying: u32,
    /// Canonical public option symbol, e.g. `qqq-261225-650-c`. The options
    /// control plane renders it into `contracts.json`; older files omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    symbol: Option<String>,
    strike: Fixed,
    expiry_ts: u64,
    right: RightFile,
    multiplier: Fixed,
}

impl ContractFile {
    fn risk_contract(&self) -> RiskContract {
        RiskContract {
            contract: self.contract,
            underlying_id: self.underlying,
            strike: self.strike,
            expiry_ts: self.expiry_ts,
            right: self.right.into(),
            multiplier: self.multiplier,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UnderlyingFile {
    price: Fixed,
    #[serde(default, alias = "tsMs", alias = "ts_ms")]
    ts_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct MarkView {
    schema: u8,
    underlying: u32,
    underlying_price: Fixed,
    underlying_ts_ms: u64,
    epoch: u64,
    ts_ms: u64,
    healthy: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_error: Option<String>,
    marks: Vec<MarkEntry>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct MarkEntry {
    contract: u32,
    /// Public option symbol when the contracts file carries one. Market-data
    /// uses it to route a mark to the discovered feed without guessing terms.
    #[serde(skip_serializing_if = "Option::is_none")]
    symbol: Option<String>,
    mark: Fixed,
    iv: Fixed,
    #[serde(skip_serializing_if = "Option::is_none")]
    bid_iv: Option<Fixed>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ask_iv: Option<Fixed>,
    delta: Fixed,
    gamma: Fixed,
    vega: Fixed,
    theta: Fixed,
    rho: Fixed,
    stress_im_per_contract: Fixed,
    stress_mm_per_contract: Fixed,
}

#[derive(Clone, Debug)]
struct Snapshot {
    underlying: u32,
    underlying_price: Fixed,
    epoch: u64,
    ts_ms: u64,
    healthy: bool,
    source_error: Option<String>,
    evaluated: Vec<EvaluatedOption>,
    rows: Vec<ChainRow>,
    mark_view: MarkView,
}

impl Snapshot {
    fn checkpoint(&self, params: &RiskParams, epoch: u64) -> Result<OptionRiskCheckpoint, String> {
        checkpoint(
            params,
            epoch,
            self.ts_ms,
            self.underlying_price,
            &self.evaluated,
        )
        .map_err(|error| error.reason().to_string())
    }
}

#[derive(Default)]
struct Metrics {
    refreshes: AtomicU64,
    checkpoints: AtomicU64,
    checkpoint_errors: AtomicU64,
    quoted_contracts: AtomicU64,
    evaluated_contracts: AtomicU64,
    source_errors: AtomicU64,
    contract_reloads: AtomicU64,
    last_checkpoint_ms: AtomicU64,
}

#[derive(Clone)]
struct HttpState {
    latest: Arc<RwLock<Option<Snapshot>>>,
    ledger_epoch: Arc<AtomicU64>,
    metrics: Arc<Metrics>,
}

#[derive(Debug, Deserialize)]
struct ChainQuery {
    underlying: Option<u32>,
    #[serde(default)]
    expiry_ts: Option<u64>,
    #[serde(default)]
    right: Option<String>,
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    limit: Option<usize>,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let opt = Opt::parse();
    if opt.quotes_file.is_none() && opt.quotes_urls.is_empty() {
        return Err("--quotes-file or --quotes-url is required".into());
    }
    if opt.underlying_price.is_none()
        && opt.underlying_file.is_none()
        && opt.underlying_urls.is_empty()
    {
        return Err("--underlying-price, --underlying-file or --underlying-url is required".into());
    }
    let params = RiskParams {
        underlying_id: opt.underlying_id,
        rate: opt.risk_free_rate,
        dividend: opt.dividend_yield,
        stress_spot: opt.stress_spot,
        stress_vol: opt.stress_vol,
        stress_time_ms: opt.stress_time_ms,
    };
    params
        .validate()
        .map_err(|error| format!("invalid risk parameters: {}", error.reason()))?;
    let (contracts, symbols) = load_contracts_with_symbols(&opt.contracts_file, opt.underlying_id)?;
    if contracts.is_empty() {
        return Err("contracts file has no contracts for the configured underlying".into());
    }
    let ledger = if opt.ledger_addrs.is_empty() {
        None
    } else {
        Some(connect_ledger(&opt.ledger_addrs, &contracts, opt.underlying_id).await?)
    };
    let policy = match &opt.risk_policy_file {
        Some(path) => Some(load_policy(path, opt.underlying_id)?),
        None => None,
    };
    if !opt.once
        && let (Some(client), Some(policy)) = (&ledger, &policy)
    {
        publish_policy(client, policy)
            .await
            .map_err(|error| format!("publish risk policy: {error}"))?;
    }
    let metrics = Arc::new(Metrics::default());
    let epoch = match &ledger {
        Some(client) => ledger_epoch(client, &contracts).await,
        None => 1,
    };
    let epoch = Arc::new(AtomicU64::new(epoch));
    let latest = Arc::new(RwLock::new(None::<Snapshot>));
    let http = HttpState {
        latest: latest.clone(),
        ledger_epoch: epoch.clone(),
        metrics: metrics.clone(),
    };
    if opt.once {
        let mut previous = None;
        let mut pending = None;
        let snapshot = build_snapshot(
            &opt,
            &params,
            &contracts,
            &symbols,
            None,
            &mut previous,
            &mut pending,
            now_ms(),
        )
        .await?;
        let checkpoint = snapshot.checkpoint(&params, epoch.load(Ordering::Acquire))?;
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "snapshot": snapshot.mark_view,
                "chain": snapshot.rows,
                "checkpoint": checkpoint,
                "policy": policy,
            }))?
        );
        return Ok(());
    }

    let (stop_tx, stop_rx) = watch::channel(false);
    let loop_task = tokio::spawn(run_loop(
        opt.clone(),
        params,
        contracts,
        symbols,
        ledger,
        latest,
        epoch,
        metrics,
        stop_rx,
    ));

    let listener = tokio::net::TcpListener::bind(&opt.addr).await?;
    let addr = listener.local_addr()?;
    tracing::info!(%addr, "options pricer listening");
    let app = Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .route("/metrics", get(metrics_handler))
        .route("/v1/mark/{underlying}", get(mark_handler))
        .route("/v1/chain", get(chain_handler))
        .route("/v1/surface", get(surface_handler))
        .with_state(http);
    tokio::select! {
        result = axum::serve(listener, app) => { result?; }
        _ = shutdown_signal() => {}
    }
    let _ = stop_tx.send(true);
    let _ = loop_task.await;
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(signal) = sigterm.as_mut() {
                    signal.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn load_policy(path: &PathBuf, underlying: u32) -> Result<OptionRiskPolicy, String> {
    let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let policy: OptionRiskPolicy =
        serde_json::from_slice(&bytes).map_err(|error| format!("{}: {error}", path.display()))?;
    policy
        .validate()
        .map_err(|error| format!("{}: {error:?}", path.display()))?;
    if policy.underlying_id != underlying {
        return Err(format!(
            "{}: underlying {} does not match --underlying-id {underlying}",
            path.display(),
            policy.underlying_id
        ));
    }
    Ok(policy)
}

async fn publish_policy(
    client: &OptionLedgerClient,
    policy: &OptionRiskPolicy,
) -> Result<(), String> {
    let response = client
        .submit(&OptionCommand::SetRiskPolicy {
            policy: policy.clone(),
        })
        .await
        .map_err(|error| error.to_string())?;
    match response.outcome {
        OptionOutcome::RiskPolicy { .. } => Ok(()),
        OptionOutcome::Rejected { code } => Err(format!("rejected: {code:?}")),
        other => Err(format!("unexpected policy response: {other:?}")),
    }
}

#[cfg(test)]
fn load_contracts(path: &PathBuf, underlying: u32) -> Result<Vec<RiskContract>, String> {
    Ok(load_contracts_with_symbols(path, underlying)?.0)
}

/// Loads the risk contracts plus the contract-id → public-symbol map used by
/// the public `MarkView`.
fn load_contracts_with_symbols(
    path: &PathBuf,
    underlying: u32,
) -> Result<(Vec<RiskContract>, BTreeMap<u32, String>), String> {
    let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let files: Vec<ContractFile> =
        serde_json::from_slice(&bytes).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut contracts = Vec::new();
    let mut symbols = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for file in files {
        if file.underlying != underlying {
            continue;
        }
        if file.contract == 0 || !seen.insert(file.contract) {
            return Err(format!("duplicate contract id {}", file.contract));
        }
        if let Some(symbol) = file
            .symbol
            .clone()
            .filter(|symbol| !symbol.trim().is_empty())
        {
            symbols.insert(file.contract, symbol.to_ascii_lowercase());
        }
        contracts.push(file.risk_contract());
    }
    Ok((contracts, symbols))
}

async fn connect_ledger(
    addrs: &[String],
    contracts: &[RiskContract],
    underlying: u32,
) -> Result<OptionLedgerClient, Box<dyn std::error::Error>> {
    let client = OptionLedgerClient::connect_lazy_uris(addrs)
        .map_err(|error| format!("connect options ledger: {error}"))?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        match verify_contracts(&client, contracts, underlying).await {
            Ok(()) => return Ok(client),
            Err(error) if tokio::time::Instant::now() < deadline => {
                tracing::warn!(%error, "options ledger contracts not ready; retrying");
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Err(error) => return Err(format!("verify ledger contracts: {error}").into()),
        }
    }
}

async fn verify_contracts(
    client: &OptionLedgerClient,
    contracts: &[RiskContract],
    underlying: u32,
) -> Result<(), String> {
    for contract in contracts {
        let spec = client
            .contract(contract.contract)
            .await
            .map_err(|error| format!("read contract {}: {error}", contract.contract))?
            .ok_or_else(|| format!("ledger has no contract {}", contract.contract))?;
        if spec.underlying_id != underlying
            || spec.strike != contract.strike
            || spec.expiry_ts != contract.expiry_ts
            || spec.right != contract.right
            || spec.contract_multiplier != contract.multiplier
        {
            return Err(format!(
                "contract {} terms differ from the ledger",
                contract.contract
            ));
        }
    }
    Ok(())
}

async fn ledger_epoch(client: &OptionLedgerClient, contracts: &[RiskContract]) -> u64 {
    let mut max = 0u64;
    for contract in contracts {
        if let Ok(Some(view)) = client.contract_risk(contract.contract).await {
            max = max.max(view.risk_epoch);
        }
    }
    max.saturating_add(1).max(1)
}

#[allow(clippy::too_many_arguments)]
async fn run_loop(
    opt: Opt,
    params: RiskParams,
    mut contracts: Vec<RiskContract>,
    mut symbols: BTreeMap<u32, String>,
    ledger: Option<OptionLedgerClient>,
    latest: Arc<RwLock<Option<Snapshot>>>,
    epoch: Arc<AtomicU64>,
    metrics: Arc<Metrics>,
    mut stop: watch::Receiver<bool>,
) {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let mut previous_price: Option<f64> = None;
    let mut pending_move: Option<f64> = None;
    let mut last_checkpoint: Option<tokio::time::Instant> = None;
    let mut last_hash: Option<u64> = None;
    // `main` loaded and verified the file before entering the loop. Start
    // unknown so the first tick reconciles a file that changed in between
    // (or a ledger that was still catching up) instead of pinning a hash for
    // contracts that were never adopted.
    let mut contracts_hash = None;
    // A ConfigMap symlink can swap between the hash read and the body read,
    // so also reconcile the contract set periodically even when the hash looks
    // unchanged. This is a cheap idempotent verification (one read/contract).
    let mut last_contract_reconcile = tokio::time::Instant::now() - Duration::from_secs(5);
    let mut nats: Option<async_nats::Client> = None;
    let mut next_nats_attempt = tokio::time::Instant::now();
    let refresh = Duration::from_millis(opt.refresh_ms.max(100));
    let mut tick = tokio::time::interval(refresh);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.tick().await;
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            _ = tick.tick() => {
                metrics.refreshes.fetch_add(1, Ordering::Relaxed);
                if let Some(hash) = file_hash(&opt.contracts_file)
                    && (contracts_hash != Some(hash)
                        || last_contract_reconcile.elapsed() >= Duration::from_secs(5))
                {
                    match load_contracts_with_symbols(&opt.contracts_file, opt.underlying_id) {
                        Ok((next, next_symbols)) if !next.is_empty() => {
                            let verified = match &ledger {
                                Some(client) => {
                                    verify_contracts(client, &next, opt.underlying_id).await
                                }
                                None => Ok(()),
                            };
                            if let Err(error) = verified {
                                // Leave the hash unset so the next refresh
                                // retries: the ledger bootstrap may still be
                                // applying a just-listed date.
                                tracing::warn!(%error, "contract reload rejected; retrying");
                            } else {
                                contracts = next;
                                symbols = next_symbols;
                                last_hash = None;
                                // Re-read after the load: the ConfigMap symlink
                                // can swap between the pre-load hash and the
                                // actual read. Pinning the post-load hash makes
                                // a racing update visible on the next tick.
                                contracts_hash = file_hash(&opt.contracts_file);
                                last_contract_reconcile = tokio::time::Instant::now();
                                metrics.contract_reloads.fetch_add(1, Ordering::Relaxed);
                                tracing::info!(count = contracts.len(), "contract terms reloaded");
                            }
                        }
                        Ok((_, _)) => tracing::warn!("contract reload produced no contracts"),
                        Err(error) => tracing::warn!(%error, "contract reload failed; retrying"),
                    }
                }
                if nats.is_none()
                    && let Some(url) = opt.nats_url.as_deref()
                    && tokio::time::Instant::now() >= next_nats_attempt
                {
                    match async_nats::connect(url).await {
                        Ok(client) => {
                            tracing::info!(%url, "NATS connected");
                            nats = Some(client);
                        }
                        Err(error) => {
                            tracing::warn!(%url, %error, "NATS connect failed; retrying");
                            next_nats_attempt =
                                tokio::time::Instant::now() + Duration::from_secs(5);
                        }
                    }
                }
                let now = now_ms();
                let mut snapshot = match build_snapshot(
                    &opt,
                    &params,
                    &contracts,
                    &symbols,
                    Some(&client),
                    &mut previous_price,
                    &mut pending_move,
                    now,
                )
                .await {
                    Ok(snapshot) => snapshot,
                    Err(error) => {
                        metrics.source_errors.fetch_add(1, Ordering::Relaxed);
                        tracing::warn!(%error, "snapshot refresh failed");
                        let mut guard = latest.write().await;
                        if let Some(existing) = guard.as_mut() {
                            existing.healthy = false;
                            existing.source_error = Some(error);
                        }
                        continue;
                    }
                };
                snapshot.epoch = epoch.load(Ordering::Acquire);
                snapshot.mark_view.epoch = snapshot.epoch;
                metrics
                    .quoted_contracts
                    .store(snapshot.evaluated.len() as u64, Ordering::Relaxed);
                metrics
                    .evaluated_contracts
                    .store(snapshot.evaluated.len() as u64, Ordering::Relaxed);
                if let Some(client) = &ledger {
                    let hash = snapshot_hash(&snapshot);
                    let age = last_checkpoint.map_or(Duration::MAX, |at| at.elapsed());
                    let due = last_hash != Some(hash)
                        || age >= Duration::from_millis(opt.checkpoint_refresh_ms.max(100))
                        || age >= Duration::from_millis((opt.risk_max_age_ms / 2).max(1));
                    if snapshot.healthy && !snapshot.evaluated.is_empty() && due {
                        let next_epoch = epoch.load(Ordering::Acquire);
                        match snapshot.checkpoint(&params, next_epoch) {
                            Ok(checkpoint) => match client
                                .submit(&OptionCommand::SetRiskCheckpoint { checkpoint })
                                .await
                            {
                                Ok(response) => match response.outcome {
                                    OptionOutcome::RiskCheckpoint { .. } => {
                                        epoch.store(next_epoch.saturating_add(1), Ordering::Release);
                                        last_checkpoint = Some(tokio::time::Instant::now());
                                        last_hash = Some(hash);
                                        metrics.checkpoints.fetch_add(1, Ordering::Relaxed);
                                        metrics
                                            .last_checkpoint_ms
                                            .store(now, Ordering::Relaxed);
                                    }
                                    OptionOutcome::Rejected { code } => {
                                        metrics.checkpoint_errors.fetch_add(1, Ordering::Relaxed);
                                        if matches!(code, OptionErrorCode::StaleRisk) {
                                            epoch.store(
                                                ledger_epoch(client, &contracts).await,
                                                Ordering::Release,
                                            );
                                        } else {
                                            tracing::warn!(?code, "risk checkpoint rejected");
                                        }
                                    }
                                    other => {
                                        metrics.checkpoint_errors.fetch_add(1, Ordering::Relaxed);
                                        tracing::warn!(?other, "unexpected risk response");
                                    }
                                },
                                Err(error) => {
                                    metrics.checkpoint_errors.fetch_add(1, Ordering::Relaxed);
                                    tracing::warn!(%error, "risk checkpoint submit failed");
                                }
                            },
                            Err(error) => {
                                metrics.checkpoint_errors.fetch_add(1, Ordering::Relaxed);
                                tracing::warn!(%error, "checkpoint build failed");
                            }
                        }
                    }
                }
                if let Some(publisher) = nats.as_ref() {
                    let subject = format!("{}.mark.{}", opt.nats_prefix, snapshot.underlying);
                    let payload = serde_json::to_vec(&snapshot.mark_view).unwrap_or_default();
                    if let Err(error) = publisher.publish(subject, payload.into()).await {
                        tracing::warn!(%error, "NATS mark publish failed; reconnecting");
                        nats = None;
                        next_nats_attempt = tokio::time::Instant::now() + Duration::from_secs(5);
                    }
                }
                *latest.write().await = Some(snapshot);
            }
        }
    }
}

fn snapshot_hash(snapshot: &Snapshot) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut feed = |value: i128| {
        for byte in value.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    feed(snapshot.underlying_price.raw());
    for option in &snapshot.evaluated {
        feed(i128::from(option.contract.contract));
        feed(option.mark.raw());
        feed(option.iv.raw());
        feed(option.stress_im_per_contract.raw());
        feed(option.quote.bid.raw());
        feed(option.quote.ask.raw());
        feed(option.quote.last.raw());
    }
    hash
}

#[allow(clippy::too_many_arguments)]
async fn build_snapshot(
    opt: &Opt,
    params: &RiskParams,
    contracts: &[RiskContract],
    symbols: &BTreeMap<u32, String>,
    client: Option<&reqwest::Client>,
    previous_price: &mut Option<f64>,
    pending_move: &mut Option<f64>,
    now: u64,
) -> Result<Snapshot, String> {
    let underlying = fetch_underlying(opt, client, previous_price, pending_move, now).await?;
    let quotes = fetch_quotes(opt, client, now).await?;
    let quote_by_contract: BTreeMap<u32, OptionQuote> = quotes
        .into_iter()
        .filter(|quote| !quote.is_stale(now, opt.quote_max_age_ms))
        .map(|quote| (quote.contract, quote))
        .collect();
    let mut evaluated = Vec::new();
    let mut errors = Vec::new();
    for contract in contracts {
        let Some(quote) = quote_by_contract.get(&contract.contract).copied() else {
            continue;
        };
        match evaluate_contract(params, *contract, quote, underlying.price, now) {
            Ok(option) => evaluated.push(option),
            Err(error) => errors.push(format!("{}: {}", contract.contract, error.reason())),
        }
    }
    if evaluated.is_empty() {
        return Err(format!("no evaluated contracts ({})", errors.join(", ")));
    }
    let rows = evaluated
        .iter()
        .map(ChainRow::from_evaluated)
        .collect::<Vec<_>>();
    let source_error = if errors.is_empty() {
        None
    } else {
        Some(errors.join("; "))
    };
    let marks = evaluated
        .iter()
        .map(|option| MarkEntry {
            contract: option.contract.contract,
            symbol: symbols.get(&option.contract.contract).cloned(),
            mark: option.mark,
            iv: option.iv,
            bid_iv: option.bid_iv,
            ask_iv: option.ask_iv,
            delta: option.greeks.delta,
            gamma: option.greeks.gamma,
            vega: option.greeks.vega,
            theta: option.greeks.theta,
            rho: option.greeks.rho,
            stress_im_per_contract: option.stress_im_per_contract,
            stress_mm_per_contract: option.stress_mm_per_contract,
        })
        .collect();
    Ok(Snapshot {
        underlying: params.underlying_id,
        underlying_price: underlying.price,
        epoch: 0,
        ts_ms: now,
        healthy: true,
        source_error: source_error.clone(),
        evaluated,
        rows,
        mark_view: MarkView {
            schema: 1,
            underlying: params.underlying_id,
            underlying_price: underlying.price,
            underlying_ts_ms: now,
            epoch: 0,
            ts_ms: now,
            healthy: true,
            source_error: source_error.clone(),
            marks,
        },
    })
}

#[derive(Debug)]
struct UnderlyingResult {
    price: Fixed,
}

async fn fetch_underlying(
    opt: &Opt,
    client: Option<&reqwest::Client>,
    previous: &mut Option<f64>,
    pending: &mut Option<f64>,
    now: u64,
) -> Result<UnderlyingResult, String> {
    let mut samples = Vec::new();
    let mut errors = Vec::new();
    if let Some(price) = &opt.underlying_price {
        let price: Fixed = price
            .parse()
            .map_err(|_| "--underlying-price is not a decimal".to_string())?;
        if price > Fixed::ZERO {
            samples.push(SourceSample {
                price: price.to_f64(),
                ts_ms: now,
            });
        }
    }
    if let Some(path) = &opt.underlying_file {
        match std::fs::read(path) {
            Ok(bytes) => match serde_json::from_slice::<UnderlyingFile>(&bytes) {
                Ok(file) if file.price > Fixed::ZERO => samples.push(SourceSample {
                    price: file.price.to_f64(),
                    ts_ms: if file.ts_ms == 0 { now } else { file.ts_ms },
                }),
                Ok(_) => errors.push(format!("{}: non-positive price", path.display())),
                Err(error) => errors.push(format!("{}: {error}", path.display())),
            },
            Err(error) => errors.push(format!("{}: {error}", path.display())),
        }
    }
    let client = client.cloned().unwrap_or_else(reqwest::Client::new);
    let urls = opt.underlying_urls.clone();
    let fetches = urls.into_iter().map(|url| {
        let client = client.clone();
        async move {
            let response = client
                .get(&url)
                .send()
                .await
                .map_err(|error| format!("{url}: {error}"))?;
            let value: Value = response
                .json()
                .await
                .map_err(|error| format!("{url}: {error}"))?;
            let price_key = if value.get("price").is_some() {
                "price"
            } else if value.get("indexPrice").is_some() {
                "indexPrice"
            } else {
                return Err(format!("{url}: no price field"));
            };
            let price: Fixed = serde_json::from_value(value[price_key].clone())
                .map_err(|error| format!("{url}: invalid price: {error}"))?;
            let ts_ms = value
                .get("tsMs")
                .or_else(|| value.get("ts_ms"))
                .or_else(|| value.get("time"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            Ok(SourceSample {
                price: price.to_f64(),
                ts_ms: if ts_ms == 0 { now } else { ts_ms },
            })
        }
    });
    for result in futures::future::join_all(fetches).await {
        match result {
            Ok(sample) if sample.price > 0.0 => samples.push(sample),
            Ok(_) => errors.push("non-positive price".to_string()),
            Err(error) => errors.push(error),
        }
    }
    let selected = quorum_price(
        &samples,
        now,
        opt.underlying_max_age_ms,
        opt.min_underlying_sources,
        opt.underlying_quorum_bps,
    )
    .map_err(|error| {
        format!(
            "underlying sources: {}{}{}",
            error.reason(),
            if errors.is_empty() { "" } else { ": " },
            errors.join("; ")
        )
    })?;
    if let Some(prev) = *previous
        && opt.underlying_max_move_bps > 0.0
        && !move_allowed(prev, selected, opt.underlying_max_move_bps)
    {
        let confirmed = pending
            .is_some_and(|pending| move_allowed(pending, selected, opt.underlying_max_move_bps));
        if !confirmed {
            *pending = Some(selected);
            return Err(format!(
                "underlying move guard: {prev} -> {selected} exceeds {} bps",
                opt.underlying_max_move_bps
            ));
        }
    }
    *previous = Some(selected);
    *pending = None;
    Ok(UnderlyingResult {
        price: Fixed::from(selected),
    })
}

async fn fetch_quotes(
    opt: &Opt,
    client: Option<&reqwest::Client>,
    now: u64,
) -> Result<Vec<OptionQuote>, String> {
    let mut quotes = Vec::new();
    if let Some(path) = &opt.quotes_file {
        let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let file: Vec<OptionQuote> = serde_json::from_slice(&bytes)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        quotes.extend(file);
    }
    let client = client.cloned().unwrap_or_else(reqwest::Client::new);
    for url in &opt.quotes_urls {
        let response = client
            .get(url)
            .send()
            .await
            .map_err(|error| format!("{url}: {error}"))?;
        let file: Vec<OptionQuote> = response
            .json()
            .await
            .map_err(|error| format!("{url}: {error}"))?;
        quotes.extend(file);
    }
    let mut merged: BTreeMap<u32, OptionQuote> = BTreeMap::new();
    for mut quote in quotes {
        if quote.ts_ms == 0 {
            quote.ts_ms = now;
        }
        merged
            .entry(quote.contract)
            .and_modify(|existing| {
                if quote.ts_ms >= existing.ts_ms {
                    *existing = quote;
                }
            })
            .or_insert(quote);
    }
    Ok(merged.into_values().collect())
}

async fn health(State(state): State<HttpState>) -> impl IntoResponse {
    let guard = state.latest.read().await;
    match guard.as_ref() {
        Some(_) => (StatusCode::OK, Json(json!({"status": "ok"}))),
        None => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"status": "starting"})),
        ),
    }
}

async fn ready(State(state): State<HttpState>) -> impl IntoResponse {
    let guard = state.latest.read().await;
    let healthy = guard.as_ref().is_some_and(|snapshot| snapshot.healthy);
    let status = if healthy {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let body = guard.as_ref().map_or_else(
        || json!({"ready": false, "reason": "no snapshot"}),
        |snapshot| {
            json!({
                "ready": snapshot.healthy,
                "underlying": snapshot.underlying,
                "underlyingPrice": snapshot.underlying_price,
                "epoch": snapshot.epoch,
                "tsMs": snapshot.ts_ms,
                "marks": snapshot.evaluated.len(),
                "sourceError": snapshot.source_error,
            })
        },
    );
    (status, Json(body))
}

async fn metrics_handler(State(state): State<HttpState>) -> impl IntoResponse {
    let guard = state.latest.read().await;
    let metrics = &state.metrics;
    Json(json!({
        "healthy": guard.as_ref().is_some_and(|snapshot| snapshot.healthy),
        "underlying": guard.as_ref().map(|snapshot| snapshot.underlying),
        "underlying_price": guard.as_ref().map(|snapshot| snapshot.underlying_price),
        "epoch": state.ledger_epoch.load(Ordering::Relaxed),
        "contracts": guard.as_ref().map_or(0, |snapshot| snapshot.rows.len()),
        "refreshes": metrics.refreshes.load(Ordering::Relaxed),
        "checkpoints": metrics.checkpoints.load(Ordering::Relaxed),
        "checkpoint_errors": metrics.checkpoint_errors.load(Ordering::Relaxed),
        "quoted_contracts": metrics.quoted_contracts.load(Ordering::Relaxed),
        "evaluated_contracts": metrics.evaluated_contracts.load(Ordering::Relaxed),
        "source_errors": metrics.source_errors.load(Ordering::Relaxed),
        "contract_reloads": metrics.contract_reloads.load(Ordering::Relaxed),
        "last_checkpoint_ms": metrics.last_checkpoint_ms.load(Ordering::Relaxed),
        "chain": guard.as_ref().map_or(0, |snapshot| snapshot.rows.len()),
    }))
}

async fn mark_handler(
    State(state): State<HttpState>,
    AxumPath(underlying): AxumPath<u32>,
) -> impl IntoResponse {
    let guard = state.latest.read().await;
    match guard.as_ref() {
        Some(snapshot) if snapshot.underlying == underlying => {
            (StatusCode::OK, Json(json!(snapshot.mark_view.clone())))
        }
        Some(_) => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "unknown underlying"})),
        ),
        None => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "no snapshot"})),
        ),
    }
}

async fn chain_handler(
    State(state): State<HttpState>,
    Query(query): Query<ChainQuery>,
) -> impl IntoResponse {
    let guard = state.latest.read().await;
    let Some(snapshot) = guard.as_ref() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "no snapshot"})),
        );
    };
    if let Some(underlying) = query.underlying
        && underlying != snapshot.underlying
    {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "unknown underlying"})),
        );
    }
    let right = match query.right.as_deref() {
        None | Some("") => None,
        Some("call") => Some(OptionRight::Call),
        Some("put") => Some(OptionRight::Put),
        Some(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "right must be call or put"})),
            );
        }
    };
    let page = chain_page(
        snapshot.rows.clone(),
        query.expiry_ts,
        right,
        query.offset,
        query.limit.unwrap_or(100),
    );
    (
        StatusCode::OK,
        Json(json!({
            "underlying": snapshot.underlying,
            "underlyingPrice": snapshot.underlying_price,
            "tsMs": snapshot.ts_ms,
            "epoch": snapshot.epoch,
            "healthy": snapshot.healthy,
            "chain": page,
        })),
    )
}

async fn surface_handler(
    State(state): State<HttpState>,
    Query(query): Query<ChainQuery>,
) -> impl IntoResponse {
    let guard = state.latest.read().await;
    let Some(snapshot) = guard.as_ref() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "no snapshot"})),
        );
    };
    let mut values = surfaces(&snapshot.rows);
    if let Some(expiry) = query.expiry_ts {
        values.retain(|surface| surface.expiry_ts == expiry);
    }
    if let Some(right) = query.right.as_deref() {
        let wanted = match right {
            "call" => OptionRight::Call,
            "put" => OptionRight::Put,
            _ => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "right must be call or put"})),
                );
            }
        };
        values.retain(|surface| surface.right == wanted);
    }
    (
        StatusCode::OK,
        Json(json!({
            "underlying": snapshot.underlying,
            "tsMs": snapshot.ts_ms,
            "surfaces": values,
        })),
    )
}

fn file_hash(path: &PathBuf) -> Option<u64> {
    let bytes = std::fs::read(path).ok()?;
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    Some(hash)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use matchengine_options_ledger::pricing::OptionRight as PricingRight;
    use matchengine_options_ledger::pricing::PricingInput;

    pub(super) fn temp_file(name: &str, value: &Value) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "options-pricer-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
        path
    }

    pub(super) fn test_opt(contracts: PathBuf, quotes: PathBuf, price: &str) -> Opt {
        Opt {
            addr: "127.0.0.1:0".to_string(),
            ledger_addrs: Vec::new(),
            underlying_id: 1,
            underlying_price: Some(price.to_string()),
            underlying_file: None,
            underlying_urls: Vec::new(),
            min_underlying_sources: 1,
            underlying_quorum_bps: 50.0,
            underlying_max_age_ms: 5_000,
            underlying_max_move_bps: 0.0,
            risk_free_rate: 0.0,
            dividend_yield: 0.0,
            stress_spot: 0.20,
            stress_vol: 0.10,
            stress_time_ms: 86_400_000,
            risk_policy_file: None,
            contracts_file: contracts,
            quotes_file: Some(quotes),
            quotes_urls: Vec::new(),
            quote_max_age_ms: 5_000,
            refresh_ms: 1_000,
            checkpoint_refresh_ms: 2_000,
            risk_max_age_ms: 5_000,
            nats_url: None,
            nats_prefix: "options".to_string(),
            once: true,
        }
    }

    pub(super) fn contract_json(now: u64) -> Value {
        json!({
            "contract": 1,
            "symbol": "QQQ-261225-100-C",
            "underlying": 1,
            "strike": "100",
            "expiryTs": now + 30 * 86_400_000,
            "right": "call",
            "multiplier": "100"
        })
    }

    pub(super) fn quote_json(now: u64) -> Value {
        let expiry = now + 30 * 86_400_000;
        let model = PricingInput {
            spot: 100.0,
            strike: 100.0,
            rate: 0.0,
            dividend: 0.0,
            vol: 0.25,
            time_years: PricingInput::time_years(now, expiry),
            right: PricingRight::Call,
        };
        let premium = Fixed::from(model.price().unwrap().price);
        json!([{
            "contract": 1,
            "bid": premium,
            "ask": premium,
            "last": premium,
            "volume": "10",
            "openInterest": "100",
            "tsMs": now
        }])
    }

    pub(super) fn params() -> RiskParams {
        RiskParams {
            underlying_id: 1,
            rate: 0.0,
            dividend: 0.0,
            stress_spot: 0.20,
            stress_vol: 0.10,
            stress_time_ms: 86_400_000,
        }
    }

    #[test]
    fn contracts_filter_by_underlying_and_reject_duplicates() {
        let path = temp_file(
            "contracts.json",
            &json!([
                contract_json(now_ms()),
                {
                    "contract": 2,
                    "underlying": 9,
                    "strike": "100",
                    "expiryTs": now_ms() + 30 * 86_400_000,
                    "right": "put",
                    "multiplier": "100"
                }
            ]),
        );
        let contracts = load_contracts(&path, 1).unwrap();
        assert_eq!(1, contracts.len());
        assert_eq!(1, contracts[0].contract);

        let duplicate = temp_file(
            "duplicate.json",
            &json!([contract_json(now_ms()), contract_json(now_ms())]),
        );
        assert!(load_contracts(&duplicate, 1).is_err());
    }

    #[test]
    fn risk_policy_files_are_validated_against_the_underlying() {
        let policy = OptionRiskPolicy::default();
        let path = temp_file("policy.json", &serde_json::to_value(&policy).unwrap());
        let loaded = load_policy(&path, 1).unwrap();
        assert_eq!(policy.max_leverage_standard, loaded.max_leverage_standard);
        assert_eq!(
            policy.max_leverage_market_maker,
            loaded.max_leverage_market_maker
        );
        assert!(load_policy(&path, 2).is_err());
    }

    #[tokio::test]
    async fn builds_a_snapshot_and_checkpoint_from_files() {
        let now = now_ms();
        let contracts = temp_file("contracts.json", &json!([contract_json(now)]));
        let quotes = temp_file("quotes.json", &quote_json(now));
        let opt = test_opt(contracts, quotes, "100");
        let mut previous = None;
        let mut pending = None;
        let (risk_contracts, symbols) =
            load_contracts_with_symbols(&opt.contracts_file, 1).unwrap();
        let snapshot = build_snapshot(
            &opt,
            &params(),
            &risk_contracts,
            &symbols,
            None,
            &mut previous,
            &mut pending,
            now,
        )
        .await
        .expect("snapshot");
        assert_eq!(1, snapshot.evaluated.len());
        assert_eq!(1, snapshot.rows.len());
        assert!(
            (snapshot.evaluated[0].iv.to_f64() - 0.25).abs() < 1e-6,
            "IV round-trip: {}",
            snapshot.evaluated[0].iv
        );
        assert!(snapshot.evaluated[0].stress_im_per_contract > Fixed::ZERO);
        assert_eq!(
            Some("qqq-261225-100-c"),
            snapshot.mark_view.marks[0].symbol.as_deref()
        );
        let checkpoint = snapshot.checkpoint(&params(), 3).unwrap();
        assert_eq!(3, checkpoint.epoch);
        assert_eq!(1, checkpoint.marks.len());
    }

    #[tokio::test]
    async fn stale_quotes_are_skipped() {
        let now = now_ms();
        let contracts = temp_file("contracts.json", &json!([contract_json(now)]));
        let mut quotes = quote_json(now);
        quotes[0]["tsMs"] = json!(now.saturating_sub(60_000));
        let quotes = temp_file("quotes.json", &quotes);
        let mut opt = test_opt(contracts, quotes, "100");
        opt.quote_max_age_ms = 50;
        let mut previous = None;
        let mut pending = None;
        let error = build_snapshot(
            &opt,
            &params(),
            &load_contracts(&opt.contracts_file, 1).unwrap(),
            &BTreeMap::new(),
            None,
            &mut previous,
            &mut pending,
            now,
        )
        .await
        .expect_err("stale quote must not produce a mark");
        assert!(error.contains("no evaluated contracts"), "{error}");
    }

    #[tokio::test]
    async fn http_sources_apply_quorum_outlier_and_staleness_guards() {
        use axum::routing::get;

        let now = now_ms();
        // Three fresh sources: the third is more than 50 bps away from the
        // median and must be dropped, leaving the 100/100.2 quorum at 100.1.
        let fresh = move || async move { Json(json!({ "price": "100", "tsMs": now })) };
        let close = move || async move { Json(json!({ "price": "100.2", "tsMs": now })) };
        let outlier = move || async move { Json(json!({ "price": "130", "tsMs": now })) };
        let app = Router::new()
            .route("/fresh", get(fresh))
            .route("/close", get(close))
            .route("/outlier", get(outlier));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let contracts = temp_file("contracts.json", &json!([contract_json(now)]));
        let quotes = temp_file("quotes.json", &quote_json(now));
        let mut opt = test_opt(contracts, quotes, "100");
        opt.underlying_price = None;
        opt.min_underlying_sources = 2;
        opt.underlying_quorum_bps = 50.0;
        opt.underlying_urls = vec![
            format!("http://{addr}/fresh"),
            format!("http://{addr}/close"),
            format!("http://{addr}/outlier"),
        ];
        let mut previous = None;
        let mut pending = None;
        let source = fetch_underlying(&opt, None, &mut previous, &mut pending, now)
            .await
            .expect("three fresh sources");
        assert!((source.price.to_f64() - 100.1).abs() < 1e-9, "{source:?}");
    }

    #[tokio::test]
    async fn http_sources_reject_stale_and_missing_quorum() {
        use axum::routing::get;

        let now = now_ms();
        let stale = now.saturating_sub(60_000);
        let fresh = move || async move { Json(json!({ "price": "100", "tsMs": now })) };
        let old = move || async move { Json(json!({ "price": "100", "tsMs": stale })) };
        let app = Router::new()
            .route("/fresh", get(fresh))
            .route("/stale", get(old));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let contracts = temp_file("contracts.json", &json!([contract_json(now)]));
        let quotes = temp_file("quotes.json", &quote_json(now));
        let mut opt = test_opt(contracts, quotes, "100");
        opt.underlying_price = None;
        opt.underlying_max_age_ms = 5_000;
        opt.min_underlying_sources = 2;
        opt.underlying_urls = vec![
            format!("http://{addr}/fresh"),
            format!("http://{addr}/stale"),
        ];
        let mut previous = None;
        let mut pending = None;
        let error = fetch_underlying(&opt, None, &mut previous, &mut pending, now)
            .await
            .expect_err("one of two sources is stale");
        assert!(error.contains("too_few_sources"), "{error}");

        opt.underlying_urls = vec![format!("http://{addr}/stale")];
        let error = fetch_underlying(&opt, None, &mut previous, &mut pending, now)
            .await
            .expect_err("every source is stale");
        assert!(error.contains("stale_underlying"), "{error}");
    }

    struct FakeCheckpointLedger {
        failures: usize,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[tonic::async_trait]
    impl matchengine_options_ledger::api::pb::ledger_api_server::LedgerApi for FakeCheckpointLedger {
        type StreamUserEventsStream = std::pin::Pin<
            Box<
                dyn futures::Stream<
                        Item = Result<
                            matchengine_options_ledger::api::pb::UserEventBatch,
                            tonic::Status,
                        >,
                    > + Send,
            >,
        >;

        async fn submit(
            &self,
            request: tonic::Request<matchengine_options_ledger::api::pb::SubmitRequest>,
        ) -> Result<
            tonic::Response<matchengine_options_ledger::api::pb::SubmitResponse>,
            tonic::Status,
        > {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            if call < self.failures {
                return Err(tonic::Status::internal("ledger unavailable"));
            }
            let command =
                matchengine_options_ledger::wire::decode_command(&request.into_inner().command)
                    .map_err(|error| tonic::Status::invalid_argument(error.to_string()))?;
            let OptionCommand::SetRiskCheckpoint { checkpoint } = command else {
                return Err(tonic::Status::invalid_argument(
                    "expected SetRiskCheckpoint",
                ));
            };
            let response = matchengine_options_ledger::types::OptionResponse {
                seq: call as u64 + 1,
                outcome: OptionOutcome::RiskCheckpoint {
                    underlying: checkpoint.underlying_id,
                    epoch: checkpoint.epoch,
                    contracts: checkpoint.marks.len() as u32,
                },
                records: Vec::new(),
                batch: Vec::new(),
            };
            let mut buffer = Vec::new();
            matchengine_options_ledger::wire::encode_response(&response, &mut buffer)
                .map_err(|error| tonic::Status::internal(error.to_string()))?;
            Ok(tonic::Response::new(
                matchengine_options_ledger::api::pb::SubmitResponse { response: buffer },
            ))
        }

        async fn submit_batch(
            &self,
            _: tonic::Request<matchengine_options_ledger::api::pb::SubmitBatchRequest>,
        ) -> Result<
            tonic::Response<matchengine_options_ledger::api::pb::SubmitBatchResponse>,
            tonic::Status,
        > {
            Err(tonic::Status::unimplemented("test ledger"))
        }

        async fn get_account(
            &self,
            _: tonic::Request<matchengine_options_ledger::api::pb::AccountRequest>,
        ) -> Result<
            tonic::Response<matchengine_options_ledger::api::pb::AccountResponse>,
            tonic::Status,
        > {
            Err(tonic::Status::unimplemented("test ledger"))
        }

        async fn get_user_state(
            &self,
            _: tonic::Request<matchengine_options_ledger::api::pb::UserStateRequest>,
        ) -> Result<
            tonic::Response<matchengine_options_ledger::api::pb::UserStateResponse>,
            tonic::Status,
        > {
            Err(tonic::Status::unimplemented("test ledger"))
        }

        async fn get_user_overview(
            &self,
            _: tonic::Request<matchengine_options_ledger::api::pb::UserOverviewRequest>,
        ) -> Result<
            tonic::Response<matchengine_options_ledger::api::pb::UserOverviewResponse>,
            tonic::Status,
        > {
            Err(tonic::Status::unimplemented("test ledger"))
        }

        async fn stream_user_events(
            &self,
            _: tonic::Request<matchengine_options_ledger::api::pb::StreamUserEventsRequest>,
        ) -> Result<
            tonic::Response<<Self as matchengine_options_ledger::api::pb::ledger_api_server::LedgerApi>::StreamUserEventsStream>,
            tonic::Status,
        >{
            Err(tonic::Status::unimplemented("test ledger"))
        }

        async fn get_order(
            &self,
            _: tonic::Request<matchengine_options_ledger::api::pb::OrderRequest>,
        ) -> Result<
            tonic::Response<matchengine_options_ledger::api::pb::OrderResponse>,
            tonic::Status,
        > {
            Err(tonic::Status::unimplemented("test ledger"))
        }

        async fn get_orders(
            &self,
            _: tonic::Request<matchengine_options_ledger::api::pb::OrdersRequest>,
        ) -> Result<
            tonic::Response<matchengine_options_ledger::api::pb::OrdersResponse>,
            tonic::Status,
        > {
            Err(tonic::Status::unimplemented("test ledger"))
        }

        async fn get_order_by_sequence(
            &self,
            _: tonic::Request<matchengine_options_ledger::api::pb::SequenceRequest>,
        ) -> Result<
            tonic::Response<matchengine_options_ledger::api::pb::OrderResponse>,
            tonic::Status,
        > {
            Err(tonic::Status::unimplemented("test ledger"))
        }

        async fn get_cursor(
            &self,
            _: tonic::Request<matchengine_options_ledger::api::pb::CursorRequest>,
        ) -> Result<
            tonic::Response<matchengine_options_ledger::api::pb::CursorResponse>,
            tonic::Status,
        > {
            Err(tonic::Status::unimplemented("test ledger"))
        }

        async fn read(
            &self,
            _: tonic::Request<matchengine_options_ledger::api::pb::ReadRequest>,
        ) -> Result<tonic::Response<matchengine_options_ledger::api::pb::ReadResponse>, tonic::Status>
        {
            Err(tonic::Status::unimplemented("test ledger"))
        }

        async fn pending_outbox(
            &self,
            _: tonic::Request<matchengine_options_ledger::api::pb::OutboxRequest>,
        ) -> Result<
            tonic::Response<matchengine_options_ledger::api::pb::OutboxResponse>,
            tonic::Status,
        > {
            Err(tonic::Status::unimplemented("test ledger"))
        }

        async fn await_pending(
            &self,
            _: tonic::Request<matchengine_options_ledger::api::pb::AwaitPendingRequest>,
        ) -> Result<
            tonic::Response<matchengine_options_ledger::api::pb::OutboxResponse>,
            tonic::Status,
        > {
            Err(tonic::Status::unimplemented("test ledger"))
        }

        async fn claim_outbox(
            &self,
            _: tonic::Request<matchengine_options_ledger::api::pb::OutboxClaimRequest>,
        ) -> Result<
            tonic::Response<matchengine_options_ledger::api::pb::OutboxResponse>,
            tonic::Status,
        > {
            Err(tonic::Status::unimplemented("test ledger"))
        }

        async fn init(
            &self,
            _: tonic::Request<matchengine_options_ledger::api::pb::InitRequest>,
        ) -> Result<tonic::Response<matchengine_options_ledger::api::pb::AdminReply>, tonic::Status>
        {
            Err(tonic::Status::unimplemented("test ledger"))
        }

        async fn add_learner(
            &self,
            _: tonic::Request<matchengine_options_ledger::api::pb::AddLearnerRequest>,
        ) -> Result<tonic::Response<matchengine_options_ledger::api::pb::AdminReply>, tonic::Status>
        {
            Err(tonic::Status::unimplemented("test ledger"))
        }

        async fn change_membership(
            &self,
            _: tonic::Request<matchengine_options_ledger::api::pb::ChangeMembershipRequest>,
        ) -> Result<tonic::Response<matchengine_options_ledger::api::pb::AdminReply>, tonic::Status>
        {
            Err(tonic::Status::unimplemented("test ledger"))
        }

        async fn transfer_leader(
            &self,
            _: tonic::Request<matchengine_options_ledger::api::pb::TransferLeaderRequest>,
        ) -> Result<tonic::Response<matchengine_options_ledger::api::pb::AdminReply>, tonic::Status>
        {
            Err(tonic::Status::unimplemented("test ledger"))
        }
    }

    async fn spawn_fake_checkpoint_ledger(
        failures: usize,
    ) -> (std::net::SocketAddr, Arc<std::sync::atomic::AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let service = FakeCheckpointLedger {
            failures,
            calls: calls.clone(),
        };
        tokio::spawn(async move {
            let _ = tonic::transport::Server::builder()
                .add_service(
                    matchengine_options_ledger::api::pb::ledger_api_server::LedgerApiServer::new(
                        service,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
                .await;
        });
        (addr, calls)
    }

    async fn spawn_fake_nats() -> (String, Arc<tokio::sync::Mutex<Vec<(String, Vec<u8>)>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let messages = Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let received = messages.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let received = received.clone();
                tokio::spawn(async move {
                    use tokio::io::AsyncBufReadExt;
                    use tokio::io::AsyncReadExt;
                    use tokio::io::AsyncWriteExt;
                    let (reader, mut writer) = stream.into_split();
                    let mut reader = tokio::io::BufReader::new(reader);
                    let _ = writer
                        .write_all(
                            b"INFO {\"server_id\":\"test\",\"version\":\"2.10.0\",\"proto\":1,\"host\":\"127.0.0.1\",\"port\":4222,\"max_payload\":1048576}\r\n",
                        )
                        .await;
                    let mut line = String::new();
                    loop {
                        line.clear();
                        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        let trimmed = line.trim_end_matches(['\r', '\n']);
                        if let Some(rest) = trimmed.strip_prefix("PUB ") {
                            let parts: Vec<&str> = rest.split_whitespace().collect();
                            let Some(subject) = parts.first() else {
                                return;
                            };
                            let Some(size) = parts.last().and_then(|size| size.parse().ok()) else {
                                return;
                            };
                            let mut payload = vec![0u8; size];
                            if reader.read_exact(&mut payload).await.is_err() {
                                return;
                            }
                            let mut crlf = [0u8; 2];
                            let _ = reader.read_exact(&mut crlf).await;
                            received.lock().await.push((subject.to_string(), payload));
                        } else if trimmed.starts_with("PING") {
                            let _ = writer.write_all(b"PONG\r\n").await;
                        }
                    }
                });
            }
        });
        (format!("nats://{addr}"), messages)
    }

    #[tokio::test]
    async fn publishes_the_latest_mark_view_over_nats() {
        let now = now_ms();
        let contracts = temp_file("contracts.json", &json!([contract_json(now)]));
        let quotes = temp_file("quotes.json", &quote_json(now));
        let mut opt = test_opt(contracts.clone(), quotes, "100");
        opt.refresh_ms = 100;
        opt.nats_prefix = "options.test".to_string();
        let (nats_url, messages) = spawn_fake_nats().await;
        opt.nats_url = Some(nats_url);
        let metrics = Arc::new(Metrics::default());
        let latest = Arc::new(RwLock::new(None));
        let (stop_tx, stop_rx) = watch::channel(false);
        let task = tokio::spawn(run_loop(
            opt,
            params(),
            load_contracts(&contracts, 1).unwrap(),
            BTreeMap::new(),
            None,
            latest,
            Arc::new(AtomicU64::new(1)),
            metrics,
            stop_rx,
        ));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if messages
                .lock()
                .await
                .iter()
                .any(|(subject, _)| subject == "options.test.mark.1")
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "pricer did not publish its mark view"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let (_, payload) = messages
            .lock()
            .await
            .iter()
            .find(|(subject, _)| subject == "options.test.mark.1")
            .cloned()
            .unwrap();
        let view: Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(view["underlying"], 1);
        assert_eq!(view["underlyingPrice"], "100");
        assert_eq!(view["healthy"], true);
        assert!(
            view["marks"]
                .as_array()
                .is_some_and(|rows| !rows.is_empty())
        );
        let _ = stop_tx.send(true);
        task.await.unwrap();
    }

    #[tokio::test]
    async fn checkpoint_submission_retries_after_a_ledger_outage() {
        let now = now_ms();
        let contracts = temp_file("contracts.json", &json!([contract_json(now)]));
        let quotes = temp_file("quotes.json", &quote_json(now));
        let mut opt = test_opt(contracts.clone(), quotes, "100");
        opt.refresh_ms = 100;
        opt.checkpoint_refresh_ms = 100;
        opt.risk_max_age_ms = 10_000;
        let (addr, calls) = spawn_fake_checkpoint_ledger(2).await;
        let client = OptionLedgerClient::connect_lazy_uris(&[addr.to_string()]).unwrap();
        let epoch = Arc::new(AtomicU64::new(1));
        let metrics = Arc::new(Metrics::default());
        let latest = Arc::new(RwLock::new(None));
        let (stop_tx, stop_rx) = watch::channel(false);
        let task = tokio::spawn(run_loop(
            opt.clone(),
            params(),
            load_contracts(&opt.contracts_file, 1).unwrap(),
            BTreeMap::new(),
            Some(client),
            latest.clone(),
            epoch.clone(),
            metrics.clone(),
            stop_rx,
        ));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while metrics.checkpoints.load(Ordering::Acquire) == 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "checkpoint was not retried after the outage"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(metrics.checkpoint_errors.load(Ordering::Acquire) >= 2);
        assert!(calls.load(Ordering::Acquire) >= 3);
        assert_eq!(epoch.load(Ordering::Acquire), 2);
        let snapshot = latest.read().await.clone().expect("snapshot");
        assert!(snapshot.healthy);
        let _ = stop_tx.send(true);
        task.await.unwrap();
    }

    #[tokio::test]
    async fn the_move_guard_requires_a_confirmed_second_quote() {
        let contracts = temp_file("contracts.json", &json!([contract_json(now_ms())]));
        let quotes = temp_file("quotes.json", &quote_json(now_ms()));
        let mut opt = test_opt(contracts, quotes, "120");
        opt.underlying_max_move_bps = 100.0;
        let mut previous = Some(100.0);
        let mut pending = None;
        let error = fetch_underlying(&opt, None, &mut previous, &mut pending, now_ms())
            .await
            .expect_err("first jump must be rejected");
        assert!(error.contains("move guard"), "{error}");
        assert_eq!(Some(120.0), pending);
        let accepted = fetch_underlying(&opt, None, &mut previous, &mut pending, now_ms())
            .await
            .expect("confirmed jump");
        assert_eq!(120.0, accepted.price.to_f64());
        assert_eq!(Some(120.0), previous);
        assert_eq!(None, pending);
    }
}

#[cfg(test)]
mod http_tests {
    use super::tests::*;
    use super::*;

    #[tokio::test]
    async fn http_chain_and_mark_serve_the_latest_snapshot() {
        let now = now_ms();
        let contracts = temp_file("contracts.json", &json!([contract_json(now)]));
        let quotes = temp_file("quotes.json", &quote_json(now));
        let opt = test_opt(contracts, quotes, "100");
        let mut previous = None;
        let mut pending = None;
        let snapshot = build_snapshot(
            &opt,
            &params(),
            &load_contracts(&opt.contracts_file, 1).unwrap(),
            &BTreeMap::new(),
            None,
            &mut previous,
            &mut pending,
            now,
        )
        .await
        .expect("snapshot");
        let state = HttpState {
            latest: Arc::new(RwLock::new(Some(snapshot))),
            ledger_epoch: Arc::new(AtomicU64::new(1)),
            metrics: Arc::new(Metrics::default()),
        };
        let app = Router::new()
            .route("/v1/chain", get(chain_handler))
            .route("/v1/mark/{underlying}", get(mark_handler))
            .route("/v1/surface", get(surface_handler))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let chain: Value = reqwest::get(format!("http://{addr}/v1/chain?limit=1"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(1, chain["chain"]["total"]);
        assert_eq!(1, chain["chain"]["contracts"].as_array().unwrap().len());
        assert_eq!(1, chain["chain"]["limit"]);
        assert!(chain["chain"]["contracts"][0]["bidIv"].is_string());
        let mark: Value = reqwest::get(format!("http://{addr}/v1/mark/1"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!("100", mark["underlyingPrice"]);
        assert!(mark["marks"][0]["delta"].is_string());
        assert!(mark["marks"][0]["iv"].is_string());
        let surface: Value = reqwest::get(format!("http://{addr}/v1/surface"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(1, surface["surfaces"].as_array().unwrap().len());

        let puts: Value = reqwest::get(format!("http://{addr}/v1/chain?right=put"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(0, puts["chain"]["total"]);
        let invalid = reqwest::get(format!("http://{addr}/v1/chain?right=both"))
            .await
            .unwrap();
        assert_eq!(StatusCode::BAD_REQUEST, invalid.status());
        let offset: Value = reqwest::get(format!("http://{addr}/v1/chain?offset=5"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(offset["chain"]["contracts"].as_array().unwrap().is_empty());
    }

    #[test]
    fn contract_file_hash_detects_a_rewrite() {
        let first = temp_file("hash.json", &json!([contract_json(now_ms())]));
        let before = file_hash(&first).unwrap();
        std::fs::write(&first, b"[]").unwrap();
        let after = file_hash(&first).unwrap();
        assert_ne!(before, after);
    }
}
