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
use matchengine_service::FailureLog;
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

    /// Per-attempt timeout for HTTP underlying/quote source requests, in ms.
    #[clap(long, default_value_t = 3_000)]
    source_timeout_ms: u64,

    /// Additional attempts per HTTP source after a transient failure (0 = one attempt).
    #[clap(long, default_value_t = 1)]
    source_retries: usize,

    /// Delay between bounded source retries, in ms.
    #[clap(long, default_value_t = 150)]
    source_retry_delay_ms: u64,

    /// Keep serving the last-good cached snapshot as degraded (and keep `/ready`
    /// green) for this long after a source failure; 0 disables the degraded grace.
    #[clap(long, default_value_t = 300_000)]
    degraded_max_age_ms: u64,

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
    /// True while serving a last-good cached snapshot after a source failure.
    degraded: bool,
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
    /// Timestamp of the last successful underlying evaluation.
    ts_ms: u64,
    /// Timestamp of the most recent refresh attempt (success or failure).
    last_attempt_ms: u64,
    healthy: bool,
    source_error: Option<String>,
    evaluated: Vec<EvaluatedOption>,
    rows: Vec<ChainRow>,
    mark_view: MarkView,
}

impl Snapshot {
    /// Marks the retained last-good snapshot degraded after a failed refresh.
    fn mark_degraded(&mut self, error: String, now_ms: u64) {
        self.healthy = false;
        self.source_error = Some(error.clone());
        self.last_attempt_ms = now_ms;
        self.mark_view.healthy = false;
        self.mark_view.degraded = true;
        self.mark_view.source_error = Some(error);
    }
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
    source_recoveries: AtomicU64,
    contract_reloads: AtomicU64,
    contract_reload_errors: AtomicU64,
    last_checkpoint_ms: AtomicU64,
    last_attempt_ms: AtomicU64,
    last_success_ms: AtomicU64,
    /// Most recent source/refresh error, retained even before the first snapshot.
    last_error: std::sync::Mutex<Option<String>>,
    nats_connected: std::sync::atomic::AtomicBool,
}

#[derive(Clone)]
struct HttpState {
    latest: Arc<RwLock<Option<Snapshot>>>,
    ledger_epoch: Arc<AtomicU64>,
    metrics: Arc<Metrics>,
    degraded_max_age_ms: u64,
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
        Some(connect_ledger(&opt.ledger_addrs)?)
    };
    let policy = match &opt.risk_policy_file {
        Some(path) => Some(load_policy(path, opt.underlying_id)?),
        None => None,
    };
    let metrics = Arc::new(Metrics::default());
    let epoch = Arc::new(AtomicU64::new(1));
    let latest = Arc::new(RwLock::new(None::<Snapshot>));
    let http = HttpState {
        latest: latest.clone(),
        ledger_epoch: epoch.clone(),
        metrics: metrics.clone(),
        degraded_max_age_ms: opt.degraded_max_age_ms,
    };
    if opt.once {
        if let Some(client) = &ledger {
            verify_contracts(client, &contracts, opt.underlying_id)
                .await
                .map_err(|error| format!("verify ledger contracts: {error}"))?;
            epoch.store(ledger_epoch(client, &contracts).await, Ordering::Release);
        }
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
        policy,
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
    parse_contracts_bytes(&bytes, &path.display().to_string(), underlying)
}

