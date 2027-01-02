//! Delivery index/mark and settlement-window service.
//!
//! One process serves every delivery contract in the cell. Each contract has
//! an index source (deterministic mock index without `--live`, or the Binance
//! spot price in `--live` mode) and a rolling settlement sample window. Live
//! fetch failures publish an unhealthy mark carrying the error, never the
//! configured `mockIndex`, and unhealthy views are never checkpointed. The
//! published `MarkView` is perp-compatible with mark = index and funding fields
//! pinned to zero; `/v1/settlement/{contract}` returns the rolling arithmetic
//! mean of the 1-second index samples over the configured window.
//!
//! Endpoints: `GET /health`, `GET /ready`, `GET /v1/marks`,
//! `GET /v1/mark/{contract}`, `GET /v1/settlement/{contract}`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::RwLock;
use std::time::Duration;

use anyhow::Context;
use axum::Json;
use axum::extract::Path;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use clap::Parser;
use matchengine_delivery_ledger::client::DeliveryLedgerClient;
use matchengine_delivery_ledger::mark::BinancePriceClient;
use matchengine_delivery_ledger::mark::ContractMarkConfig;
use matchengine_delivery_ledger::mark::DEFAULT_QUOTE;
use matchengine_delivery_ledger::mark::DEFAULT_SETTLEMENT_SAMPLES;
use matchengine_delivery_ledger::mark::DEFAULT_SETTLEMENT_WINDOW_MS;
use matchengine_delivery_ledger::mark::MarkStore;
use matchengine_delivery_ledger::mark::MarkView;
use matchengine_delivery_ledger::mark::now_ms;
use matchengine_delivery_ledger::mark::parse_contract_configs;
use matchengine_delivery_ledger::mark::split_symbol;
use matchengine_delivery_ledger::types::DeliveryOutcome;
use matchengine_raft::order_book::Fixed;
use matchengine_service::FailureLog;
use serde_json::Value;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::time::MissedTickBehavior;
use tracing::debug;
use tracing::info;
use tracing::warn;

#[derive(Parser, Debug)]
#[command(about = "Delivery index/mark and settlement-window publisher")]
struct Opt {
    /// Delivery ledger API address (`host:port` or an `http://` URI).
    #[arg(long, default_value = "127.0.0.1:7200")]
    ledger_addr: String,
    /// JSON array of `{contract, base, quote?, mockIndex?}` entries.
    #[arg(long)]
    contracts_file: Option<PathBuf>,
    /// Delivery contract id (repeatable in single/multi-contract mode).
    #[arg(long = "contract", num_args = 1..)]
    contracts: Vec<u32>,
    /// Base/quote symbol, e.g. `BTCUSDT`, `BTC/USDT` or `ETH` (repeatable).
    #[arg(long = "symbol", num_args = 1..)]
    symbols: Vec<String>,
    /// Mock index fallback price; repeatable per contract (default 60000).
    #[arg(long = "mock-index", num_args = 1..)]
    mock_indices: Vec<String>,
    /// Default quote asset when a symbol omits one.
    #[arg(long, default_value = DEFAULT_QUOTE)]
    quote: String,
    /// HTTP listen address for the mark API.
    #[arg(long, default_value = "0.0.0.0:7500")]
    listen: SocketAddr,
    /// Observation cadence in milliseconds.
    #[arg(long, default_value_t = 1_000)]
    interval_ms: u64,
    /// Coarse checkpoint cadence in milliseconds; 0 disables checkpoints.
    #[arg(long, default_value_t = 60_000)]
    checkpoint_ms: u64,
    /// Fetch live Binance spot/index prices; failures publish an unhealthy
    /// mark and never fall back to mockIndex.
    #[arg(long, action = clap::ArgAction::SetTrue)]
    live: bool,
    /// Binance REST base URL for live spot/index prices.
    #[arg(long, default_value = "https://api.binance.com")]
    binance_url: String,
    /// Rolling settlement window length in milliseconds.
    #[arg(long, default_value_t = DEFAULT_SETTLEMENT_WINDOW_MS)]
    settlement_window_ms: u64,
    /// Minimum samples required for a healthy settlement window.
    #[arg(long, default_value_t = DEFAULT_SETTLEMENT_SAMPLES)]
    settlement_samples: u32,
    /// Maximum mark age for `/ready` freshness.
    #[arg(long, default_value_t = 5_000)]
    max_age_ms: u64,
    /// Poll interval for reloading `--contracts-file` on content changes.
    #[arg(long, default_value_t = 5_000)]
    contracts_reload_ms: u64,
}

struct AppState {
    store: Arc<RwLock<MarkStore>>,
    max_age_ms: u64,
}

/// Routine steady-state checkpoint progress. This runs on every checkpoint
/// tick, so INFO stays reserved for startup, shutdown and recovery/failure
/// transitions.
fn log_checkpoint_written(epoch: u64, contracts: usize) {
    debug!(epoch, contracts, "delivery mark checkpoint written");
}

/// Routine steady-state per-tick mark publication. Kept at DEBUG so the
/// worker log shows lifecycle transitions, failures and recoveries instead of
/// one line per contract per interval.
fn log_mark_published(view: &MarkView) {
    debug!(
        contract = view.instrument,
        epoch = view.epoch,
        mark = %view.mark,
        index = %view.index,
        sources = ?view.sources,
        "delivery mark published"
    );
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Observation {
    index: Fixed,
    healthy: bool,
    reason: String,
    sources: Vec<String>,
}

impl Observation {
    fn live(index: Fixed) -> Self {
        Self {
            index,
            healthy: true,
            reason: String::new(),
            sources: vec!["binance".to_string()],
        }
    }

    fn live_failure(error: &str) -> Self {
        Self {
            index: Fixed::ZERO,
            healthy: false,
            reason: format!("binance fetch failed ({error}); live mark unavailable"),
            sources: Vec::new(),
        }
    }

    fn mock(config: &ContractMarkConfig) -> Self {
        let index = config.mock_index.unwrap_or(Fixed::ZERO);
        let healthy = index > Fixed::ZERO;
        Self {
            index,
            healthy,
            reason: if healthy {
                String::new()
            } else {
                "non-positive mock index".to_string()
            },
            sources: vec!["mock".to_string()],
        }
    }
}

fn has_live_source(sources: &[String]) -> bool {
    sources.iter().any(|source| {
        let source = source.trim();
        !source.is_empty() && !source.eq_ignore_ascii_case("mock")
    })
}

async fn fetch_observations(
    binance: Option<&Arc<BinancePriceClient>>,
    contracts: &[ContractMarkConfig],
) -> Vec<Observation> {
    match binance {
        Some(binance) => {
            let futures = contracts.iter().map(|config| {
                let binance = Arc::clone(binance);
                async move {
                    match binance.price(&config.symbol()).await {
                        Ok(index) => Observation::live(index),
                        Err(error) => Observation::live_failure(&error),
                    }
                }
            });
            futures::future::join_all(futures).await
        }
        None => contracts.iter().map(Observation::mock).collect(),
    }
}

fn apply_observations(
    store: &mut MarkStore,
    contracts: &[ContractMarkConfig],
    epoch: u64,
    timestamp_ms: u64,
    live: bool,
    observations: &[Observation],
) -> Vec<MarkView> {
    let mut views = Vec::with_capacity(contracts.len());
    for (config, observation) in contracts.iter().zip(observations.iter()) {
        let mut index = observation.index;
        let mut healthy = observation.healthy;
        let mut reason = observation.reason.clone();
        // Defense in depth: live mode requires non-mock provenance even if a
        // future source chain tries to publish a mock fallback.
        if live && healthy && !has_live_source(&observation.sources) {
            healthy = false;
            index = Fixed::ZERO;
            reason = "live mode requires a non-mock mark source".to_string();
        }
        if !healthy
            && index <= Fixed::ZERO
            && let Some(previous) = store
                .state(config.contract)
                .and_then(|state| state.view.as_ref())
                .filter(|view| view.index > Fixed::ZERO)
        {
            // Keep the last positive observation visible while unhealthy;
            // it is never checkpointed or sampled until healthy again.
            index = previous.index;
        }
        let view = MarkView::from_index(
            config.contract,
            epoch,
            index,
            timestamp_ms,
            healthy,
            reason,
            observation.sources.clone(),
        )
        .with_live(live);
        if let Some(state) = store.state_mut(config.contract) {
            if view.healthy {
                state.window.observe(timestamp_ms, view.index);
            }
            state.view = Some(view.clone());
        }
        views.push(view);
    }
    views
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    let opt = Opt::parse();
    anyhow::ensure!(opt.interval_ms > 0, "--interval-ms must be positive");
    anyhow::ensure!(
        opt.settlement_window_ms > 0,
        "--settlement-window-ms must be positive"
    );
    anyhow::ensure!(
        opt.settlement_samples > 0,
        "--settlement-samples must be positive"
    );

    let mut configs = build_configs(&opt)?;
    let store = Arc::new(RwLock::new(
        MarkStore::new(
            configs.clone(),
            opt.settlement_window_ms,
            opt.settlement_samples,
        )
        .map_err(anyhow::Error::msg)?,
    ));
    let mut observed_contracts_hash = opt
        .contracts_file
        .as_ref()
        .and_then(|path| std::fs::read(path).ok().map(|bytes| blake3::hash(&bytes)));
    let client = DeliveryLedgerClient::connect_lazy_uri(&opt.ledger_addr)
        .with_context(|| format!("connect delivery ledger {}", opt.ledger_addr))?;
    let binance = if opt.live {
        Some(Arc::new(
            BinancePriceClient::new(&opt.binance_url).map_err(anyhow::Error::msg)?,
        ))
    } else {
        None
    };
    info!(
        contracts = ?configs.iter().map(|config| config.contract).collect::<Vec<_>>(),
        live = opt.live,
        binance_url = %opt.binance_url,
        ledger = %opt.ledger_addr,
        listen = %opt.listen,
        interval_ms = opt.interval_ms,
        checkpoint_ms = opt.checkpoint_ms,
        contracts_reload_ms = opt.contracts_reload_ms,
        settlement_window_ms = opt.settlement_window_ms,
        settlement_samples = opt.settlement_samples,
        "delivery mark service starting"
    );

    let state = Arc::new(AppState {
        store: Arc::clone(&store),
        max_age_ms: opt.max_age_ms,
    });
    let app = axum::Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .route("/v1/marks", get(marks))
        .route("/v1/mark/{contract}", get(mark))
        .route("/v1/settlement/{contract}", get(settlement))
        .with_state(state);
    let listener = TcpListener::bind(opt.listen)
        .await
        .with_context(|| format!("bind mark API {}", opt.listen))?;
    let server = tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, app).await {
            warn!(%error, "mark API stopped");
        }
    });

    let checkpoint_task = (opt.checkpoint_ms > 0).then(|| {
        let store = Arc::clone(&store);
        let client = client.clone();
        let checkpoint_ms = opt.checkpoint_ms;
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(checkpoint_ms.max(1)));
            ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
            let mut failures = FailureLog::new(Duration::from_secs(30));
            let mut last_written_epoch = 0u64;
            loop {
                ticker.tick().await;
                let (epoch, marks) = {
                    let guard = store.read().expect("mark store lock");
                    guard.checkpoints()
                };
                if marks.is_empty() || epoch <= last_written_epoch {
                    continue;
                }
                let count = marks.len();
                match client.set_mark_checkpoint(epoch, marks).await {
                    Ok(response) => match response.outcome {
                        DeliveryOutcome::Rejected { code } => {
                            if let Some(notice) = failures.fail() {
                                warn!(
                                    epoch,
                                    code = code.as_str(),
                                    attempts = notice.attempts,
                                    elapsed_ms = notice.elapsed_ms,
                                    suppressed = notice.suppressed,
                                    "delivery mark checkpoint rejected"
                                );
                            }
                        }
                        _ => {
                            last_written_epoch = last_written_epoch.max(epoch);
                            if let Some(recovered) = failures.succeed() {
                                info!(
                                    attempts = recovered.attempts,
                                    elapsed_ms = recovered.elapsed_ms,
                                    suppressed = recovered.suppressed,
                                    "delivery mark checkpoint recovered"
                                );
                            }
                            log_checkpoint_written(epoch, count);
                        }
                    },
                    Err(error) => {
                        if let Some(notice) = failures.fail() {
                            warn!(
                                epoch,
                                %error,
                                attempts = notice.attempts,
                                elapsed_ms = notice.elapsed_ms,
                                suppressed = notice.suppressed,
                                "delivery mark checkpoint failed; will retry"
                            );
                        }
                    }
                }
            }
        })
    });

    let mut epoch = 0u64;
    let mut last_reload_check_ms = 0u64;
    let mut ticker = tokio::time::interval(Duration::from_millis(opt.interval_ms));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut health_failures: HashMap<u32, FailureLog> = HashMap::new();
    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            _ = matchengine_delivery_ledger::shutdown_signal() => {
                info!("delivery mark service shutting down");
                server.abort();
                if let Some(task) = &checkpoint_task {
                    task.abort();
                }
                return Ok(());
            }
        }
        let timestamp_ms = now_ms();
        epoch = epoch.saturating_add(1).max(timestamp_ms.max(1));
        if let Some(path) = &opt.contracts_file {
            let reload_every = opt.contracts_reload_ms.max(200);
            if timestamp_ms.saturating_sub(last_reload_check_ms) >= reload_every {
                last_reload_check_ms = timestamp_ms;
                match std::fs::read(path) {
                    Ok(bytes) => {
                        let hash = blake3::hash(&bytes);
                        if observed_contracts_hash.as_ref() != Some(&hash) {
                            match parse_contracts_bytes(&opt, &bytes) {
                                Ok(next) => {
                                    let result =
                                        store.write().expect("mark store lock").sync_configs(&next);
                                    match result {
                                        Ok((added, removed)) => {
                                            info!(
                                                contracts = ?next.iter().map(|config| config.contract).collect::<Vec<_>>(),
                                                added = ?added,
                                                removed = ?removed,
                                                "delivery mark reloaded contracts file"
                                            );
                                            configs = next;
                                            observed_contracts_hash = Some(hash);
                                        }
                                        Err(error) => {
                                            warn!(
                                                path = %path.display(),
                                                %error,
                                                "delivery mark contracts reload rejected"
                                            );
                                        }
                                    }
                                }
                                Err(error) => {
                                    warn!(
                                        path = %path.display(),
                                        %error,
                                        "delivery mark contracts file parse failed"
                                    );
                                }
                            }
                        }
                    }
                    Err(error) => {
                        warn!(
                            path = %path.display(),
                            %error,
                            "delivery mark cannot read contracts file; keeping current contracts"
                        );
                    }
                }
            }
        }
        let observations = fetch_observations(binance.as_ref(), &configs).await;
        let views = {
            let mut guard = store.write().expect("mark store lock");
            apply_observations(
                &mut guard,
                &configs,
                epoch,
                timestamp_ms,
                opt.live,
                &observations,
            )
        };
        for (config, view) in configs.iter().zip(views.into_iter()) {
            match health_failures.get_mut(&config.contract) {
                Some(log) if view.healthy => {
                    if let Some(recovered) = log.succeed() {
                        info!(
                            contract = config.contract,
                            attempts = recovered.attempts,
                            elapsed_ms = recovered.elapsed_ms,
                            suppressed = recovered.suppressed,
                            "delivery mark healthy again"
                        );
                    }
                }
                Some(log) => {
                    if let Some(notice) = log.fail() {
                        warn!(
                            contract = config.contract,
                            epoch,
                            reason = %view.reason,
                            attempts = notice.attempts,
                            elapsed_ms = notice.elapsed_ms,
                            suppressed = notice.suppressed,
                            "delivery mark unhealthy"
                        );
                    }
                }
                None => {
                    let mut log = FailureLog::new(Duration::from_secs(30));
                    if !view.healthy {
                        let _ = log.fail();
                        warn!(
                            contract = config.contract,
                            epoch,
                            reason = %view.reason,
                            "delivery mark unhealthy"
                        );
                    }
                    health_failures.insert(config.contract, log);
                }
            }
            if view.healthy {
                log_mark_published(&view);
            }
        }
    }
}