fn parse_contracts_bytes(
    bytes: &[u8],
    label: &str,
    underlying: u32,
) -> Result<(Vec<RiskContract>, BTreeMap<u32, String>), String> {
    let files: Vec<ContractFile> =
        serde_json::from_slice(bytes).map_err(|error| format!("{label}: {error}"))?;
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

/// Builds a lazy ledger client. Contract verification, epoch discovery and
/// policy publication retry inside the run loop so a rolling/unavailable
/// ledger never prevents the pricer from starting or serving cached marks.
fn connect_ledger(addrs: &[String]) -> Result<OptionLedgerClient, Box<dyn std::error::Error>> {
    OptionLedgerClient::connect_lazy_uris(addrs)
        .map_err(|error| format!("connect options ledger: {error}").into())
}

async fn verify_contracts(
    client: &OptionLedgerClient,
    contracts: &[RiskContract],
    underlying: u32,
) -> Result<(), String> {
    let specs = client
        .contracts()
        .await
        .map_err(|error| format!("read ledger contracts: {error}"))?;
    let by_id: BTreeMap<u32, &matchengine_options_ledger::types::OptionContractSpec> =
        specs.iter().map(|spec| (spec.contract_id, spec)).collect();
    for contract in contracts {
        let spec = by_id
            .get(&contract.contract)
            .copied()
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
    let wanted: BTreeSet<u32> = contracts.iter().map(|contract| contract.contract).collect();
    let max = match client.contract_risks().await {
        Ok(views) => views
            .iter()
            .filter(|view| wanted.contains(&view.contract))
            .map(|view| view.risk_epoch)
            .max()
            .unwrap_or(0),
        Err(_) => 0,
    };
    max.saturating_add(1).max(1)
}

#[allow(clippy::too_many_arguments)]
async fn run_loop(
    opt: Opt,
    params: RiskParams,
    mut contracts: Vec<RiskContract>,
    mut symbols: BTreeMap<u32, String>,
    ledger: Option<OptionLedgerClient>,
    policy: Option<OptionRiskPolicy>,
    latest: Arc<RwLock<Option<Snapshot>>>,
    epoch: Arc<AtomicU64>,
    metrics: Arc<Metrics>,
    mut stop: watch::Receiver<bool>,
) {
    const CONTRACT_RETRY_INITIAL: Duration = Duration::from_millis(500);
    const CONTRACT_RETRY_MAX: Duration = Duration::from_secs(10);
    const SOURCE_WARN_INTERVAL_MS: u64 = 30_000;
    let client = http_client(&opt);
    let mut previous_price: Option<f64> = None;
    let mut pending_move: Option<f64> = None;
    let mut last_checkpoint: Option<tokio::time::Instant> = None;
    let mut ledger_ready = ledger.is_none();
    let mut next_ledger_attempt = tokio::time::Instant::now();
    let mut ledger_backoff = Duration::from_millis(500);
    let mut policy_published = policy.is_none();
    let mut next_policy_attempt = tokio::time::Instant::now();
    let mut policy_backoff = Duration::from_millis(500);
    let mut last_hash: Option<u64> = None;
    // Start unknown so the first tick compares the file bytes against the
    // contract set loaded by `main` without re-verifying an unchanged file.
    let mut contracts_hash: Option<u64> = None;
    let mut next_contract_attempt = tokio::time::Instant::now();
    let mut contract_retry_backoff = CONTRACT_RETRY_INITIAL;
    let mut last_contract_error: Option<String> = None;
    let mut nats: Option<async_nats::Client> = None;
    let mut next_nats_attempt = tokio::time::Instant::now();
    let mut nats_backoff = Duration::from_secs(1);
    let mut last_source_warn_at = 0u64;
    let mut last_source_warn_error: Option<String> = None;
    let mut suppressed_source_warns = 0u64;
    let mut checkpoint_failures = FailureLog::new(Duration::from_secs(30));
    let refresh = Duration::from_millis(opt.refresh_ms.max(100));
    let mut tick = tokio::time::interval(refresh);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.tick().await;
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            _ = tick.tick() => {
                metrics.refreshes.fetch_add(1, Ordering::Relaxed);
                let now_instant = tokio::time::Instant::now();
                if now_instant >= next_contract_attempt {
                    match std::fs::read(&opt.contracts_file) {
                        Ok(bytes) => {
                            let hash = hash_bytes(&bytes);
                            if contracts_hash == Some(hash) {
                                next_contract_attempt = now_instant;
                            } else {
                                let parsed = parse_contracts_bytes(
                                    &bytes,
                                    &opt.contracts_file.to_string_lossy(),
                                    opt.underlying_id,
                                );
                                match parsed {
                                    Ok((next, next_symbols)) if !next.is_empty() => {
                                        if next == contracts && next_symbols == symbols {
                                            // Same terms with a new hash (whitespace
                                            // or rewritten ConfigMap): dedupe the
                                            // reload and do not re-verify.
                                            contracts_hash = Some(hash);
                                            next_contract_attempt = now_instant;
                                            contract_retry_backoff = CONTRACT_RETRY_INITIAL;
                                            last_contract_error = None;
                                        } else {
                                            let verified = match &ledger {
                                                Some(client) => {
                                                    verify_contracts(client, &next, opt.underlying_id).await
                                                }
                                                None => Ok(()),
                                            };
                                            match verified {
                                                Ok(()) => {
                                                    contracts = next;
                                                    symbols = next_symbols;
                                                    contracts_hash = Some(hash);
                                                    last_hash = None;
                                                    next_contract_attempt = now_instant;
                                                    contract_retry_backoff = CONTRACT_RETRY_INITIAL;
                                                    last_contract_error = None;
                                                    metrics
                                                        .contract_reloads
                                                        .fetch_add(1, Ordering::Relaxed);
                                                    tracing::info!(
                                                        count = contracts.len(),
                                                        "contract terms reloaded"
                                                    );
                                                }
                                                Err(error) => {
                                                    metrics
                                                        .contract_reload_errors
                                                        .fetch_add(1, Ordering::Relaxed);
                                                    if last_contract_error.as_deref()
                                                        != Some(error.as_str())
                                                    {
                                                        tracing::warn!(
                                                            %error,
                                                            "contract reload rejected; retrying with backoff"
                                                        );
                                                        last_contract_error = Some(error);
                                                    } else {
                                                        tracing::debug!(
                                                            %error,
                                                            "contract reload still rejected"
                                                        );
                                                    }
                                                    next_contract_attempt =
                                                        now_instant + contract_retry_backoff;
                                                    contract_retry_backoff = (contract_retry_backoff * 2)
                                                        .min(CONTRACT_RETRY_MAX);
                                                }
                                            }
                                        }
                                    }
                                    Ok((_, _)) => {
                                        metrics
                                            .contract_reload_errors
                                            .fetch_add(1, Ordering::Relaxed);
                                        if last_contract_error.as_deref()
                                            != Some("contract reload produced no contracts")
                                        {
                                            tracing::warn!(
                                                "contract reload produced no contracts; retrying with backoff"
                                            );
                                            last_contract_error =
                                                Some("contract reload produced no contracts".to_string());
                                        }
                                        next_contract_attempt =
                                            now_instant + contract_retry_backoff;
                                        contract_retry_backoff = (contract_retry_backoff * 2)
                                            .min(CONTRACT_RETRY_MAX);
                                    }
                                    Err(error) => {
                                        metrics
                                            .contract_reload_errors
                                            .fetch_add(1, Ordering::Relaxed);
                                        if last_contract_error.as_deref()
                                            != Some(error.as_str())
                                        {
                                            tracing::warn!(
                                                %error,
                                                "contract reload failed; retrying with backoff"
                                            );
                                            last_contract_error = Some(error);
                                        } else {
                                            tracing::debug!(
                                                %error,
                                                "contract reload still failing"
                                            );
                                        }
                                        next_contract_attempt =
                                            now_instant + contract_retry_backoff;
                                        contract_retry_backoff = (contract_retry_backoff * 2)
                                            .min(CONTRACT_RETRY_MAX);
                                    }
                                }
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => {
                            // Keep the already verified contracts; retry with
                            // bounded backoff instead of hammering the mount.
                            if last_contract_error.as_deref() != Some(error.to_string().as_str()) {
                                tracing::warn!(
                                    path = %opt.contracts_file.display(),
                                    %error,
                                    "cannot read contracts file; keeping current terms"
                                );
                                last_contract_error = Some(error.to_string());
                            }
                            next_contract_attempt =
                                now_instant + contract_retry_backoff;
                            contract_retry_backoff =
                                (contract_retry_backoff * 2).min(CONTRACT_RETRY_MAX);
                        }
                    }
                }
                if let Some(client) = &ledger {
                    if !ledger_ready && now_instant >= next_ledger_attempt {
                        let result = tokio::time::timeout(
                            Duration::from_secs(3),
                            verify_contracts(client, &contracts, opt.underlying_id),
                        )
                        .await;
                        match result {
                            Ok(Ok(())) => {
                                ledger_ready = true;
                                ledger_backoff = Duration::from_millis(500);
                                if let Ok(next_epoch) = tokio::time::timeout(
                                    Duration::from_secs(3),
                                    ledger_epoch(client, &contracts),
                                )
                                .await
                                {
                                    epoch.store(next_epoch, Ordering::Release);
                                }
                                tracing::info!(
                                    contracts = contracts.len(),
                                    "options ledger contracts verified"
                                );
                            }
                            Ok(Err(error)) => {
                                tracing::warn!(
                                    %error,
                                    "options ledger contracts not ready; retrying with backoff"
                                );
                                next_ledger_attempt = now_instant + ledger_backoff;
                                ledger_backoff = (ledger_backoff * 2)
                                    .min(Duration::from_secs(10));
                            }
                            Err(_) => {
                                tracing::warn!(
                                    "options ledger contract verification timed out; retrying with backoff"
                                );
                                next_ledger_attempt = now_instant + ledger_backoff;
                                ledger_backoff = (ledger_backoff * 2)
                                    .min(Duration::from_secs(10));
                            }
                        }
                    }
                    if ledger_ready
                        && !policy_published
                        && let Some(policy) = &policy
                        && now_instant >= next_policy_attempt
                    {
                        let result = tokio::time::timeout(
                            Duration::from_secs(3),
                            publish_policy(client, policy),
                        )
                        .await;
                        match result {
                            Ok(Ok(())) => {
                                policy_published = true;
                                policy_backoff = Duration::from_millis(500);
                                tracing::info!("risk policy published");
                            }
                            Ok(Err(error)) => {
                                tracing::warn!(
                                    %error,
                                    "risk policy publish failed; retrying with backoff"
                                );
                                next_policy_attempt = now_instant + policy_backoff;
                                policy_backoff = (policy_backoff * 2)
                                    .min(Duration::from_secs(10));
                            }
                            Err(_) => {
                                tracing::warn!(
                                    "risk policy publish timed out; retrying with backoff"
                                );
                                next_policy_attempt = now_instant + policy_backoff;
                                policy_backoff = (policy_backoff * 2)
                                    .min(Duration::from_secs(10));
                            }
                        }
                    }
                }
                if nats.is_none()
                    && let Some(url) = opt.nats_url.as_deref()
                    && now_instant >= next_nats_attempt
                {
                    match async_nats::connect(url).await {
                        Ok(client) => {
                            tracing::info!(%url, "NATS connected");
                            metrics.nats_connected.store(true, Ordering::Release);
                            nats_backoff = Duration::from_secs(1);
                            nats = Some(client);
                        }
                        Err(error) => {
                            tracing::warn!(%url, %error, "NATS connect failed; retrying");
                            metrics.nats_connected.store(false, Ordering::Release);
                            next_nats_attempt = now_instant + nats_backoff;
                            nats_backoff = (nats_backoff * 2).min(Duration::from_secs(30));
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
                        metrics.last_attempt_ms.store(now, Ordering::Relaxed);
                        *metrics.last_error.lock().unwrap_or_else(|p| p.into_inner()) =
                            Some(error.clone());
                        let should_warn = last_source_warn_error.as_deref()
                            != Some(error.as_str())
                            || now.saturating_sub(last_source_warn_at)
                                >= SOURCE_WARN_INTERVAL_MS;
                        if should_warn {
                            tracing::warn!(
                                %error,
                                suppressed = suppressed_source_warns,
                                "snapshot refresh failed; serving last-good cache degraded"
                            );
                            last_source_warn_error = Some(error.clone());
                            last_source_warn_at = now;
                            suppressed_source_warns = 0;
                        } else {
                            suppressed_source_warns = suppressed_source_warns.saturating_add(1);
                            tracing::debug!(%error, "snapshot refresh failed (throttled)");
                        }
                        {
                            let mut guard = latest.write().await;
                            if let Some(existing) = guard.as_mut() {
                                existing.mark_degraded(error, now);
                            }
                        }
                        continue;
                    }
                };
                let recovered = {
                    let guard = latest.read().await;
                    guard.as_ref().is_some_and(|existing| !existing.healthy)
                };
                if recovered {
                    metrics.source_recoveries.fetch_add(1, Ordering::Relaxed);
                }
                snapshot.epoch = epoch.load(Ordering::Acquire);
                snapshot.mark_view.epoch = snapshot.epoch;
                snapshot.last_attempt_ms = now;
                snapshot.healthy = true;
                snapshot.mark_view.healthy = true;
                snapshot.mark_view.degraded = false;
                snapshot.mark_view.source_error = snapshot.source_error.clone();
                metrics.last_attempt_ms.store(now, Ordering::Relaxed);
                metrics.last_success_ms.store(now, Ordering::Relaxed);
                *metrics.last_error.lock().unwrap_or_else(|p| p.into_inner()) = None;
                metrics
                    .quoted_contracts
                    .store(snapshot.evaluated.len() as u64, Ordering::Relaxed);
                metrics
                    .evaluated_contracts
                    .store(snapshot.evaluated.len() as u64, Ordering::Relaxed);
                if let Some(client) = &ledger
                    && ledger_ready
                    && policy_published
                {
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
                                        if let Some(recovered) = checkpoint_failures.succeed() {
                                            tracing::info!(
                                                attempts = recovered.attempts,
                                                elapsed_ms = recovered.elapsed_ms,
                                                suppressed = recovered.suppressed,
                                                "risk checkpoint submit recovered"
                                            );
                                        }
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
                                    if let Some(notice) = checkpoint_failures.fail() {
                                        tracing::warn!(
                                            %error,
                                            attempts = notice.attempts,
                                            elapsed_ms = notice.elapsed_ms,
                                            suppressed = notice.suppressed,
                                            "risk checkpoint submit failed; retrying"
                                        );
                                    }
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
                        metrics.nats_connected.store(false, Ordering::Release);
                        nats = None;
                        next_nats_attempt = tokio::time::Instant::now() + Duration::from_secs(1);
                        nats_backoff = Duration::from_secs(2);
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
    // Expired/settled contracts remain in the catalog and contracts file until
    // retention removes them; they have no live marks to evaluate. Keep the
    // underlying index/feed fresh, but publish a healthy empty chain once no
    // contract is live instead of reporting invalid_contract on every tick.
    let live_contracts: Vec<&RiskContract> = contracts
        .iter()
        .filter(|contract| contract.expiry_ts > now)
        .collect();
    if live_contracts.is_empty() {
        let underlying =
            match fetch_underlying(opt, client, previous_price, pending_move, now).await {
                Ok(underlying) => underlying,
                Err(error) => match *previous_price {
                    Some(price) if price.is_finite() && price > 0.0 => UnderlyingResult {
                        price: Fixed::from(price),
                        ts_ms: now,
                    },
                    _ => return Err(error),
                },
            };
        return Ok(empty_snapshot(params, &underlying, now));
    }
    let underlying = fetch_underlying(opt, client, previous_price, pending_move, now).await?;
    let quotes = fetch_quotes(opt, client, now).await?;
    let quote_by_contract: BTreeMap<u32, OptionQuote> = quotes
        .into_iter()
        .filter(|quote| !quote.is_stale(now, opt.quote_max_age_ms))
        .map(|quote| (quote.contract, quote))
        .collect();
    let mut evaluated = Vec::new();
    let mut errors = Vec::new();
    for contract in live_contracts {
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
        last_attempt_ms: now,
        healthy: true,
        source_error: source_error.clone(),
        evaluated,
        rows,
        mark_view: MarkView {
            schema: 1,
            underlying: params.underlying_id,
            underlying_price: underlying.price,
            underlying_ts_ms: underlying.ts_ms,
            epoch: 0,
            ts_ms: now,
            healthy: true,
            degraded: false,
            source_error: source_error.clone(),
            marks,
        },
    })
}

fn empty_snapshot(params: &RiskParams, underlying: &UnderlyingResult, now: u64) -> Snapshot {
    Snapshot {
        underlying: params.underlying_id,
        underlying_price: underlying.price,
        epoch: 0,
        ts_ms: now,
        last_attempt_ms: now,
        healthy: true,
        source_error: None,
        evaluated: Vec::new(),
        rows: Vec::new(),
        mark_view: MarkView {
            schema: 1,
            underlying: params.underlying_id,
            underlying_price: underlying.price,
            underlying_ts_ms: underlying.ts_ms,
            epoch: 0,
            ts_ms: now,
            healthy: true,
            degraded: false,
            source_error: None,
            marks: Vec::new(),
        },
    }
}

#[derive(Debug)]
struct UnderlyingResult {
    price: Fixed,
    ts_ms: u64,
}

fn http_client(opt: &Opt) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_millis(opt.source_timeout_ms.max(100)))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

async fn fetch_json_retry(
    client: &reqwest::Client,
    url: &str,
    retries: usize,
    retry_delay_ms: u64,
) -> Result<Value, String> {
    let attempts = retries.min(4).saturating_add(1);
    let mut last_error = format!("{url}: fetch failed");
    for attempt in 0..attempts {
        let result = async {
            let response = client
                .get(url)
                .send()
                .await
                .map_err(|error| format!("{url}: {error}"))?;
            let status = response.status();
            if !status.is_success() {
                return Err(format!("{url}: HTTP {status}"));
            }
            response
                .json::<Value>()
                .await
                .map_err(|error| format!("{url}: {error}"))
        }
        .await;
        match result {
            Ok(value) => return Ok(value),
            Err(error) => {
                last_error = error;
                if attempt + 1 < attempts && retry_delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(retry_delay_ms)).await;
                }
            }
        }
    }
    Err(last_error)
}

fn selected_source_ts(
    samples: &[SourceSample],
    now: u64,
    max_age_ms: u64,
    quorum_bps: f64,
    selected: f64,
) -> u64 {
    samples
        .iter()
        .filter(|sample| {
            sample.price.is_finite()
                && sample.price > 0.0
                && now.saturating_sub(sample.ts_ms) <= max_age_ms
                && selected > 0.0
                && ((sample.price - selected).abs() / selected) * 10_000.0 <= quorum_bps
        })
        .map(|sample| sample.ts_ms)
        .max()
        .unwrap_or(now)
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
    let client = client.cloned().unwrap_or_else(|| http_client(opt));
    let urls = opt.underlying_urls.clone();
    let fetches = urls.into_iter().map(|url| {
        let client = client.clone();
        async move {
            let value: Value =
                fetch_json_retry(&client, &url, opt.source_retries, opt.source_retry_delay_ms)
                    .await?;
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
    let selected_ts = selected_source_ts(
        &samples,
        now,
        opt.underlying_max_age_ms,
        opt.underlying_quorum_bps,
        selected,
    );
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
        ts_ms: selected_ts,
    })
}

async fn fetch_quotes(
    opt: &Opt,
    client: Option<&reqwest::Client>,
    now: u64,
) -> Result<Vec<OptionQuote>, String> {
    let mut quotes = Vec::new();
    let mut errors = Vec::new();
    if let Some(path) = &opt.quotes_file {
        match std::fs::read(path) {
            Ok(bytes) => match serde_json::from_slice::<Vec<OptionQuote>>(&bytes) {
                Ok(file) => quotes.extend(file),
                Err(error) => errors.push(format!("{}: {error}", path.display())),
            },
            Err(error) => errors.push(format!("{}: {error}", path.display())),
        }
    }
    let client = client.cloned().unwrap_or_else(|| http_client(opt));
    let urls = opt.quotes_urls.clone();
    let fetches = urls.into_iter().map(|url| {
        let client = client.clone();
        async move {
            let value =
                fetch_json_retry(&client, &url, opt.source_retries, opt.source_retry_delay_ms)
                    .await?;
            serde_json::from_value::<Vec<OptionQuote>>(value)
                .map_err(|error| format!("{url}: {error}"))
        }
    });
    for result in futures::future::join_all(fetches).await {
        match result {
            Ok(file) => quotes.extend(file),
            Err(error) => errors.push(error),
        }
    }
    if quotes.is_empty()
        && let Some(error) = errors.into_iter().next()
    {
        return Err(error);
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

fn last_error_text(metrics: &Metrics) -> Option<String> {
    metrics
        .last_error
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

fn readiness_for(
    snapshot: Option<&Snapshot>,
    degraded_max_age_ms: u64,
    now_ms: u64,
) -> (bool, Option<u64>) {
    match snapshot {
        None => (false, None),
        Some(snapshot) => {
            let age = now_ms.saturating_sub(snapshot.ts_ms);
            let ready = snapshot.healthy || (degraded_max_age_ms > 0 && age <= degraded_max_age_ms);
            (ready, Some(age))
        }
    }
}

async fn health(State(state): State<HttpState>) -> impl IntoResponse {
    let guard = state.latest.read().await;
    let metrics = &state.metrics;
    let (status, healthy, degraded, source_error) = match guard.as_ref() {
        None => ("starting", false, false, last_error_text(metrics)),
        Some(snapshot) if snapshot.healthy => ("ok", true, false, snapshot.source_error.clone()),
        Some(snapshot) => (
            "degraded",
            false,
            true,
            snapshot
                .source_error
                .clone()
                .or_else(|| last_error_text(metrics)),
        ),
    };
    (
        StatusCode::OK,
        Json(json!({
            "status": status,
            "healthy": healthy,
            "degraded": degraded,
            "sourceError": source_error,
            "lastAttemptMs": metrics.last_attempt_ms.load(Ordering::Relaxed),
            "lastSuccessMs": metrics.last_success_ms.load(Ordering::Relaxed),
        })),
    )
}

async fn ready(State(state): State<HttpState>) -> impl IntoResponse {
    let guard = state.latest.read().await;
    let now = now_ms();
    let last_error = last_error_text(&state.metrics);
    let (ready, age) = readiness_for(guard.as_ref(), state.degraded_max_age_ms, now);
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let body = guard.as_ref().map_or_else(
        || {
            json!({
                "ready": false,
                "healthy": false,
                "degraded": false,
                "reason": "no snapshot",
                "sourceError": last_error.clone(),
                "lastAttemptMs": state.metrics.last_attempt_ms.load(Ordering::Relaxed),
                "lastSuccessMs": state.metrics.last_success_ms.load(Ordering::Relaxed),
                "degradedMaxAgeMs": state.degraded_max_age_ms,
            })
        },
        |snapshot| {
            let reason = if snapshot.healthy {
                None
            } else if ready {
                Some("degraded cached snapshot")
            } else {
                Some("degraded cache expired")
            };
            json!({
                "ready": ready,
                "healthy": snapshot.healthy,
                "degraded": !snapshot.healthy,
                "reason": reason,
                "underlying": snapshot.underlying,
                "underlyingPrice": snapshot.underlying_price,
                "underlyingTsMs": snapshot.mark_view.underlying_ts_ms,
                "epoch": snapshot.epoch,
                "tsMs": snapshot.ts_ms,
                "lastAttemptMs": snapshot.last_attempt_ms,
                "lastSuccessMs": state.metrics.last_success_ms.load(Ordering::Relaxed),
                "ageMs": age.unwrap_or_default(),
                "degradedMaxAgeMs": state.degraded_max_age_ms,
                "marks": snapshot.evaluated.len(),
                "sourceError": snapshot.source_error.clone().or(last_error.clone()),
            })
        },
    );
    (status, Json(body))
}

async fn metrics_handler(State(state): State<HttpState>) -> impl IntoResponse {
    let guard = state.latest.read().await;
    let metrics = &state.metrics;
    let now = now_ms();
    let (ready, age) = readiness_for(guard.as_ref(), state.degraded_max_age_ms, now);
    let source_error = last_error_text(metrics);
    Json(json!({
        "healthy": guard.as_ref().is_some_and(|snapshot| snapshot.healthy),
        "ready": ready,
        "degraded": guard.as_ref().is_some_and(|snapshot| !snapshot.healthy),
        "underlying": guard.as_ref().map(|snapshot| snapshot.underlying),
        "underlying_price": guard.as_ref().map(|snapshot| snapshot.underlying_price),
        "underlying_ts_ms": guard.as_ref().map(|snapshot| snapshot.mark_view.underlying_ts_ms),
        "epoch": state.ledger_epoch.load(Ordering::Relaxed),
        "contracts": guard.as_ref().map_or(0, |snapshot| snapshot.rows.len()),
        "refreshes": metrics.refreshes.load(Ordering::Relaxed),
        "checkpoints": metrics.checkpoints.load(Ordering::Relaxed),
        "checkpoint_errors": metrics.checkpoint_errors.load(Ordering::Relaxed),
        "quoted_contracts": metrics.quoted_contracts.load(Ordering::Relaxed),
        "evaluated_contracts": metrics.evaluated_contracts.load(Ordering::Relaxed),
        "source_errors": metrics.source_errors.load(Ordering::Relaxed),
        "source_recoveries": metrics.source_recoveries.load(Ordering::Relaxed),
        "source_error": source_error,
        "sourceError": source_error,
        "contract_reloads": metrics.contract_reloads.load(Ordering::Relaxed),
        "contract_reload_errors": metrics.contract_reload_errors.load(Ordering::Relaxed),
        "last_checkpoint_ms": metrics.last_checkpoint_ms.load(Ordering::Relaxed),
        "last_attempt_ms": metrics.last_attempt_ms.load(Ordering::Relaxed),
        "last_success_ms": metrics.last_success_ms.load(Ordering::Relaxed),
        "snapshot_age_ms": age,
        "degraded_max_age_ms": state.degraded_max_age_ms,
        "nats_connected": metrics.nats_connected.load(Ordering::Relaxed),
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
            "underlyingTsMs": snapshot.mark_view.underlying_ts_ms,
            "tsMs": snapshot.ts_ms,
            "lastAttemptMs": snapshot.last_attempt_ms,
            "epoch": snapshot.epoch,
            "healthy": snapshot.healthy,
            "degraded": !snapshot.healthy,
            "sourceError": snapshot.source_error,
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
            "healthy": snapshot.healthy,
            "degraded": !snapshot.healthy,
            "sourceError": snapshot.source_error,
            "surfaces": values,
        })),
    )
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
fn file_hash(path: &PathBuf) -> Option<u64> {
    std::fs::read(path).ok().map(|bytes| hash_bytes(&bytes))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    use matchengine_options_ledger::pricing::OptionRight as PricingRight;
    use matchengine_options_ledger::pricing::PricingInput;

    pub(super) fn temp_file(name: &str, value: &Value) -> PathBuf {
        let seq = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("options-pricer-{}-{}", std::process::id(), seq));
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
            source_timeout_ms: 3_000,
            source_retries: 1,
            source_retry_delay_ms: 150,
            degraded_max_age_ms: 300_000,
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
        assert!(snapshot.mark_view.healthy);
        assert!(!snapshot.mark_view.degraded);
        assert_eq!(now, snapshot.mark_view.underlying_ts_ms);
        let checkpoint = snapshot.checkpoint(&params(), 3).unwrap();
        assert_eq!(3, checkpoint.epoch);
        assert_eq!(1, checkpoint.marks.len());
    }

    #[tokio::test]
    async fn expired_contracts_produce_a_healthy_empty_snapshot() {
        let now = now_ms();
        let expired = json!({
            "contract": 1,
            "symbol": "QQQ-261225-100-C",
            "underlying": 1,
            "strike": "100",
            "expiryTs": now.saturating_sub(1),
            "right": "call",
            "multiplier": "100"
        });
        let contracts = temp_file("contracts.json", &json!([expired]));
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
        .expect("all-expired contracts are an idle healthy chain");
        assert!(snapshot.healthy);
        assert!(!snapshot.mark_view.degraded);
        assert!(snapshot.source_error.is_none());
        assert!(snapshot.evaluated.is_empty());
        assert!(snapshot.rows.is_empty());
        assert!(snapshot.mark_view.marks.is_empty());
        assert_eq!(snapshot.underlying_price, Fixed::from_units(100));
        assert_eq!(snapshot.mark_view.underlying_price, Fixed::from_units(100));
    }

    #[tokio::test]
    async fn expired_contracts_are_skipped_beside_live_contracts() {
        let now = now_ms();
        let expired = json!({
            "contract": 2,
            "symbol": "QQQ-261225-100-P",
            "underlying": 1,
            "strike": "100",
            "expiryTs": now.saturating_sub(1),
            "right": "put",
            "multiplier": "100"
        });
        let contracts = temp_file("contracts.json", &json!([contract_json(now), expired]));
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
        .expect("live contract still evaluates");
        assert_eq!(1, snapshot.evaluated.len());
        assert_eq!(1, snapshot.evaluated[0].contract.contract);
        assert!(snapshot.source_error.is_none());
        assert!(snapshot.healthy);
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

    fn checkpoint_test_spec(
        id: u32,
        now: u64,
    ) -> matchengine_options_ledger::types::OptionContractSpec {
        matchengine_options_ledger::types::OptionContractSpec {
            contract_id: id,
            target: 1,
            symbol_id: 1,
            underlying_id: 1,
            contract_multiplier: Fixed::from_units(100),
            quote_asset: 2,
            settlement_asset: 2,
            premium_asset: 2,
            expiry_ts: now + 30 * 86_400_000,
            last_trade_ts: now + 30 * 86_400_000,
            settlement_ts: now + 31 * 86_400_000,
            strike: Fixed::from_units(100),
            right: OptionRight::Call,
            exercise_style: matchengine_options_ledger::types::ExerciseStyle::European,
            settlement_style: matchengine_options_ledger::types::SettlementStyle::Cash,
            price_tick: Fixed::from_units(1),
            qty_step: Fixed::from_units(1),
            min_order: Fixed::from_units(1),
            max_order: Fixed::from_units(100),
            max_position: Fixed::from_units(1_000),
            max_exercise: Fixed::from_units(1_000),
            status: matchengine_options_ledger::types::ContractStatus::Trading,
            auto_exercise: true,
            price_band_bps: 0,
            max_leverage: 8,
            margin_tiers: Vec::new(),
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: Fixed::ZERO,
            exercise_fee_rate: Fixed::ZERO,
            settlement_fee_rate: Fixed::ZERO,
            insurance_pool: 1,
        }
    }

    struct FakeCheckpointLedger {
        failures: usize,
        calls: Arc<std::sync::atomic::AtomicUsize>,
        now: u64,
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
                matchengine_options_ledger::api::pb::SubmitResponse {
                    response: buffer.into(),
                },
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
            request: tonic::Request<matchengine_options_ledger::api::pb::ReadRequest>,
        ) -> Result<tonic::Response<matchengine_options_ledger::api::pb::ReadResponse>, tonic::Status>
        {
            let key = request.into_inner().key;
            let payload = if key == "contract_risks" {
                b"[]".to_vec()
            } else if key == "contracts" {
                postcard::to_allocvec(&vec![checkpoint_test_spec(1, self.now)])
                    .map_err(|error| tonic::Status::internal(error.to_string()))?
            } else if let Some(contract) = key.strip_prefix("contract:") {
                let id: u32 = contract.parse().unwrap_or(0);
                postcard::to_allocvec(&Some(checkpoint_test_spec(id, self.now)))
                    .map_err(|error| tonic::Status::internal(error.to_string()))?
            } else {
                b"null".to_vec()
            };
            Ok(tonic::Response::new(
                matchengine_options_ledger::api::pb::ReadResponse {
                    seq: 0,
                    payload: payload.into(),
                },
            ))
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

        async fn wait_orders(
            &self,
            _: tonic::Request<matchengine_options_ledger::api::pb::WaitOrdersRequest>,
        ) -> Result<
            tonic::Response<matchengine_options_ledger::api::pb::WaitOrdersResponse>,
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
        now: u64,
    ) -> (std::net::SocketAddr, Arc<std::sync::atomic::AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let service = FakeCheckpointLedger {
            failures,
            calls: calls.clone(),
            now,
        };
        tokio::spawn(async move {
            let _ = tonic::transport::Server::builder()
                .add_service(
                    matchengine_options_ledger::api::pb::ledger_api_server::LedgerApiServer::new(
                        service,
                    ),
                )
                .serve_with_incoming(
                    tonic::transport::server::TcpIncoming::from(listener).with_nodelay(Some(true)),
                )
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
        let (addr, calls) = spawn_fake_checkpoint_ledger(2, now).await;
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
            None,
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
    async fn transient_http_source_failure_is_retried_within_the_tick() {
        use axum::routing::get;
        use std::sync::atomic::AtomicUsize;
        use std::sync::atomic::Ordering;

        let calls = Arc::new(AtomicUsize::new(0));
        let handler_calls = calls.clone();
        let now = now_ms();
        let app = Router::new().route(
            "/underlying",
            get(move || {
                let calls = handler_calls.clone();
                async move {
                    let call = calls.fetch_add(1, Ordering::AcqRel);
                    if call == 0 {
                        return (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(json!({"error": "busy"})),
                        );
                    }
                    (StatusCode::OK, Json(json!({"price": "100", "tsMs": now})))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let contracts = temp_file("contracts.json", &json!([contract_json(now)]));
        let quotes = temp_file("quotes.json", &quote_json(now));
        let mut opt = test_opt(contracts, quotes, "100");
        opt.underlying_price = None;
        opt.underlying_urls = vec![format!("http://{addr}/underlying")];
        opt.source_timeout_ms = 500;
        opt.source_retries = 1;
        opt.source_retry_delay_ms = 10;
        let mut previous = None;
        let mut pending = None;
        let source = fetch_underlying(&opt, None, &mut previous, &mut pending, now)
            .await
            .expect("retry succeeds on the second attempt");
        assert!((source.price.to_f64() - 100.0).abs() < 1e-9);
        assert_eq!(2, calls.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn contract_reload_dedupes_unchanged_files() {
        let now = now_ms();
        let mut contracts_json = vec![contract_json(now)];
        let contracts = temp_file("contracts.json", &json!(contracts_json));
        let mut second = quote_json(now);
        let mut extra_quote = quote_json(now)[0].clone();
        extra_quote["contract"] = json!(2);
        second.as_array_mut().unwrap().push(extra_quote);
        let quotes = temp_file("quotes.json", &json!(second));
        let mut opt = test_opt(contracts.clone(), quotes, "100");
        opt.refresh_ms = 100;
        let metrics = Arc::new(Metrics::default());
        let latest = Arc::new(RwLock::new(None));
        let (stop_tx, stop_rx) = watch::channel(false);
        let (loaded_contracts, loaded_symbols) =
            load_contracts_with_symbols(&opt.contracts_file, 1).unwrap();
        let task = tokio::spawn(run_loop(
            opt.clone(),
            params(),
            loaded_contracts,
            loaded_symbols,
            None,
            None,
            latest.clone(),
            Arc::new(AtomicU64::new(1)),
            metrics.clone(),
            stop_rx,
        ));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while metrics.refreshes.load(Ordering::Acquire) < 4 {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(0, metrics.contract_reloads.load(Ordering::Acquire));

        let mut second_contract = contract_json(now);
        second_contract["contract"] = json!(2);
        contracts_json.push(second_contract);
        std::fs::write(
            &contracts,
            serde_json::to_vec(&json!(contracts_json)).unwrap(),
        )
        .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while metrics.contract_reloads.load(Ordering::Acquire) == 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "contract change was not adopted"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while latest
            .read()
            .await
            .as_ref()
            .is_none_or(|snapshot| snapshot.rows.len() < 2)
        {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(1, metrics.contract_reloads.load(Ordering::Acquire));

        // Same contracts, different file bytes (whitespace/hash): no reload.
        let pretty = serde_json::to_vec_pretty(&json!(contracts_json)).unwrap();
        std::fs::write(&contracts, pretty).unwrap();
        let before = metrics.refreshes.load(Ordering::Acquire);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while metrics.refreshes.load(Ordering::Acquire) < before + 4 {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(1, metrics.contract_reloads.load(Ordering::Acquire));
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
            degraded_max_age_ms: 300_000,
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn upstream_outage_degrades_serves_cached_snapshot_and_recovers() {
        use axum::routing::get;
        use std::sync::atomic::AtomicBool;
        use std::sync::atomic::Ordering;

        #[derive(Clone)]
        struct SourceState {
            fail: Arc<AtomicBool>,
        }
        async fn underlying(State(source): State<SourceState>) -> impl IntoResponse {
            if source.fail.load(Ordering::Acquire) {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({"error": "upstream unavailable"})),
                );
            }
            (
                StatusCode::OK,
                Json(json!({"price": "100", "tsMs": now_ms()})),
            )
        }
        async fn quotes() -> impl IntoResponse {
            Json(quote_json(now_ms()))
        }
        let source = SourceState {
            fail: Arc::new(AtomicBool::new(false)),
        };
        let source_app = Router::new()
            .route("/underlying", get(underlying))
            .route("/quotes", get(quotes))
            .with_state(source.clone());
        let source_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let source_addr = source_listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(source_listener, source_app).await;
        });

        let now = now_ms();
        let contracts = temp_file("contracts.json", &json!([contract_json(now)]));
        let mut opt = test_opt(contracts.clone(), contracts, "100");
        opt.quotes_file = None;
        opt.underlying_price = None;
        opt.underlying_urls = vec![format!("http://{source_addr}/underlying")];
        opt.quotes_urls = vec![format!("http://{source_addr}/quotes")];
        opt.source_timeout_ms = 250;
        opt.source_retries = 0;
        opt.source_retry_delay_ms = 0;
        opt.underlying_max_age_ms = 300;
        opt.quote_max_age_ms = 300;
        opt.refresh_ms = 100;
        opt.degraded_max_age_ms = 800;
        opt.once = false;

        let latest = Arc::new(RwLock::new(None));
        let metrics = Arc::new(Metrics::default());
        let epoch = Arc::new(AtomicU64::new(1));
        let (stop_tx, stop_rx) = watch::channel(false);
        let loop_task = tokio::spawn(run_loop(
            opt.clone(),
            params(),
            load_contracts(&opt.contracts_file, 1).unwrap(),
            BTreeMap::new(),
            None,
            None,
            latest.clone(),
            epoch.clone(),
            metrics.clone(),
            stop_rx,
        ));
        let state = HttpState {
            latest: latest.clone(),
            ledger_epoch: epoch,
            metrics: metrics.clone(),
            degraded_max_age_ms: opt.degraded_max_age_ms,
        };
        let app = Router::new()
            .route("/health", get(health))
            .route("/ready", get(ready))
            .route("/metrics", get(metrics_handler))
            .route("/v1/chain", get(chain_handler))
            .route("/v1/mark/{underlying}", get(mark_handler))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::new();

        // Startup: liveness is always 200, readiness waits for the first snapshot.
        let health: Value = client
            .get(format!("http://{addr}/health"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(matches!(health["status"].as_str(), Some("starting" | "ok")));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        loop {
            let response = client
                .get(format!("http://{addr}/ready"))
                .send()
                .await
                .unwrap();
            let status = response.status();
            let body: Value = response.json().await.unwrap();
            if status == StatusCode::OK && body["healthy"] == true {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "never became ready");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        // Upstream outage: last-good chain/mark stay served as degraded, and
        // readiness stays green while the bounded cache grace holds.
        source.fail.store(true, Ordering::Release);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        loop {
            let body: Value = client
                .get(format!("http://{addr}/ready"))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if body["degraded"] == true && body["healthy"] == false {
                assert_eq!(true, body["ready"]);
                assert!(body["sourceError"].as_str().is_some());
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "never entered degraded mode"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let chain_response = client
            .get(format!("http://{addr}/v1/chain?limit=10"))
            .send()
            .await
            .unwrap();
        assert_eq!(StatusCode::OK, chain_response.status());
        let chain: Value = chain_response.json().await.unwrap();
        assert_eq!(false, chain["healthy"]);
        assert_eq!(true, chain["degraded"]);
        assert!(chain["sourceError"].as_str().is_some());
        assert_eq!(1, chain["chain"]["contracts"].as_array().unwrap().len());
        let mark: Value = client
            .get(format!("http://{addr}/v1/mark/1"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(false, mark["healthy"]);
        assert_eq!(true, mark["degraded"]);
        assert!(
            mark["marks"]
                .as_array()
                .is_some_and(|rows| !rows.is_empty())
        );
        let health_response = client
            .get(format!("http://{addr}/health"))
            .send()
            .await
            .unwrap();
        assert_eq!(StatusCode::OK, health_response.status());
        let health: Value = health_response.json().await.unwrap();
        assert_eq!("degraded", health["status"]);
        assert!(metrics.source_errors.load(Ordering::Acquire) > 0);
        let metrics_body: Value = client
            .get(format!("http://{addr}/metrics"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(false, metrics_body["healthy"]);
        assert_eq!(true, metrics_body["degraded"]);
        assert!(metrics_body["sourceError"].as_str().is_some());

        // After the bounded cache grace, readiness turns 503 while liveness
        // and the degraded cached chain remain available.
        tokio::time::sleep(Duration::from_millis(1_000)).await;
        let ready_response = client
            .get(format!("http://{addr}/ready"))
            .send()
            .await
            .unwrap();
        assert_eq!(StatusCode::SERVICE_UNAVAILABLE, ready_response.status());
        let ready: Value = ready_response.json().await.unwrap();
        assert_eq!(false, ready["ready"]);
        assert_eq!(true, ready["degraded"]);
        assert_eq!("degraded cache expired", ready["reason"]);
        assert_eq!(
            StatusCode::OK,
            client
                .get(format!("http://{addr}/health"))
                .send()
                .await
                .unwrap()
                .status()
        );
        let chain_response = client
            .get(format!("http://{addr}/v1/chain?limit=10"))
            .send()
            .await
            .unwrap();
        assert_eq!(StatusCode::OK, chain_response.status());

        // Recovery: the next fresh snapshot clears degraded and restores ready.
        source.fail.store(false, Ordering::Release);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        loop {
            let response = client
                .get(format!("http://{addr}/ready"))
                .send()
                .await
                .unwrap();
            let status = response.status();
            let body: Value = response.json().await.unwrap();
            if status == StatusCode::OK && body["healthy"] == true && body["degraded"] == false {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "did not recover after upstream returned"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(metrics.source_recoveries.load(Ordering::Acquire) >= 1);
        let mark: Value = client
            .get(format!("http://{addr}/v1/mark/1"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(true, mark["healthy"]);
        assert_eq!(false, mark["degraded"]);
        let _ = stop_tx.send(true);
        loop_task.await.unwrap();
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