fn parse_fixed(field: &str, value: &str) -> anyhow::Result<Fixed> {
    value
        .trim()
        .parse::<Fixed>()
        .with_context(|| format!("invalid {field} {value:?}"))
}

fn parse_contracts_bytes(opt: &Opt, bytes: &[u8]) -> anyhow::Result<Vec<ContractMarkConfig>> {
    let raw = std::str::from_utf8(bytes).context("contracts file is not UTF-8")?;
    let global_mocks = if opt.mock_indices.is_empty() {
        vec![parse_fixed("mock-index", "60000")?]
    } else {
        opt.mock_indices
            .iter()
            .map(|value| parse_fixed("mock-index", value))
            .collect::<anyhow::Result<Vec<_>>>()?
    };
    let mut configs = parse_contract_configs(raw).map_err(anyhow::Error::msg)?;
    let count = configs.len();
    for (index, config) in configs.iter_mut().enumerate() {
        if config.quote.trim().is_empty() {
            config.quote = opt.quote.clone();
        }
        if config.mock_index.is_none() {
            let mock = if global_mocks.len() == 1 {
                global_mocks[0]
            } else if global_mocks.len() == count {
                global_mocks[index]
            } else {
                anyhow::bail!(
                    "--mock-index must be supplied once or once per contract ({} values for {count} contracts)",
                    global_mocks.len()
                );
            };
            config.mock_index = Some(mock);
        }
    }
    Ok(configs)
}

fn build_configs(opt: &Opt) -> anyhow::Result<Vec<ContractMarkConfig>> {
    if let Some(path) = &opt.contracts_file {
        if !opt.contracts.is_empty() || !opt.symbols.is_empty() {
            anyhow::bail!("use either --contracts-file or --contract/--symbol, not both");
        }
        let bytes = std::fs::read(path)
            .with_context(|| format!("read contracts file {}", path.display()))?;
        return parse_contracts_bytes(opt, &bytes);
    }
    let global_mocks = if opt.mock_indices.is_empty() {
        vec![parse_fixed("mock-index", "60000")?]
    } else {
        opt.mock_indices
            .iter()
            .map(|value| parse_fixed("mock-index", value))
            .collect::<anyhow::Result<Vec<_>>>()?
    };
    let mock_for = |index: usize, count: usize| -> anyhow::Result<Fixed> {
        if global_mocks.len() == 1 {
            Ok(global_mocks[0])
        } else if global_mocks.len() == count {
            Ok(global_mocks[index])
        } else {
            anyhow::bail!(
                "--mock-index must be supplied once or once per contract ({} values for {count} contracts)",
                global_mocks.len()
            )
        }
    };

    let contracts = if opt.contracts.is_empty() {
        vec![1u32]
    } else {
        opt.contracts.clone()
    };
    let contract_count = contracts.len();
    let symbols = if opt.symbols.is_empty() {
        vec!["BTC".to_string(); contract_count]
    } else if opt.symbols.len() == 1 {
        vec![opt.symbols[0].clone(); contract_count]
    } else if opt.symbols.len() == contract_count {
        opt.symbols.clone()
    } else {
        anyhow::bail!(
            "--symbol must be supplied once or once per contract ({} symbols for {contract_count} contracts)",
            opt.symbols.len()
        );
    };
    let mut configs = Vec::with_capacity(contract_count);
    for (index, (contract, symbol)) in contracts.into_iter().zip(symbols).enumerate() {
        let (base, quote) = split_symbol(&symbol, &opt.quote);
        configs.push(ContractMarkConfig {
            contract,
            base,
            quote,
            mock_index: Some(mock_for(index, contract_count)?),
        });
    }
    Ok(configs)
}

async fn health() -> impl IntoResponse {
    (StatusCode::OK, Json(json!({"status": "ok"})))
}

async fn ready(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let now = now_ms();
    let ready = state
        .store
        .read()
        .expect("mark store lock")
        .any_fresh_healthy(now, state.max_age_ms);
    if ready {
        (StatusCode::OK, Json(json!({"ready": true})))
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"ready": false})),
        )
    }
}

async fn marks(State(state): State<Arc<AppState>>) -> Json<Value> {
    let views: Vec<MarkView> = state.store.read().expect("mark store lock").mark_views();
    Json(json!({ "marks": views }))
}

async fn mark(State(state): State<Arc<AppState>>, Path(contract): Path<u32>) -> impl IntoResponse {
    let view = state
        .store
        .read()
        .expect("mark store lock")
        .mark_view(contract);
    match view {
        Some(view) => (StatusCode::OK, Json(view)).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "mark not published"})),
        )
            .into_response(),
    }
}

async fn settlement(
    State(state): State<Arc<AppState>>,
    Path(contract): Path<u32>,
) -> impl IntoResponse {
    let view = state
        .store
        .read()
        .expect("mark store lock")
        .settlement_view(contract, now_ms());
    match view {
        Some(view) => (StatusCode::OK, Json(view)).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "contract not configured"})),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn spawn_http_server(status: &'static str, body: String) -> String {
        use std::io::Read;
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut request = [0u8; 2048];
                let _ = stream.read(&mut request);
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        format!("http://{addr}")
    }

    #[derive(Clone, Default)]
    struct CaptureWriter(Arc<std::sync::Mutex<Vec<u8>>>);

    impl CaptureWriter {
        fn contents(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
    }

    impl std::io::Write for CaptureWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn capture_at(level: tracing::Level, run: impl FnOnce()) -> String {
        let writer = CaptureWriter::default();
        let sink = writer.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(level)
            .without_time()
            .with_ansi(false)
            .with_writer(move || sink.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, run);
        writer.contents()
    }

    #[test]
    fn steady_state_checkpoint_and_publish_logs_are_debug_only() {
        let configs = vec![contract_config(1, "BTC", "60000")];
        let mut store = MarkStore::new(configs.clone(), 60_000, 1).unwrap();
        let observations = vec![Observation::mock(&configs[0])];
        let views = apply_observations(&mut store, &configs, 7, 1_000, false, &observations);

        let debug_output = capture_at(tracing::Level::DEBUG, || {
            log_checkpoint_written(7, 1);
            log_mark_published(&views[0]);
        });
        assert!(
            debug_output.contains("DEBUG")
                && debug_output.contains("delivery mark checkpoint written"),
            "{debug_output}"
        );
        assert!(
            debug_output.contains("DEBUG") && debug_output.contains("delivery mark published"),
            "{debug_output}"
        );
        assert!(debug_output.contains("contract=1"), "{debug_output}");

        let info_output = capture_at(tracing::Level::INFO, || {
            log_checkpoint_written(7, 1);
            log_mark_published(&views[0]);
        });
        assert!(info_output.is_empty(), "{info_output}");
    }

    fn contract_config(contract: u32, base: &str, mock: &str) -> ContractMarkConfig {
        ContractMarkConfig {
            contract,
            base: base.to_string(),
            quote: "USDT".to_string(),
            mock_index: Some(mock.parse().unwrap()),
        }
    }

    #[tokio::test]
    async fn live_fetch_failure_never_publishes_or_checkpoints_mock_index() {
        let configs = vec![contract_config(1, "BTC", "60000")];
        let addr = spawn_http_server("503 Service Unavailable", "{\"msg\":\"down\"}".to_string());
        let binance = Arc::new(BinancePriceClient::new(&addr).unwrap());
        let observations = fetch_observations(Some(&binance), &configs).await;
        assert_eq!(observations.len(), 1);
        assert!(!observations[0].healthy);
        assert_eq!(observations[0].index, Fixed::ZERO);
        assert!(
            observations[0]
                .sources
                .iter()
                .all(|source| source != "mock")
        );
        assert!(
            observations[0].reason.contains("binance fetch failed"),
            "{}",
            observations[0].reason
        );

        let mut store = MarkStore::new(configs.clone(), 60_000, 1).unwrap();
        let views = apply_observations(&mut store, &configs, 1, 1_000, true, &observations);
        let view = &views[0];
        assert!(!view.healthy);
        assert!(view.live);
        assert_eq!(view.mark, Fixed::ZERO);
        assert_eq!(view.index, Fixed::ZERO);
        assert!(!view.sources.iter().any(|source| source == "mock"));
        assert!(!view.fresh_at(1_500, 5_000));
        assert!(!store.any_fresh_healthy(1_000, 60_000));
        let (_, checkpoints) = store.checkpoints();
        assert!(checkpoints.is_empty());
        let settlement = store.settlement_view(1, 1_000).unwrap();
        assert_eq!(settlement.sample_count, 0);
        assert!(!settlement.healthy);
    }

    #[tokio::test]
    async fn live_mock_observation_is_rejected_by_the_publisher() {
        let configs = vec![contract_config(1, "BTC", "60000")];
        let mock = vec![Observation::mock(&configs[0])];
        assert!(mock[0].healthy);
        let mut store = MarkStore::new(configs.clone(), 60_000, 1).unwrap();
        apply_observations(&mut store, &configs, 1, 1_000, true, &mock);
        let view = store.mark_view(1).unwrap();
        assert!(!view.healthy);
        assert_eq!(view.mark, Fixed::ZERO);
        assert!(!view.fresh_at(1_500, 5_000));
        assert!(store.checkpoints().1.is_empty());
    }

    #[tokio::test]
    async fn live_success_then_fetch_failure_is_unhealthy_and_not_checkpointed() {
        let configs = vec![contract_config(1, "BTC", "60000")];
        let ok_addr = spawn_http_server(
            "200 OK",
            "{\"symbol\":\"BTCUSDT\",\"price\":\"45011.9\"}".to_string(),
        );
        let ok_binance = Arc::new(BinancePriceClient::new(&ok_addr).unwrap());
        let mut store = MarkStore::new(configs.clone(), 60_000, 1).unwrap();
        let good = fetch_observations(Some(&ok_binance), &configs).await;
        apply_observations(&mut store, &configs, 1, 1_000, true, &good);
        let expected: Fixed = "45011.9".parse().unwrap();
        let view = store.mark_view(1).unwrap();
        assert!(view.healthy);
        assert_eq!(view.mark, expected);
        assert_eq!(view.sources, vec!["binance".to_string()]);
        assert_eq!(store.checkpoints().1.len(), 1);

        let fail_addr = spawn_http_server("500 Internal Server Error", "{}".to_string());
        let fail_binance = Arc::new(BinancePriceClient::new(&fail_addr).unwrap());
        let failed = fetch_observations(Some(&fail_binance), &configs).await;
        apply_observations(&mut store, &configs, 2, 2_000, true, &failed);
        let view = store.mark_view(1).unwrap();
        assert!(!view.healthy);
        assert_eq!(view.mark, expected);
        assert_ne!(view.mark, "60000".parse::<Fixed>().unwrap());
        assert!(view.sources.is_empty());
        assert!(!view.fresh_at(2_500, 5_000));
        assert!(store.checkpoints().1.is_empty());
        let settlement = store.settlement_view(1, 2_000).unwrap();
        assert_eq!(settlement.sample_count, 1);
        assert_eq!(settlement.price, expected);
    }

    #[tokio::test]
    async fn offline_mock_mode_still_publishes_a_healthy_checkpoint() {
        let configs = vec![contract_config(1, "BTC", "60000")];
        let observations = fetch_observations(None, &configs).await;
        assert!(observations[0].healthy);
        assert_eq!(observations[0].sources, vec!["mock".to_string()]);
        let mut store = MarkStore::new(configs.clone(), 60_000, 1).unwrap();
        apply_observations(&mut store, &configs, 1, 1_000, false, &observations);
        let view = store.mark_view(1).unwrap();
        assert!(view.healthy);
        assert!(!view.live);
        let expected: Fixed = "60000".parse().unwrap();
        assert_eq!(view.mark, expected);
        let (_, checkpoints) = store.checkpoints();
        assert_eq!(checkpoints.len(), 1);
        assert_eq!(checkpoints[0].1.mark, expected);
    }

    fn opt() -> Opt {
        Opt {
            ledger_addr: "127.0.0.1:7200".to_string(),
            contracts_file: None,
            contracts: Vec::new(),
            symbols: Vec::new(),
            mock_indices: Vec::new(),
            quote: "USDT".to_string(),
            listen: "127.0.0.1:0".parse().unwrap(),
            interval_ms: 1000,
            checkpoint_ms: 60_000,
            live: false,
            binance_url: "https://api.binance.com".to_string(),
            settlement_window_ms: DEFAULT_SETTLEMENT_WINDOW_MS,
            settlement_samples: DEFAULT_SETTLEMENT_SAMPLES,
            max_age_ms: 5_000,
            contracts_reload_ms: 5_000,
        }
    }

    #[test]
    fn builds_default_and_multi_contract_configs() {
        let configs = build_configs(&opt()).unwrap();
        assert_eq!(configs.len(), 1);
        assert_eq!(configs[0].contract, 1);
        assert_eq!(configs[0].symbol(), "BTCUSDT");
        assert_eq!(configs[0].mock_index.unwrap().to_string(), "60000");

        let mut multi = opt();
        multi.contracts = vec![1, 2];
        multi.symbols = vec!["BTCUSDT".to_string(), "ETH/USDT".to_string()];
        multi.mock_indices = vec!["60000".to_string(), "3000".to_string()];
        let configs = build_configs(&multi).unwrap();
        assert_eq!(configs.len(), 2);
        assert_eq!(configs[0].symbol(), "BTCUSDT");
        assert_eq!(configs[1].symbol(), "ETHUSDT");
        assert_eq!(configs[1].mock_index.unwrap().to_string(), "3000");
    }
}
