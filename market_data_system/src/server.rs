//! HTTP/WebSocket server and service lifecycle.

use std::collections::HashMap;
use std::collections::HashSet;
use std::io;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::RwLock;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use actix_web::App;
use actix_web::HttpRequest;
use actix_web::HttpResponse;
use actix_web::HttpServer;
use actix_web::dev::ServerHandle;
use actix_web::get;
use actix_web::http::StatusCode;
use actix_web::post;
use actix_web::web;
use actix_web::web::Data;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::config::Config;
use crate::config::FeedProfile;
use crate::config::SymbolSpec;
use crate::discovery;
use crate::discovery::DiscoveredSource;
use crate::discovery::DiscoveryState;
use crate::discovery::RegistrationMeta;
use crate::discovery::SymbolAdmin;
use crate::feed::Feed;
use crate::feed::Registry;
use crate::feed::SharedState;
use crate::feed::Stats;
use crate::feed::SymbolMap;
use crate::feed::SymbolRuntime;
use crate::history::FIVE_MIN_MS;
use crate::history::HistoryCatalog;
use crate::history::HistoryControl;
use crate::history::HistoryEvent;
use crate::history::HistoryRuntime;
use crate::history::HistoryStatus;
use crate::history::MIN_MS;
use crate::history::PriceBar;
use crate::history::PriceKind;
use crate::history::SEC_MS;
use crate::history::is_materialized;
use crate::history::lease::LeaseHandle;
use crate::history::query;
use crate::history::query::BarsWindow;
use crate::history::query::KlineWindow;
use crate::history::repair;
use crate::history::repair::RepairError;
use crate::history::repair::RepairRequest;
use crate::history::runtime;
use crate::history::state;
use crate::history::tdengine::HistoryStore;
use crate::history::tdengine::tdengine_interval;
use crate::history::with_query_slot;
use crate::protocol;
use crate::session;
use crate::session::ConnectionGuard;
use crate::session::FrameBudget;
use crate::session::QueueBudget;
use crate::session::SessionCtx;
use crate::source::BoxedSource;
use crate::source::SnapshotRequester;
use crate::task::TaskHealth;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::OrderSide;

const TEST_PAGE: &str = include_str!("../web/index.html");
const TEST_JS: &str = include_str!("../web/app.js");
const TEST_CSS: &str = include_str!("../web/app.css");
/// TradingView Lightweight Charts v5.3.0 (Apache-2.0), vendored so the page
/// needs no CDN and keeps working on an isolated demo network. The banner at
/// the top of the file carries the upstream copyright and licence notice.
const LIGHTWEIGHT_CHARTS: &str = include_str!("../web/lightweight-charts.js");
// Lightweight Charts injects one <style> element for its chart layout, so the
// page has to allow inline styles. Scripts stay restricted to this origin.
const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
                   connect-src 'self' ws: wss:; img-src 'self' data:; base-uri 'none'; \
                   frame-ancestors 'none'";

/// Shared server state handed to every Actix worker.
#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub symbols: SymbolMap,
    pub registry: Arc<Mutex<Registry>>,
    pub stats: Arc<Stats>,
    pub stop: watch::Sender<bool>,
    /// Runtime discovery registry; `None` when discovery is disabled.
    pub discovery: Option<Arc<DiscoveryState>>,
    /// Present only with `--history`; serves `GET /klines` from TDengine.
    pub history: Option<Arc<HistoryStore>>,
    /// Short-lived metadata snapshots shared by the history read handlers.
    pub history_catalog: Option<Arc<HistoryCatalog>>,
    /// Writer-local durability progress. Read-only deployments leave this empty
    /// and derive lag from the durable frontier versus the feed watermark.
    pub history_status: Option<HistoryStatus>,
    /// Durable fence owned by this history writer, used by explicit repairs.
    pub history_fence: u64,
    /// Per-symbol Lease control for the writer instance.
    pub history_lease: Option<LeaseHandle>,
    /// Static + discovered + retired symbols accepted by the history tier, so
    /// `/klines` and `/bars` resolve discovered symbols after they leave the
    /// live map.
    pub history_symbols: Arc<RwLock<HashMap<String, SymbolSpec>>>,
    /// Admission bound for concurrent TDengine query handlers.
    pub history_queries: Arc<tokio::sync::Semaphore>,
    /// Bound for in-flight TDengine queries. Pipelined handlers hold one slot
    /// per SQL call so the configured bound applies to queries, not just
    /// requests.
    pub history_query_slots: Arc<tokio::sync::Semaphore>,
    /// Liveness of the feed, history and HTTP tasks.
    pub task_health: Arc<TaskHealth>,
}

/// One dynamically started feed.
struct FeedHandle {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
    /// Cancels the per-feed wake-up that mirrors `global_stop` into `stop`.
    forward_stop: JoinHandle<()>,
}

/// Owns feeds created by runtime discovery.
///
/// Static `--symbol` feeds stay in the startup vector; this owner handles only
/// symbols added after the service is running. Every add/remove takes the live
/// symbol map write lock for the shortest possible section, so WebSocket
/// subscriptions keep cloning an `Arc<SymbolRuntime>` without blocking.
struct DynamicSymbolAdmin {
    config: Arc<Config>,
    symbols: SymbolMap,
    registry: Arc<Mutex<Registry>>,
    stats: Arc<Stats>,
    history_tx: Option<tokio::sync::mpsc::Sender<HistoryEvent>>,
    task_health: Arc<TaskHealth>,
    global_stop: watch::Receiver<bool>,
    configured_ids: Arc<RwLock<HashSet<u32>>>,
    feeds: Arc<Mutex<HashMap<String, FeedHandle>>>,
    history_control: Option<tokio::sync::mpsc::Sender<HistoryControl>>,
    history_lease: Option<LeaseHandle>,
    history_leases: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    history_symbols: Arc<RwLock<HashMap<String, SymbolSpec>>>,
    history_enabled: bool,
    history_read_only: bool,
    bootstrap: AtomicBool,
}

impl DynamicSymbolAdmin {
    async fn shutdown(&self) {
        let handles: Vec<FeedHandle> = {
            let mut feeds = self.feeds.lock().expect("dynamic feed lock");
            feeds.drain().map(|(_, handle)| handle).collect()
        };
        for handle in handles {
            let _ = handle.stop.send(true);
            handle.forward_stop.abort();
            let _ = tokio::time::timeout(Duration::from_secs(5), handle.task).await;
        }
        self.symbols.write().expect("symbol map lock").clear();
    }
}

impl SymbolAdmin for DynamicSymbolAdmin {
    fn add(
        &self,
        spec: SymbolSpec,
        source: DiscoveredSource,
        meta: RegistrationMeta,
    ) -> futures_util::future::BoxFuture<'static, io::Result<()>> {
        let config = self.config.clone();
        let symbols = self.symbols.clone();
        let registry = self.registry.clone();
        let stats = self.stats.clone();
        let history_tx = self.history_tx.clone();
        let task_health = self.task_health.clone();
        let mut global_stop = self.global_stop.clone();
        let configured_ids = self.configured_ids.clone();
        let feeds = self.feeds.clone();
        let history_control = self.history_control.clone();
        let history_lease = self.history_lease.clone();
        let history_leases = self.history_leases.clone();
        let history_symbols = self.history_symbols.clone();
        let history_enabled = self.history_enabled;
        let history_read_only = self.history_read_only;
        let bootstrap = self.bootstrap.load(Ordering::Acquire);
        Box::pin(async move {
            if *global_stop.borrow() {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "service is shutting down",
                ));
            }
            let symbol = spec.symbol.to_lowercase();
            let symbol_id = spec.symbol_id;
            if symbols
                .read()
                .expect("symbol map lock")
                .contains_key(&symbol)
            {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("symbol {symbol} is already live"),
                ));
            }
            let shared = Arc::new(Mutex::new(SharedState::default()));
            if let Some(control) = history_control {
                // Materialize the bars before the feed can trade: ensure the
                // child tables, acquire the per-symbol Lease and seed the
                // writer state, then let the feed tap live trades.
                let lease = match &history_lease {
                    Some(handle) => handle.add_symbol(&symbol).await?,
                    None => Arc::new(AtomicBool::new(true)),
                };
                let (reply, ack) = tokio::sync::oneshot::channel();
                control
                    .send(HistoryControl::AddSymbol {
                        spec: spec.clone(),
                        shared: shared.clone(),
                        owns: lease.clone(),
                        bootstrap,
                        reply,
                    })
                    .await
                    .map_err(|_| io::Error::other("history writer stopped"))?;
                match ack.await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        if let Some(handle) = &history_lease {
                            handle.release_symbol(&symbol).await;
                        }
                        return Err(error);
                    }
                    Err(_) => {
                        if let Some(handle) = &history_lease {
                            handle.release_symbol(&symbol).await;
                        }
                        return Err(io::Error::other("history writer stopped"));
                    }
                }
                history_leases
                    .lock()
                    .expect("history lease flags")
                    .insert(symbol.clone(), lease);
                history_symbols
                    .write()
                    .expect("history symbol lock")
                    .insert(symbol.clone(), spec.clone());
            } else if history_enabled && history_read_only {
                // A read-only instance has no writer state; discovery reports
                // `history_ready` false so the supervisor waits for a writer,
                // but the symbol must stay resolvable by `/klines` and `/bars`.
                history_symbols
                    .write()
                    .expect("history symbol lock")
                    .insert(symbol.clone(), spec.clone());
            }
            let (stop_tx, stop_rx) = watch::channel(false);
            let stop_tx_for_global = stop_tx.clone();
            let feed = Feed::new(
                spec.clone(),
                config.bar_intervals_ms.clone(),
                config.lifecycle,
                config.extensions,
                config.snapshot_levels,
                config.heartbeat_timeout,
                shared.clone(),
                registry,
                stats,
                source.requester.clone(),
            )
            .with_history(history_tx)
            .with_task_health(task_health)
            .with_configured_symbol_ids(configured_ids.clone());
            {
                let mut map = symbols.write().expect("symbol map lock");
                if map.contains_key(&symbol) {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("symbol {symbol} is already live"),
                    ));
                }
                map.insert(
                    symbol.clone(),
                    Arc::new(SymbolRuntime {
                        spec,
                        shared,
                        snapshot_requester: source.requester,
                        registration: Some(meta),
                        synthetic: false,
                    }),
                );
                configured_ids
                    .write()
                    .expect("configured symbol id lock")
                    .insert(symbol_id);
            }
            let task = tokio::spawn(feed.run(source.frames, stop_rx));
            // Propagate the process-wide stop into this per-symbol feed. The
            // feed exits when either side fires; removal cancels this waiter
            // so retired chains do not leave one task per historical symbol.
            let forward_stop = tokio::spawn(async move {
                let _ = global_stop.changed().await;
                let _ = stop_tx_for_global.send(true);
            });
            feeds.lock().expect("dynamic feed lock").insert(
                symbol,
                FeedHandle {
                    stop: stop_tx,
                    task,
                    forward_stop,
                },
            );
            Ok(())
        })
    }

    fn remove(&self, symbol: String) -> futures_util::future::BoxFuture<'static, io::Result<()>> {
        let symbols = self.symbols.clone();
        let feeds = self.feeds.clone();
        let history_control = self.history_control.clone();
        let history_lease = self.history_lease.clone();
        let history_leases = self.history_leases.clone();
        Box::pin(async move {
            let handle = feeds.lock().expect("dynamic feed lock").remove(&symbol);
            if let Some(handle) = handle {
                let _ = handle.stop.send(true);
                handle.forward_stop.abort();
                let _ = tokio::time::timeout(Duration::from_secs(5), handle.task).await;
            }
            if let Some(control) = history_control {
                let (reply, ack) = tokio::sync::oneshot::channel();
                if control
                    .send(HistoryControl::RemoveSymbol {
                        symbol: symbol.clone(),
                        reply,
                    })
                    .await
                    .is_ok()
                {
                    let _ = ack.await;
                }
                if let Some(handle) = &history_lease {
                    handle.release_symbol(&symbol).await;
                }
                history_leases
                    .lock()
                    .expect("history lease flags")
                    .remove(&symbol);
                // The history symbol stays in the query catalogue; TDengine
                // child tables and rows remain readable after retirement.
            }
            symbols.write().expect("symbol map lock").remove(&symbol);
            Ok(())
        })
    }

    fn is_ready(&self, symbol: &str) -> bool {
        let runtime = self
            .symbols
            .read()
            .expect("symbol map lock")
            .get(symbol)
            .cloned();
        runtime.is_some_and(|runtime| runtime.shared.lock().expect("state lock").ready())
    }

    fn history_ready(&self, symbol: &str) -> Option<bool> {
        if !self.history_enabled {
            return Some(true);
        }
        if self.history_read_only {
            return Some(false);
        }
        self.history_leases
            .lock()
            .expect("history lease flags")
            .get(symbol)
            .map(|flag| flag.load(Ordering::Acquire))
    }

    fn semantic_error(&self, symbol: &str) -> Option<String> {
        let runtime = self
            .symbols
            .read()
            .expect("symbol map lock")
            .get(symbol)
            .cloned()?;
        let shared = runtime.shared.lock().expect("state lock");
        shared.semantic_error.clone()
    }

    fn bootstrap_active(&self) -> bool {
        self.bootstrap.load(Ordering::Acquire)
    }

    fn bootstrap_complete(&self) {
        self.bootstrap.store(false, Ordering::Release);
    }
}

/// A running service. Call [`RunningService::shutdown`] to stop cleanly.
pub struct RunningService {
    /// Bound address (`127.0.0.1:0` is resolved to the actual port).
    pub addr: String,
    server: ServerHandle,
    stop: watch::Sender<bool>,
    feeds: Vec<JoinHandle<()>>,
    server_task: JoinHandle<()>,
    history: Option<HistoryRuntime>,
    discovery: Option<discovery::DiscoveryRuntime>,
    dynamic_admin: Option<Arc<DynamicSymbolAdmin>>,
    task_health: Arc<TaskHealth>,
    failure: watch::Receiver<bool>,
}

impl RunningService {
    /// Receives `true` when a critical task stops unexpectedly.
    pub fn failure(&self) -> watch::Receiver<bool> {
        self.failure.clone()
    }

    /// Human-readable reason for the first critical failure.
    pub fn failure_reason(&self) -> String {
        self.task_health.failure_reason()
    }

    pub async fn shutdown(self) {
        self.task_health.begin_shutdown();
        let _ = self.stop.send(true);
        self.server.stop(true).await;
        for feed in self.feeds {
            let _ = feed.await;
        }
        if let Some(admin) = self.dynamic_admin {
            admin.shutdown().await;
        }
        if let Some(discovery) = self.discovery {
            discovery.shutdown().await;
        }
        if let Some(history) = self.history {
            history.shutdown().await;
        }
        let _ = self.server_task.await;
    }
}

/// Validates that the configured symbols and their sources describe exactly
/// the same, uniquely identified instruments.
fn validate_feed_sources(config: &Config, sources: &[(SymbolSpec, BoxedSource)]) -> io::Result<()> {
    let mut by_name = HashMap::new();
    let mut by_id = HashMap::new();
    for spec in &config.symbols {
        if by_name.insert(spec.symbol.as_str(), spec).is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("duplicate configured symbol {}", spec.symbol),
            ));
        }
        if let Some(previous) = by_id.insert(spec.symbol_id, spec.symbol.as_str()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "duplicate configured symbol id {} for {previous} and {}",
                    spec.symbol_id, spec.symbol
                ),
            ));
        }
    }
    if sources.len() != config.symbols.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "expected {} feed sources, got {}",
                config.symbols.len(),
                sources.len()
            ),
        ));
    }
    let mut seen = HashSet::new();
    for (spec, _) in sources {
        if !seen.insert(spec.symbol.as_str()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("duplicate feed source for symbol {}", spec.symbol),
            ));
        }
        let Some(configured) = by_name.get(spec.symbol.as_str()) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("feed source for unconfigured symbol {}", spec.symbol),
            ));
        };
        if *configured != spec {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "feed source spec for {} does not match the configured symbol",
                    spec.symbol
                ),
            ));
        }
    }
    Ok(())
}

/// Starts one feed task per symbol and the shared HTTP/WebSocket listener.
pub async fn start(
    config: Config,
    sources: Vec<(SymbolSpec, BoxedSource)>,
) -> io::Result<RunningService> {
    start_with_snapshot_requesters(config, sources, HashMap::new()).await
}

/// Like [`start`], with optional stream-2010 snapshot requesters per symbol.
///
/// The requester is cloned into each [`SymbolRuntime`] so a WebSocket session
/// that subscribes to depth while the cache is empty/stale can ask the engine
/// for a fresh snapshot.
fn all_market_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |value| value.as_millis() as u64)
}

/// Periodically aggregates every live non-synthetic symbol into the
/// all-market 24 h mini-ticker and ticker arrays. The same frame is stored on
/// the synthetic runtime so a new subscriber gets an immediate snapshot.
fn spawn_all_market_task(
    symbols: SymbolMap,
    registry: Arc<Mutex<Registry>>,
    interval_ms: u64,
    mut stop: watch::Receiver<bool>,
    task_health: Arc<TaskHealth>,
) {
    if interval_ms == 0 {
        return;
    }
    tokio::spawn(async move {
        let _guard = task_health.guard("all-market");
        let mut tick = tokio::time::interval(Duration::from_millis(interval_ms.max(1)));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                changed = stop.changed() => {
                    if changed.is_err() || *stop.borrow() {
                        break;
                    }
                }
                _ = tick.tick() => {
                    let now = all_market_now_ms();
                    let snapshots: Vec<(
                        SymbolSpec,
                        protocol::RollingTradeStats,
                        Option<matchengine_raft::market_data::BboRecord>,
                    )> = {
                        let map = symbols.read().expect("symbol map lock");
                        let mut rows = Vec::new();
                        for runtime in map.values().filter(|runtime| !runtime.synthetic) {
                            let shared = runtime.shared.lock().expect("state lock");
                            rows.push((runtime.spec.clone(), shared.rolling, shared.bbo.clone()));
                        }
                        rows.sort_by(|left, right| left.0.symbol.cmp(&right.0.symbol));
                        rows
                    };
                    if snapshots.is_empty() {
                        continue;
                    }
                    let mini = Value::Array(
                        snapshots
                            .iter()
                            .map(|(spec, stats, _)| {
                                protocol::all_market_mini_ticker_row(spec, stats, now)
                            })
                            .collect(),
                    );
                    let full = Value::Array(
                        snapshots
                            .iter()
                            .map(|(spec, stats, bbo)| {
                                protocol::all_market_ticker_row(spec, stats, bbo.as_ref(), now)
                            })
                            .collect(),
                    );
                    let (Ok(mini_payload), Ok(full_payload)) =
                        (serde_json::to_vec(&mini), serde_json::to_vec(&full))
                    else {
                        continue;
                    };
                    {
                        let map = symbols.read().expect("symbol map lock");
                        if let Some(runtime) = map.get("!miniticker") {
                            runtime.shared.lock().expect("state lock").all_market_frame =
                                Some(mini_payload.clone());
                        }
                        if let Some(runtime) = map.get("!ticker") {
                            runtime.shared.lock().expect("state lock").all_market_frame =
                                Some(full_payload.clone());
                        }
                    }
                    let mut registry = registry.lock().expect("registry lock");
                    registry.publish(
                        "!miniticker@arr",
                        bytes::Bytes::from(mini_payload),
                    );
                    registry.publish(
                        "!ticker@arr",
                        bytes::Bytes::from(full_payload),
                    );
                }
            }
        }
    });
}

pub async fn start_with_snapshot_requesters(
    mut config: Config,
    sources: Vec<(SymbolSpec, BoxedSource)>,
    mut snapshot_requesters: HashMap<String, SnapshotRequester>,
) -> io::Result<RunningService> {
    validate_feed_sources(&config, &sources)?;
    if config.symbols.is_empty() && !config.discovery.configured() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "at least one --symbol or a discovery transport (--discovery-file, \
             --discovery-k8s or --discovery-nats-url) is required",
        ));
    }
    if config.discovery.enabled && !config.discovery.configured() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "discovery is enabled but no transport is configured",
        ));
    }
    if config.discovery.enabled && config.discovery.source_factory.is_none() {
        config.discovery.source_factory =
            Some(discovery::builtin_source_factory(&config.discovery));
    }
    let config = Arc::new(config);

    let (stop_tx, stop_rx) = watch::channel(false);
    let registry = Arc::new(Mutex::new(Registry::default()));
    let stats = Arc::new(Stats::default());
    let task_health = Arc::new(TaskHealth::new());
    let configured_symbol_ids = Arc::new(RwLock::new(
        config
            .symbols
            .iter()
            .map(|spec| spec.symbol_id)
            .collect::<HashSet<_>>(),
    ));
    // Bind before spawning any critical task so a port conflict cannot leave
    // detached feeds behind.
    let listener = std::net::TcpListener::bind(config.addr.as_str())?;
    let addr = listener.local_addr()?.to_string();

    // Shared state is created before the writer so the writer can seed the
    // subscribe-time kline cache from TDengine rows.
    let mut shared_by_symbol = HashMap::new();
    for (spec, _) in &sources {
        shared_by_symbol.insert(
            spec.symbol.clone(),
            Arc::new(Mutex::new(SharedState::default())),
        );
    }
    // A read-only history instance queries TDengine for /klines but never
    // starts the writer or taps trades. The per-symbol fast services own the
    // writer so each bar series is materialized exactly once.
    let history = if config.history.enabled && !config.history.read_only {
        Some(
            runtime::start(
                config.history.clone(),
                &config.symbols,
                shared_by_symbol.clone(),
                registry.clone(),
                stats.clone(),
                stop_rx.clone(),
                task_health.clone(),
            )
            .await?,
        )
    } else {
        None
    };
    let history_store = if !config.history.enabled {
        None
    } else if let Some(runtime) = &history {
        Some(runtime.store.clone())
    } else {
        Some(Arc::new(HistoryStore::new(&config.history)?))
    };
    if config.history.enabled
        && config.history.read_only
        && let Some(store) = &history_store
    {
        store
            .verify_schema(&config.history, &config.symbols)
            .await?;
    }
    let history_tx = history.as_ref().map(|runtime| runtime.tx.clone());
    // Mark/index ticks share TDengine with trade bars but not the spool: they
    // are best-effort risk observations, written about once per second.
    let mark_history_tx = history
        .as_ref()
        .map(|runtime| crate::history::mark::start(runtime.store.clone(), stop_rx.clone()));
    let history_status = history.as_ref().map(|runtime| runtime.status.clone());
    let history_control = history.as_ref().map(|runtime| runtime.control.clone());
    let history_fence = history.as_ref().map_or(0, |runtime| runtime.fence);
    let history_lease = history
        .as_ref()
        .and_then(|runtime| runtime.lease_handle.clone());
    let history_lease_for_state = history_lease.clone();
    let history_symbols: Arc<RwLock<HashMap<String, SymbolSpec>>> = Arc::new(RwLock::new(
        config
            .symbols
            .iter()
            .map(|spec| (spec.symbol.clone(), spec.clone()))
            .collect(),
    ));
    let history_queries = Arc::new(tokio::sync::Semaphore::new(
        config.max_history_queries.max(1),
    ));
    let history_query_slots = Arc::new(tokio::sync::Semaphore::new(
        config.max_history_queries.max(1),
    ));
    let history_catalog = history_store.as_ref().map(|store| {
        Arc::new(HistoryCatalog::new(
            store.clone(),
            history_query_slots.clone(),
        ))
    });

    let symbols: SymbolMap = Arc::new(RwLock::new(HashMap::new()));
    let mut feeds = Vec::with_capacity(sources.len());
    for (spec, source) in sources {
        let shared = shared_by_symbol
            .get(&spec.symbol)
            .cloned()
            .unwrap_or_else(|| Arc::new(Mutex::new(SharedState::default())));
        let snapshot_requester = snapshot_requesters.remove(&spec.symbol);
        let feed = Feed::new(
            spec.clone(),
            config.bar_intervals_ms.clone(),
            config.lifecycle,
            config.extensions,
            config.snapshot_levels,
            config.heartbeat_timeout,
            shared.clone(),
            registry.clone(),
            stats.clone(),
            snapshot_requester.clone(),
        )
        .with_history(history_tx.clone())
        .with_task_health(task_health.clone())
        .with_configured_symbol_ids(configured_symbol_ids.clone());
        feeds.push(tokio::spawn(feed.run(source, stop_rx.clone())));
        symbols.write().expect("symbol map lock").insert(
            spec.symbol.to_lowercase(),
            Arc::new(SymbolRuntime {
                spec,
                shared,
                snapshot_requester,
                registration: None,
                synthetic: false,
            }),
        );
    }

    // Options marks use synthetic stream owners (`qqq`, `!index`) because
    // the underlying itself has no engine feed. They are inserted only when
    // an options mark source is configured, after the real feeds exist.
    if let Some(spec) = config.options_mark.clone() {
        let mut map = symbols.write().expect("symbol map lock");
        map.entry(spec.underlying.clone()).or_insert_with(|| {
            Arc::new(SymbolRuntime {
                spec: SymbolSpec {
                    symbol: spec.underlying.clone(),
                    symbol_id: 0,
                    base_asset: spec.underlying_code.clone(),
                    quote_asset: "USD".to_string(),
                },
                shared: Arc::new(Mutex::new(SharedState::default())),
                snapshot_requester: None,
                registration: None,
                synthetic: true,
            })
        });
        map.entry("!index".to_string()).or_insert_with(|| {
            Arc::new(SymbolRuntime {
                spec: SymbolSpec {
                    symbol: "!index".to_string(),
                    symbol_id: 0,
                    base_asset: spec.underlying_code.clone(),
                    quote_asset: "USD".to_string(),
                },
                shared: Arc::new(Mutex::new(SharedState::default())),
                snapshot_requester: None,
                registration: None,
                synthetic: true,
            })
        });
        map.entry("!optionsymbol".to_string()).or_insert_with(|| {
            Arc::new(SymbolRuntime {
                spec: SymbolSpec {
                    symbol: "!optionSymbol".to_string(),
                    symbol_id: 0,
                    base_asset: spec.underlying_code.clone(),
                    quote_asset: "USD".to_string(),
                },
                shared: Arc::new(Mutex::new(SharedState::default())),
                snapshot_requester: None,
                registration: None,
                synthetic: true,
            })
        });
    }

    // All-market synthetic stream owners (`!miniTicker@arr`, `!ticker@arr`)
    // aggregate every non-synthetic runtime once per interval.
    {
        let mut map = symbols.write().expect("symbol map lock");
        for (key, symbol) in [("!miniticker", "!miniticker"), ("!ticker", "!ticker")] {
            map.entry(key.to_string()).or_insert_with(|| {
                Arc::new(SymbolRuntime {
                    spec: SymbolSpec {
                        symbol: symbol.to_string(),
                        symbol_id: 0,
                        base_asset: String::new(),
                        quote_asset: String::new(),
                    },
                    shared: Arc::new(Mutex::new(SharedState::default())),
                    snapshot_requester: None,
                    registration: None,
                    synthetic: true,
                })
            });
        }
    }
    spawn_all_market_task(
        symbols.clone(),
        registry.clone(),
        config.all_market_interval_ms,
        stop_rx.clone(),
        task_health.clone(),
    );

    // Optional perpetual index/mark sources. They are independent of the
    // engine feed: NATS is the primary fan-out, HTTP the synchronous fallback,
    // and one task per symbol writes the latest view and fans out
    // `<symbol>@markPrice` / `@markPrice@1s`.
    for spec in config.mark_sources.clone() {
        let runtime = symbols
            .read()
            .expect("symbol map lock")
            .get(&spec.symbol)
            .cloned();
        if let Some(runtime) = runtime {
            tokio::spawn(crate::mark_source::run(
                spec,
                runtime,
                registry.clone(),
                config.mark_nats_url.clone(),
                mark_history_tx.clone(),
                stop_rx.clone(),
            ));
            continue;
        }
        if !config.discovery.configured() {
            tracing::warn!(symbol = %spec.symbol, "mark source has no configured symbol");
            continue;
        }
        // The symbol may arrive through `MarketDataRegistration` discovery
        // after startup. Wait for its runtime instead of dropping the mark
        // source (the perp target would otherwise lose markPrice until a
        // restart).
        let symbols = symbols.clone();
        let registry = registry.clone();
        let history = mark_history_tx.clone();
        let nats_url = config.mark_nats_url.clone();
        let stop_watch = stop_rx.clone();
        let run_stop = stop_rx.clone();
        tokio::spawn(async move {
            loop {
                if *stop_watch.borrow() {
                    return;
                }
                let runtime = symbols
                    .read()
                    .expect("symbol map lock")
                    .get(&spec.symbol)
                    .cloned();
                if let Some(runtime) = runtime {
                    crate::mark_source::run(spec, runtime, registry, nats_url, history, run_stop)
                        .await;
                    return;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        });
    }

    if let Some(spec) = config.options_mark.clone() {
        tokio::spawn(crate::options_mark::run(
            spec,
            symbols.clone(),
            registry.clone(),
            config.mark_nats_url.clone(),
            stop_rx.clone(),
        ));
    }

    let dynamic_admin = Arc::new(DynamicSymbolAdmin {
        config: config.clone(),
        symbols: symbols.clone(),
        registry: registry.clone(),
        stats: stats.clone(),
        history_tx: history_tx.clone(),
        task_health: task_health.clone(),
        global_stop: stop_rx.clone(),
        configured_ids: configured_symbol_ids.clone(),
        feeds: Arc::new(Mutex::new(HashMap::new())),
        history_control,
        history_lease,
        history_leases: Arc::new(Mutex::new(HashMap::new())),
        history_symbols: history_symbols.clone(),
        history_enabled: config.history.enabled,
        history_read_only: config.history.read_only,
        bootstrap: AtomicBool::new(true),
    });
    let discovery = if config.discovery.enabled {
        let admin: Arc<dyn SymbolAdmin> = dynamic_admin.clone();
        discovery::start(
            config.discovery.clone(),
            admin,
            addr.clone(),
            stop_rx.clone(),
            task_health.clone(),
        )
        .await?
    } else {
        None
    };
    let discovery_state = discovery.as_ref().map(discovery::DiscoveryRuntime::state);
    let lifecycle_discovery = discovery_state.clone();
    if config.options_mark.is_some() {
        tokio::spawn(crate::options_lifecycle::run(
            symbols.clone(),
            lifecycle_discovery,
            registry.clone(),
            stop_rx.clone(),
        ));
    }

    let state = AppState {
        config: config.clone(),
        symbols: symbols.clone(),
        registry,
        stats,
        stop: stop_tx.clone(),
        discovery: discovery_state,
        history: history_store,
        history_catalog,
        history_status,
        history_fence,
        history_lease: history_lease_for_state,
        history_symbols,
        history_queries,
        history_query_slots,
        task_health: task_health.clone(),
    };
    let server = HttpServer::new(move || {
        App::new()
            .app_data(Data::new(state.clone()))
            .service(test_page)
            .service(test_js)
            .service(test_css)
            .service(lightweight_charts)
            .service(info)
            .service(discovery_status)
            .service(health)
            .service(ready)
            .service(history_status_endpoint)
            .service(history_repair)
            .service(metrics)
            .service(klines)
            .service(bars)
            .service(index_price_klines)
            .service(mark_price_klines)
            .service(premium_index)
            .service(rest_depth_v3)
            .service(rest_depth_fapi)
            .service(ws_bare)
            .service(ws_single)
            .service(ws_combined)
            .service(market_stream)
            .service(public_stream)
    })
    .listen(listener)?
    .run();

    let handle = server.handle();
    let server_health = task_health.clone();
    let server_task = tokio::spawn(async move {
        let _guard = server_health.guard("http");
        if let Err(error) = server.await {
            tracing::error!(%error, "market-data HTTP server stopped");
        }
    });

    let failure = task_health.failure_receiver();
    Ok(RunningService {
        addr,
        server: handle,
        stop: stop_tx,
        feeds,
        server_task,
        history,
        discovery,
        dynamic_admin: Some(dynamic_admin),
        task_health,
        failure,
    })
}

fn asset(content_type: &'static str, body: &'static str) -> HttpResponse {
    HttpResponse::Ok()
        .content_type(content_type)
        .insert_header(("Content-Security-Policy", CSP))
        .body(body)
}

#[get("/")]
async fn test_page() -> HttpResponse {
    asset("text/html; charset=utf-8", TEST_PAGE)
}

#[get("/app.js")]
async fn test_js() -> HttpResponse {
    asset("application/javascript; charset=utf-8", TEST_JS)
}

#[get("/app.css")]
async fn test_css() -> HttpResponse {
    asset("text/css; charset=utf-8", TEST_CSS)
}

#[get("/lightweight-charts.js")]
async fn lightweight_charts() -> HttpResponse {
    asset("application/javascript; charset=utf-8", LIGHTWEIGHT_CHARTS)
}

fn option_side_label(right: &str) -> Option<&'static str> {
    match right.trim().to_ascii_lowercase().as_str() {
        "call" | "c" => Some("CALL"),
        "put" | "p" => Some("PUT"),
        _ => None,
    }
}

fn info_payload(state: &AppState) -> serde_json::Value {
    let mut streams: Vec<String> = [
        "bookTicker",
        "trade",
        "depth@100ms",
        "depth@1000ms",
        "depth5@100ms",
        "depth10@100ms",
        "depth20@1000ms",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    for interval in &state.config.bar_intervals_ms {
        streams.push(format!("kline_{}", protocol::kline_label(*interval)));
    }
    if state.config.all_market_interval_ms > 0 {
        streams.extend(["!miniTicker@arr", "!ticker@arr"].map(str::to_string));
    }
    if !state.config.mark_sources.is_empty() {
        streams.extend(["markPrice", "markPrice@1s"].map(str::to_string));
    }
    if state.config.options_mark.is_some() {
        // Per-underlying option marks / index / OI projections. The terminal
        // uses the advertised list to decide whether to subscribe to the
        // published mark instead of polling the BFF.
        streams.extend(
            [
                "optionMarkPrice",
                "optionMarkPrice@batch",
                "optionTicker",
                "optionOpenInterest",
            ]
            .map(str::to_string),
        );
    }
    if state.config.extensions {
        streams.extend(["sweep", "status"].map(str::to_string));
    }
    if state.config.lifecycle {
        streams.push("lifecycle".to_string());
    }
    let symbols: Vec<serde_json::Value> = {
        let map = state.symbols.read().expect("symbol map lock");
        let mut names: Vec<&String> = map.keys().collect();
        names.sort();
        names
            .into_iter()
            .filter_map(|name| {
                let runtime = map.get(name)?;
                if matches!(runtime.spec.symbol.as_str(), "!miniticker" | "!ticker") {
                    return None;
                }
                let (discovery_state, history_ready, registration) = state
                    .discovery
                    .as_ref()
                    .map(|discovery| {
                        let symbol_state = discovery.symbol_state(&runtime.spec.symbol);
                        (
                            symbol_state.as_ref().map(|(state, _)| *state),
                            discovery.history_ready(&runtime.spec.symbol),
                            symbol_state.map(|(_, meta)| meta),
                        )
                    })
                    .unwrap_or((None, None, None));
                let registration = registration.or_else(|| runtime.registration.clone());
                let price_decimals = registration.as_ref().and_then(|meta| meta.price_decimals);
                let price_tick = registration
                    .as_ref()
                    .and_then(|meta| meta.price_tick.clone());
                let quantity_decimals = registration
                    .as_ref()
                    .and_then(|meta| meta.quantity_decimals);
                let quantity_step = registration
                    .as_ref()
                    .and_then(|meta| meta.quantity_step.clone());
                let quote_decimals = registration.as_ref().and_then(|meta| meta.quote_decimals);
                // Feed identity (#63g): `symbol` stays the stream/topic key;
                // `marketDataSymbol` mirrors it, `apiSymbol` maps to the BFF
                // exchangeInfo canonical symbol, `targetId` to the BFF target
                // and `contractId` to the options ledger contract (not the
                // opaque `symbol_id`).
                let feed_symbol = runtime.spec.symbol.clone();
                let target_id = registration
                    .as_ref()
                    .and_then(|meta| meta.target_id.clone())
                    .unwrap_or_else(|| feed_symbol.clone());
                let market_data_symbol = registration
                    .as_ref()
                    .and_then(|meta| meta.market_data_symbol.clone())
                    .unwrap_or_else(|| feed_symbol.clone());
                let api_symbol = registration
                    .as_ref()
                    .and_then(|meta| meta.api_symbol.clone())
                    .or_else(|| {
                        (!runtime.synthetic
                            && registration.as_ref().is_none_or(|meta| {
                                meta.product != crate::discovery::Product::Option
                            }))
                        .then(|| feed_symbol.to_ascii_uppercase())
                    });
                let contract_id = registration.as_ref().and_then(|meta| meta.contract_id);
                let contract = registration
                    .as_ref()
                    .and_then(|meta| meta.contract.as_ref());
                Some(json!({
                    "symbol": runtime.spec.symbol,
                    "symbol_id": runtime.spec.symbol_id,
                    "marketDataSymbol": market_data_symbol,
                    "targetId": target_id,
                    "apiSymbol": api_symbol,
                    "contractId": contract_id,
                    "base_asset": runtime.spec.base_asset,
                    "quote_asset": runtime.spec.quote_asset,
                    "priceDecimals": price_decimals,
                    "price_decimals": price_decimals,
                    "priceTick": price_tick,
                    "price_tick": price_tick,
                    "quantityDecimals": quantity_decimals,
                    "quantity_decimals": quantity_decimals,
                    "quantityStep": quantity_step,
                    "quantity_step": quantity_step,
                    "quoteDecimals": quote_decimals,
                    "quote_decimals": quote_decimals,
                    "underlying": contract.map(|contract| contract.underlying.clone()),
                    "expiryDate": contract.map(|contract| contract.expiry_ts),
                    "strikePrice": contract.and_then(|contract| contract.strike.clone()),
                    "side": contract
                        .and_then(|contract| contract.right.as_deref())
                        .and_then(option_side_label),
                    "multiplier": contract.and_then(|contract| contract.multiplier.clone()),
                    "phase": contract.map(|contract| contract.phase.clone()),
                    "chainRevision": contract.map(|contract| contract.chain_revision),
                    "discovered": registration.is_some(),
                    "state": discovery_state,
                    "history_ready": history_ready,
                    "registration": registration,
                }))
            })
            .collect()
    };
    json!({
        "symbols": symbols,
        "bar_intervals_ms": state.config.bar_intervals_ms,
        "extensions": state.config.extensions,
        "lifecycle": state.config.lifecycle,
        "fast_only": state.config.fast_only,
        "profiles": if state.config.fast_only {
            vec!["fast"]
        } else {
            vec!["fast", "terminal"]
        },
        "streams": streams,
        "mark_sources": state.config.mark_sources,
        "discovery": state.discovery.as_ref().map(|discovery| json!({
            "enabled": discovery.enabled(),
            "cell": discovery.cell(),
            "live": discovery.live_count(),
        })),
    })
}

#[get("/info")]
async fn info(state: Data<AppState>) -> HttpResponse {
    HttpResponse::Ok().json(info_payload(&state))
}

#[get("/discovery/status")]
async fn discovery_status(state: Data<AppState>) -> HttpResponse {
    match state.discovery.as_ref() {
        Some(discovery) => HttpResponse::Ok().json(discovery.status_json()),
        None => HttpResponse::Ok().json(json!({
            "enabled": false,
            "live": 0,
            "symbols": {},
            "quarantined": [],
        })),
    }
}

struct HistoryHealthView {
    json: serde_json::Value,
    ready: bool,
    degraded: bool,
}

/// Summarizes store breaker state, writer lag/drop counters and readiness.
fn history_health(state: &AppState) -> Option<HistoryHealthView> {
    let config = &state.config.history;
    if !config.enabled {
        return None;
    }
    let store_health = state.history.as_ref().map(|store| store.health());
    let progress = state
        .history_status
        .as_ref()
        .map(HistoryStatus::snapshot)
        .unwrap_or_default();
    let lagging_symbols = progress.values().filter(|value| value.lagging).count() as u64;
    let blocked_windows: u64 = progress
        .values()
        .map(|value| value.blocked_windows as u64)
        .sum();
    let pending_rows: u64 = progress
        .values()
        .map(|value| value.pending_rows as u64)
        .sum();
    let input_incomplete_symbols = progress
        .values()
        .filter(|value| value.input_incomplete)
        .count() as u64;
    let max_seal_lag_us = progress
        .values()
        .map(|value| {
            value
                .observed_watermark_us
                .saturating_sub(value.durable_sealed_through_us)
        })
        .max()
        .unwrap_or(0);
    let max_seal_lag_ms = max_seal_lag_us / 1_000;
    let seal_lag_exceeded = max_seal_lag_us > config.max_seal_lag_secs.saturating_mul(1_000_000);
    let dropped_events = state
        .stats
        .history_dropped_events
        .load(std::sync::atomic::Ordering::Relaxed);
    let watermark_drops = state
        .stats
        .history_watermark_drops
        .load(std::sync::atomic::Ordering::Relaxed);
    let dropped_rows = state
        .stats
        .history_dropped_rows
        .load(std::sync::atomic::Ordering::Relaxed);
    let recovered_windows = state
        .stats
        .history_recovered_windows
        .load(std::sync::atomic::Ordering::Relaxed);
    let gaps_detected = state
        .stats
        .history_gaps_detected
        .load(std::sync::atomic::Ordering::Relaxed);
    let store_available = store_health
        .as_ref()
        .is_some_and(|store_state| store_state.available);
    let circuit_open = store_health
        .as_ref()
        .is_some_and(|store_state| store_state.circuit_open);
    let store_degraded = !store_available
        || store_health
            .as_ref()
            .is_some_and(|store_state| store_state.consecutive_failures > 0);
    let writer_degraded = !config.read_only
        && (blocked_windows > 0
            || input_incomplete_symbols > 0
            || seal_lag_exceeded
            || dropped_events > 0);
    let history_ready = store_available && (config.read_only || !writer_degraded);
    let degraded = store_degraded || writer_degraded;
    let summary = json!({
        "enabled": true,
        "read_only": config.read_only,
        "ready": history_ready,
        "degraded": degraded,
        "store": store_health,
        "store_available": store_available,
        "circuit_open": circuit_open,
        "writer": {
            "symbols": progress.len(),
            "lagging_symbols": lagging_symbols,
            "blocked_windows": blocked_windows,
            "pending_rows": pending_rows,
            "input_incomplete_symbols": input_incomplete_symbols,
            "max_seal_lag_ms": max_seal_lag_ms,
            "max_seal_lag_limit_ms": config.max_seal_lag_secs.saturating_mul(1_000),
            "seal_lag_exceeded": seal_lag_exceeded,
        },
        "dropped_events": dropped_events,
        "watermark_drops": watermark_drops,
        "dropped_rows": dropped_rows,
        "recovered_windows": recovered_windows,
        "gaps_detected": gaps_detected,
    });
    Some(HistoryHealthView {
        json: summary,
        ready: history_ready,
        degraded,
    })
}

#[get("/health")]
async fn health(state: Data<AppState>) -> HttpResponse {
    let tasks = state.task_health.snapshot();
    let tasks_healthy = state.task_health.healthy();
    let history = history_health(state.get_ref());
    let history_degraded = history.as_ref().is_some_and(|view| view.degraded);
    // Liveness stays 200 while tasks run so a TDengine outage keeps the
    // writer spooling instead of crash-looping the pod; the JSON status and
    // /ready surface the degradation.
    let status = if tasks_healthy {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let degraded = !tasks_healthy || history_degraded;
    let mut body = json!({
        "status": if degraded { "degraded" } else { "ok" },
        "tasks": tasks,
    });
    if let Some(history) = history {
        body["history"] = history.json;
    }
    HttpResponse::build(status).json(body)
}

fn ready_payload(state: &AppState) -> (StatusCode, serde_json::Value) {
    let tasks = state.task_health.snapshot();
    let tasks_healthy = state.task_health.healthy();
    let names: Vec<String> = state
        .symbols
        .read()
        .expect("symbol map lock")
        .keys()
        .cloned()
        .collect();
    let registry_counts: HashMap<String, (u64, u64)> = {
        let registry = state.registry.lock().expect("registry lock");
        names
            .iter()
            .map(|name| {
                (
                    name.clone(),
                    (
                        registry.symbol_streams(name),
                        registry.symbol_subscriptions(name),
                    ),
                )
            })
            .collect()
    };
    let mut symbols = serde_json::Map::new();
    let mut configured_ready = tasks_healthy;
    let history_progress = state
        .history_status
        .as_ref()
        .map(HistoryStatus::snapshot)
        .unwrap_or_default();
    let mut discovered_count = 0usize;
    {
        let map = state.symbols.read().expect("symbol map lock");
        for (name, runtime) in map.iter() {
            let shared = runtime.shared.lock().expect("state lock");
            let symbol_ready = shared.ready();
            let discovered = runtime.registration.is_some();
            if discovered {
                discovered_count += 1;
            } else if !runtime.synthetic {
                // A static `--symbol` is a deployment contract; a discovered
                // symbol is reported per symbol and never fails the process.
                // Synthetic stream owners (options underlying, `!index`) have
                // no engine feed and must not gate readiness.
                configured_ready &= symbol_ready;
            }
            let discovery_state = state
                .discovery
                .as_ref()
                .and_then(|discovery| discovery.symbol_state(&runtime.spec.symbol))
                .map(|(state, _)| state);
            let history_ready = state
                .discovery
                .as_ref()
                .and_then(|discovery| discovery.history_ready(&runtime.spec.symbol));
            let discovery_reason = state
                .discovery
                .as_ref()
                .and_then(|discovery| discovery.feed_quarantine_reason(&runtime.spec.symbol));
            let semantic_error = shared.semantic_error.clone();
            let quarantine_reason = semantic_error.clone().or(discovery_reason);
            let quarantined = matches!(
                discovery_state,
                Some(crate::discovery::SymbolState::Quarantined)
            ) || semantic_error.is_some();
            let progress = history_progress.get(name);
            let (streams, subscribers) = registry_counts.get(name).copied().unwrap_or((0, 0));
            symbols.insert(
                name.clone(),
                json!({
                    "symbol_id": runtime.spec.symbol_id,
                    "synthetic": runtime.synthetic,
                    "ready": symbol_ready && !quarantined,
                    "discovered": discovered,
                    "state": discovery_state,
                    "quarantined": quarantined,
                    "quarantine_reason": quarantine_reason,
                    "history_ready": if quarantined { Some(false) } else { history_ready },
                    "snapshot_seen": shared.snapshot_seen,
                    "source_generation": shared.source_generation,
                    "source_ready": shared.source_ready,
                    "depth_stale": shared.depth_stale,
                    "semantic_error": shared.semantic_error.as_deref(),
                    "heartbeat_fresh": shared
                        .heartbeat_deadline
                        .is_some_and(|deadline| std::time::Instant::now() <= deadline),
                    "last_ts_ms": shared.last_ts_ms,
                    "event_watermark_ms": shared.event_watermark_ms,
                    "streams": streams,
                    "subscribers": subscribers,
                    "history": progress,
                    "mark": shared.mark_price.as_ref().map(|mark| json!({
                        "healthy": mark.healthy,
                        "ts_ms": mark.timestamp_ms,
                        "mark": mark.mark,
                        "index": mark.index,
                    })),
                    "epoch": shared.epoch,
                    "leader_id": shared.leader_id,
                }),
            );
        }
    }
    let quarantine_records = state
        .discovery
        .as_ref()
        .map(|discovery| discovery.quarantine_records())
        .unwrap_or_default();
    let quarantine_placeholders: Vec<Value> = quarantine_records
        .iter()
        .filter(|record| !symbols.contains_key(&record.symbol))
        .map(|record| {
            json!({
                "symbol": record.symbol,
                "ready": false,
                "discovered": true,
                "synthetic": false,
                "state": "quarantined",
                "quarantined": true,
                "quarantine_reason": record.reason,
                "quarantine_attempts": record.attempts,
                "quarantine_retryable": record.retryable,
                "next_retry_ms": record.next_retry_ms,
                "history_ready": false,
                "registration_id": record.registration_id,
                "symbol_id": record.symbol_id,
                "family": record.family,
                "product": record.product.label(),
                "snapshot_seen": false,
                "source_generation": 0,
                "source_ready": false,
                "depth_stale": true,
                "semantic_error": Value::Null,
                "heartbeat_fresh": false,
                "last_ts_ms": 0,
                "event_watermark_ms": 0,
                "streams": 0,
                "subscribers": 0,
                "history": Value::Null,
                "mark": Value::Null,
                "epoch": 0,
                "leader_id": Value::Null,
            })
        })
        .collect();
    for placeholder in quarantine_placeholders {
        if let Some(symbol) = placeholder["symbol"].as_str() {
            symbols.insert(symbol.to_string(), placeholder);
        }
    }
    let quarantine_count = quarantine_records.len();
    // A discovery-only deployment is ready once a transport is connected and
    // at least one registration has been accepted. Static deployments ignore
    // per-symbol discovery state.
    let discovery_ready = match state.discovery.as_ref() {
        Some(discovery) if discovered_count == 0 => {
            discovery.transport_ready() && discovery.live_count() > 0
        }
        _ => true,
    };
    let history = history_health(state);
    let history_ready = history.as_ref().is_none_or(|view| view.ready);
    let all_ready = configured_ready && discovery_ready && history_ready;
    let status = if all_ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let mut body = json!({
        "ready": all_ready,
        "tasks_healthy": tasks_healthy,
        "tasks": tasks,
        "discovery": state.discovery.as_ref().map(|discovery| json!({
            "enabled": discovery.enabled(),
            "transport_ready": discovery.transport_ready(),
            "live": discovery.live_count(),
            "quarantined": quarantine_count,
            "quarantine_recovered_total": discovery.quarantine_recovered_total(),
        })),
        "quarantined": quarantine_records,
        "symbols": symbols,
    });
    if let Some(history) = history {
        body["history"] = history.json;
    }
    (status, body)
}

#[get("/ready")]
async fn ready(state: Data<AppState>) -> HttpResponse {
    let (status, body) = ready_payload(&state);
    HttpResponse::build(status).json(body)
}

/// Explicit, audited history repair. Closes only exact open gaps covered by
/// the supplied authoritative input; a partial overlap or missing input is
/// rejected and the gaps stay open.
#[post("/history/repair")]
async fn history_repair(state: Data<AppState>, body: web::Json<RepairRequest>) -> HttpResponse {
    let Some(store) = state.history.as_ref() else {
        return HttpResponse::NotFound().json(json!({"error": "historical store disabled"}));
    };
    if state.history_status.is_none() {
        return HttpResponse::Conflict().json(json!({
            "error": "history repair requires the writable history writer"
        }));
    }
    let mut request = match repair::normalize_request(body.into_inner()) {
        Ok(request) => request,
        Err(error) => {
            return HttpResponse::BadRequest().json(json!({"error": error.to_string()}));
        }
    };
    let Some(spec) = resolve_history_symbol(state.get_ref(), &request.symbol) else {
        return HttpResponse::BadRequest().json(json!({"error": "unknown history symbol"}));
    };
    request.symbol = spec.symbol;
    if let Some(lease) = state.history_lease.clone()
        && !lease.owns(&request.symbol).await
    {
        return HttpResponse::Conflict().json(json!({
            "error": "this history instance does not hold the symbol Lease"
        }));
    }
    if state.history_fence == 0 {
        return HttpResponse::Conflict()
            .json(json!({"error": "history writer fence is unavailable"}));
    }
    let spool_root = std::path::Path::new(&state.config.history.spool_dir);
    match repair::execute_repair(store, request, spool_root, state.history_fence).await {
        Ok(report) => HttpResponse::Ok().json(report),
        Err(RepairError::Invalid(message)) => {
            HttpResponse::BadRequest().json(json!({"error": message}))
        }
        Err(RepairError::Conflict(message)) => {
            HttpResponse::Conflict().json(json!({"error": message}))
        }
        Err(RepairError::Store(message)) => {
            tracing::warn!(%message, "history repair store failure");
            HttpResponse::ServiceUnavailable().json(json!({"error": message}))
        }
    }
}

/// Durable history progress, separated from feed heartbeat liveness. A writer
/// reports its local pending/blocked frontier; a read-only instance compares
/// the persisted frontier with the deterministic feed watermark.
#[get("/history/status")]
async fn history_status_endpoint(state: Data<AppState>) -> HttpResponse {
    let Some(store) = state.history.as_ref() else {
        return HttpResponse::NotFound().json(json!({"error": "historical store disabled"}));
    };
    let mut local = state
        .history_status
        .as_ref()
        .map(HistoryStatus::snapshot)
        .unwrap_or_default();
    let mut symbols = serde_json::Map::new();
    let seal_lag_ms = state.config.history.seal_lag_ms;
    let history_symbols: Vec<SymbolSpec> = state
        .history_symbols
        .read()
        .expect("history symbol lock")
        .values()
        .cloned()
        .collect();
    for spec in &history_symbols {
        let durable = match state::read_state(store, &spec.symbol).await {
            Ok(value) => value.unwrap_or_default(),
            Err(error) => {
                tracing::error!(%error, symbol = %spec.symbol, "history status state read failed");
                return HttpResponse::ServiceUnavailable()
                    .json(json!({"error": "store unavailable"}));
            }
        };
        // A read-only instance has no writer progress, so the durable gap table
        // is the only evidence that inputs were lost. Never report
        // authoritative finality over an open hole. Status is per symbol, so
        // interval-scoped notices with the same range are shown once.
        let open_gaps: Vec<(u64, u64)> = match state::load_gaps(store, &spec.symbol).await {
            Ok(gaps) => gaps
                .into_iter()
                .filter(|gap| gap.open)
                .map(|gap| (gap.start_us, gap.end_us))
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect(),
            Err(error) => {
                tracing::error!(%error, symbol = %spec.symbol, "history status gap read failed");
                return HttpResponse::ServiceUnavailable()
                    .json(json!({"error": "store unavailable"}));
            }
        };
        let durable_incomplete = !open_gaps.is_empty();
        let progress = local.remove(&spec.symbol);
        let runtime = state
            .symbols
            .read()
            .expect("symbol map lock")
            .get(&spec.symbol.to_lowercase())
            .cloned();
        let (event_watermark_ms, feed_stale, heartbeat_fresh) = runtime
            .map(|runtime| {
                let shared = runtime.shared.lock().expect("state lock");
                (
                    shared.event_watermark_ms,
                    shared.depth_stale,
                    shared
                        .heartbeat_deadline
                        .is_some_and(|deadline| std::time::Instant::now() <= deadline),
                )
            })
            .unwrap_or((0, true, false));
        let observed_watermark_us =
            progress
                .as_ref()
                .map_or(event_watermark_ms.saturating_mul(1_000), |value| {
                    value
                        .observed_watermark_us
                        .max(event_watermark_ms.saturating_mul(1_000))
                });
        let expected_sealed_us =
            observed_watermark_us.saturating_sub(seal_lag_ms.saturating_mul(1_000));
        let writer_lagging = progress.as_ref().is_some_and(|value| {
            value.lagging || value.blocked_windows > 0 || value.input_incomplete
        });
        let input_incomplete = progress
            .as_ref()
            .is_some_and(|value| value.input_incomplete)
            || durable_incomplete;
        let lagging =
            writer_lagging || durable_incomplete || expected_sealed_us > durable.sealed_through_us;
        let sealed_through_us =
            effective_sealed_through(durable.sealed_through_us, progress.as_ref());
        symbols.insert(
            spec.symbol.clone(),
            json!({
                "event_watermark_ms": event_watermark_ms,
                "observed_watermark_us": observed_watermark_us,
                "sealed_through_us": sealed_through_us,
                "durable_cursor": [durable.last_log, durable.last_ord],
                "revision": durable.revision,
                "feed_stale": feed_stale,
                "heartbeat_fresh": heartbeat_fresh,
                "input_incomplete": input_incomplete,
                "open_gap_count": open_gaps.len(),
                "open_gaps": open_gaps
                    .iter()
                    .take(16)
                    .map(|(start, end)| json!([start, end]))
                    .collect::<Vec<_>>(),
                "lagging": lagging,
                "authoritative_finality": !lagging
                    && (observed_watermark_us > 0 || durable.sealed_through_us > 0),
                "writer": progress,
            }),
        );
    }
    HttpResponse::Ok().json(json!({"symbols": symbols}))
}

fn effective_sealed_through(
    durable_us: u64,
    progress: Option<&crate::history::runtime::HistorySymbolStatus>,
) -> u64 {
    progress
        .filter(|value| value.lagging)
        .map_or(durable_us, |value| {
            durable_us.min(value.durable_sealed_through_us)
        })
}

#[get("/metrics")]
async fn metrics(state: Data<AppState>) -> HttpResponse {
    // Snapshot names before taking the registry lock; never nest one std lock
    // inside another on an Actix worker.
    let names: Vec<String> = state
        .symbols
        .read()
        .expect("symbol map lock")
        .keys()
        .cloned()
        .collect();
    let (mut body, registry_counts) = {
        let registry = state.registry.lock().expect("registry lock");
        let body = state.stats.metrics_json(&registry);
        let counts = names
            .iter()
            .map(|name| {
                (
                    name.clone(),
                    registry.symbol_streams(name),
                    registry.symbol_subscriptions(name),
                )
            })
            .collect::<Vec<_>>();
        (body, counts)
    };
    if let Some(discovery) = &state.discovery {
        body["discovery"] = discovery.metrics_json();
    }
    if let Some(history) = history_health(state.get_ref()) {
        body["history"] = history.json;
    }
    let mut symbols = serde_json::Map::new();
    let history_progress = state
        .history_status
        .as_ref()
        .map(HistoryStatus::snapshot)
        .unwrap_or_default();
    for (name, streams, subscribers) in registry_counts {
        let runtime = state
            .symbols
            .read()
            .expect("symbol map lock")
            .get(&name)
            .cloned();
        let Some(runtime) = runtime else {
            continue;
        };
        let shared = runtime.shared.lock().expect("state lock");
        let discovery_state = state
            .discovery
            .as_ref()
            .and_then(|discovery| discovery.symbol_state(&runtime.spec.symbol))
            .map(|(state, _)| state);
        let discovery_reason = state
            .discovery
            .as_ref()
            .and_then(|discovery| discovery.feed_quarantine_reason(&runtime.spec.symbol));
        let quarantine_reason = shared.semantic_error.clone().or(discovery_reason);
        let quarantined = matches!(
            discovery_state,
            Some(crate::discovery::SymbolState::Quarantined)
        ) || shared.semantic_error.is_some();
        symbols.insert(
            name.clone(),
            json!({
                "symbol_id": runtime.spec.symbol_id,
                "synthetic": runtime.synthetic,
                "ready": shared.ready() && !quarantined,
                "discovered": runtime.registration.is_some(),
                "state": discovery_state,
                "quarantined": quarantined,
                "quarantine_reason": quarantine_reason,
                "registration_id": runtime.registration.as_ref().map(|meta| &meta.registration_id),
                "snapshot_seen": shared.snapshot_seen,
                "source_generation": shared.source_generation,
                "source_ready": shared.source_ready,
                "depth_stale": shared.depth_stale,
                "last_ts_ms": shared.last_ts_ms,
                "event_watermark_ms": shared.event_watermark_ms,
                "history": history_progress.get(&name),
                "mark": shared.mark_price.as_ref().map(|mark| json!({
                    "healthy": mark.healthy,
                    "ts_ms": mark.timestamp_ms,
                    "mark": mark.mark,
                    "index": mark.index,
                    "funding_rate": mark.funding_rate,
                    "next_funding_ms": mark.next_funding_ms,
                })),
                "streams": streams,
                "subscribers": subscribers,
            }),
        );
    }
    if let Some(discovery) = state.discovery.as_ref() {
        for record in discovery.quarantine_records() {
            symbols.entry(record.symbol.clone()).or_insert_with(|| {
                json!({
                    "symbol_id": record.symbol_id,
                    "synthetic": false,
                    "ready": false,
                    "discovered": true,
                    "state": "quarantined",
                    "quarantined": true,
                    "quarantine_reason": record.reason,
                    "quarantine_attempts": record.attempts,
                    "quarantine_retryable": record.retryable,
                    "next_retry_ms": record.next_retry_ms,
                    "registration_id": record.registration_id,
                    "family": record.family,
                    "product": record.product.label(),
                    "snapshot_seen": false,
                    "source_generation": 0,
                    "source_ready": false,
                    "depth_stale": true,
                    "last_ts_ms": 0,
                    "event_watermark_ms": 0,
                    "streams": 0,
                    "subscribers": 0,
                })
            });
        }
    }
    body["symbols"] = Value::Object(symbols);
    HttpResponse::Ok().json(body)
}

fn resolve_history_symbol(state: &AppState, name: &str) -> Option<SymbolSpec> {
    if let Some(spec) = state.config.symbol(name) {
        return Some(spec.clone());
    }
    state
        .history_symbols
        .read()
        .expect("history symbol lock")
        .get(&name.to_ascii_lowercase())
        .cloned()
}

#[derive(Debug, Deserialize)]
struct KlinesQuery {
    symbol: String,
    interval: String,
    #[serde(rename = "startTime")]
    start_time: Option<u64>,
    #[serde(rename = "endTime")]
    end_time: Option<u64>,
    limit: Option<usize>,
    #[serde(rename = "timeZone")]
    time_zone: Option<String>,
}

/// Validates a historical interval without touching the store. The stream
/// protocol accepts arbitrary positive millisecond windows, but TDengine can
/// only serve the materialized series and the explicit rollup windows.
fn parse_history_interval(label: &str) -> Result<u64, &'static str> {
    let interval_ms = protocol::parse_kline_interval(label).ok_or("invalid interval")?;
    // Week/month anchors are phase P5; answering them from a fixed-width grid
    // would silently produce wrong windows.
    if interval_ms >= 604_800_000 {
        return Err("1w/1M are not implemented by the historical store yet");
    }
    if !is_materialized(interval_ms) && tdengine_interval(interval_ms).is_none() {
        return Err("invalid interval");
    }
    Ok(interval_ms)
}

async fn global_rollup_source(
    catalog: &HistoryCatalog,
    target_ms: u64,
    symbol: &str,
) -> io::Result<u64> {
    if is_materialized(target_ms) {
        return Ok(target_ms);
    }
    if query::rollup_source_interval(target_ms) != FIVE_MIN_MS {
        return Ok(MIN_MS);
    }
    // The newest row answers both "does the 5m table have data?" and "which
    // source is newer?", so probe both frontiers concurrently instead of
    // running has_bars and then two sequential latest-bar queries.
    let (five, minute) = tokio::join!(
        catalog.latest_bar(FIVE_MIN_MS, symbol),
        catalog.latest_bar(MIN_MS, symbol),
    );
    Ok(match (five?, minute?) {
        (Some(five), Some(minute)) if minute.seq > five.seq => MIN_MS,
        (Some(_), _) => FIVE_MIN_MS,
        (None, _) => MIN_MS,
    })
}

/// Selects one rollup source for the whole bounded request. A 5m table with
/// only an old prefix must not hide newer 1m children, and an empty successful
/// probe remains distinct from a failed query.
async fn range_rollup_source(
    slots: &Arc<tokio::sync::Semaphore>,
    store: &HistoryStore,
    target_ms: u64,
    symbol: &str,
    from_us: u64,
    to_us: u64,
) -> io::Result<u64> {
    query::rollup_source_for_range(slots, store, target_ms, symbol, from_us, to_us).await
}

fn retention_gone_response(keep_days: u64) -> HttpResponse {
    HttpResponse::Gone()
        .insert_header(("Retry-After", "60"))
        .insert_header(("X-Bar-Retention-Days", keep_days.to_string()))
        .json(json!({"error": "requested range is outside verified retention"}))
}

/// Classifies only wholly expired ranges. A range wholly before the first
/// stored event keeps the documented pre-listing empty response.
async fn retention_gone(
    catalog: &HistoryCatalog,
    durable: &state::BarState,
    start_ms: u64,
    end_exclusive_ms: u64,
) -> io::Result<Option<HttpResponse>> {
    if end_exclusive_ms <= start_ms {
        return Ok(None);
    }
    let retention = catalog.retention().await?;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let boundary_ms = retention.boundary_ms(now_ms);
    let pre_listing =
        durable.first_ts_us > 0 && end_exclusive_ms <= durable.first_ts_us.saturating_div(1_000);
    Ok((end_exclusive_ms <= boundary_ms && !pre_listing)
        .then(|| retention_gone_response(retention.keep_days)))
}

/// Binance-compatible `GET /klines`, served from TDengine rather than from a
/// process-local ring. A reader that joins mid-day therefore sees the morning.
#[get("/klines")]
async fn klines(state: Data<AppState>, params: web::Query<KlinesQuery>) -> HttpResponse {
    let Some(spec) = resolve_history_symbol(state.get_ref(), &params.symbol) else {
        return HttpResponse::BadRequest().json(json!({"error": -1121, "msg": "invalid symbol"}));
    };
    let interval_ms = match parse_history_interval(&params.interval) {
        Ok(interval_ms) => interval_ms,
        Err(message) => {
            return HttpResponse::BadRequest().json(json!({"error": -1120, "msg": message}));
        }
    };
    if params
        .time_zone
        .as_deref()
        .is_some_and(|tz| tz != "0" && tz != "UTC" && tz != "00:00")
    {
        return HttpResponse::BadRequest().json(json!({
            "error": -1124,
            "msg": "timeZone anchoring is not implemented by the historical store yet"
        }));
    }
    let Some(store) = state.history.as_ref() else {
        return HttpResponse::NotFound().json(json!({"error": "historical store disabled"}));
    };
    let Some(catalog) = state.history_catalog.as_ref() else {
        return HttpResponse::NotFound().json(json!({"error": "historical store disabled"}));
    };
    let slots = &state.history_query_slots;
    let Ok(_permit) = state.history_queries.clone().try_acquire_owned() else {
        return HttpResponse::TooManyRequests()
            .insert_header(("Retry-After", "1"))
            .json(json!({"error": -1003, "msg": "query capacity exhausted; retry"}));
    };
    let limit = params.limit.unwrap_or(500).clamp(1, 1_000);
    let progress = state
        .history_status
        .as_ref()
        .map(HistoryStatus::snapshot)
        .unwrap_or_default();
    // The durable catalog and the rollup-source probe are independent; run
    // them together instead of paying two serial TDengine round trips. An
    // explicit range uses range_rollup_source, so skip the global probe.
    let has_range = params.start_time.is_some() || params.end_time.is_some();
    let (durable, default_source) = tokio::join!(
        with_query_slot(slots, state::read_state(store, &spec.symbol)),
        async {
            if has_range {
                Ok(MIN_MS)
            } else {
                global_rollup_source(catalog, interval_ms, &spec.symbol).await
            }
        },
    );
    let durable = match durable {
        Ok(value) => value.unwrap_or_default(),
        Err(error) => {
            tracing::error!(%error, symbol = %spec.symbol, "kline state read failed");
            return HttpResponse::ServiceUnavailable().json(json!({"error": "store unavailable"}));
        }
    };
    let sealed_through_ms =
        effective_sealed_through(durable.sealed_through_us, progress.get(&spec.symbol)) / 1_000;
    let revision = durable.revision;
    let default_source = match default_source {
        Ok(source) => source,
        Err(error) => {
            tracing::error!(%error, "historical source probe failed");
            return HttpResponse::ServiceUnavailable().json(json!({"error": "store unavailable"}));
        }
    };
    let align = |value: u64| value / interval_ms * interval_ms;
    let mut next_open_ms: Option<u64> = None;

    let (start_ms, end_ms) = match (params.start_time, params.end_time) {
        (Some(start), Some(end)) => {
            let start = align(start);
            let requested_end = align(end.max(start));
            // Bound the scan to the requested page. Without this, a wide
            // startTime/endTime range materializes the whole retained table
            // before `klines` slices it down to `limit` rows.
            let end = requested_end
                .min(start.saturating_add(interval_ms.saturating_mul(limit as u64 - 1)));
            if end < requested_end {
                next_open_ms = Some(end.saturating_add(interval_ms));
            }
            (start, end)
        }
        (Some(start), None) => {
            let start = align(start);
            let end = start.saturating_add(interval_ms.saturating_mul(limit as u64 - 1));
            next_open_ms = Some(end.saturating_add(interval_ms));
            (start, end)
        }
        (None, Some(end)) => {
            let end = align(end);
            (end.saturating_sub(interval_ms * (limit as u64 - 1)), end)
        }
        (None, None) => match catalog.last_ts(default_source, &spec.symbol).await {
            Ok(Some(last_us)) => {
                let end = align(last_us / 1_000);
                (end.saturating_sub(interval_ms * (limit as u64 - 1)), end)
            }
            Ok(None) => (0, 0),
            Err(error) => {
                tracing::error!(%error, "historical last-timestamp query failed");
                return HttpResponse::ServiceUnavailable()
                    .json(json!({"error": "store unavailable"}));
            }
        },
    };

    if start_ms == 0 && end_ms == 0
        || (durable.first_ts_us > 0
            && end_ms.saturating_add(interval_ms) <= durable.first_ts_us.saturating_div(1_000))
    {
        return HttpResponse::Ok()
            .insert_header(("X-Bar-Schema", "1"))
            .insert_header(("X-Bar-Sealed-Through", sealed_through_ms.to_string()))
            .insert_header(("X-Bar-Revision", revision.to_string()))
            .json(Vec::<Value>::new());
    }
    let from_us = start_ms.saturating_mul(1_000);
    let to_us = end_ms.saturating_add(interval_ms).saturating_mul(1_000);
    // Gap, source-coverage and retention checks are independent: pipeline
    // them so the slowest one bounds the request instead of their sum.
    let (gaps, source_interval, retention) = tokio::join!(
        with_query_slot(
            slots,
            open_gaps(store, &spec.symbol, interval_ms, from_us, to_us)
        ),
        async {
            if has_range {
                range_rollup_source(slots, store, interval_ms, &spec.symbol, from_us, to_us).await
            } else {
                Ok(default_source)
            }
        },
        retention_gone(
            catalog,
            &durable,
            start_ms,
            end_ms.saturating_add(interval_ms),
        ),
    );
    let gaps = match gaps {
        Ok(gaps) => gaps,
        Err(error) => {
            tracing::error!(%error, symbol = %spec.symbol, "bar_gaps read failed");
            return HttpResponse::ServiceUnavailable().json(json!({"error": "store unavailable"}));
        }
    };
    let source_interval = match source_interval {
        Ok(source) => source,
        Err(error) => {
            tracing::error!(%error, "historical range-coverage probe failed");
            return HttpResponse::ServiceUnavailable().json(json!({"error": "store unavailable"}));
        }
    };
    match retention {
        Ok(Some(response)) => return response,
        Ok(None) => {}
        Err(error) => {
            tracing::error!(%error, "verified retention query failed");
            return HttpResponse::ServiceUnavailable().json(json!({"error": "store unavailable"}));
        }
    }
    // The page query and the previous-close carry-in are independent. Use
    // `try_join!` so an early failure cancels the slow sibling instead of
    // holding the request (and a query slot) until it finishes.
    let rows = with_query_slot(slots, async {
        if is_materialized(interval_ms) {
            store
                .bars_limited(interval_ms, &spec.symbol, from_us, to_us, limit)
                .await
        } else {
            store
                .rollup(interval_ms, source_interval, &spec.symbol, from_us, to_us)
                .await
        }
    });
    let initial_close = with_query_slot(
        slots,
        store.previous_close(
            source_interval,
            &spec.symbol,
            start_ms.saturating_mul(1_000),
        ),
    );
    let (rows, initial_close) = match tokio::try_join!(
        async {
            rows.await
                .map_err(|error| ("historical kline query failed", error))
        },
        async {
            initial_close
                .await
                .map_err(|error| ("historical previous-close lookup failed", error))
        },
    ) {
        Ok(values) => values,
        Err((message, error)) => {
            tracing::error!(%error, interval_ms, "{}", message);
            return HttpResponse::ServiceUnavailable().json(json!({"error": "store unavailable"}));
        }
    };
    let window = KlineWindow {
        start_ms,
        end_ms,
        limit,
        sealed_through_ms,
        initial_close,
    };
    let kline_rows = query::klines(rows, interval_ms, &window);
    let etag = format!("\"{revision}-{sealed_through_ms}\"");
    let mut response = HttpResponse::Ok();
    response.insert_header(("X-Bar-Schema", "1"));
    response.insert_header(("X-Bar-Sealed-Through", sealed_through_ms.to_string()));
    response.insert_header(("X-Bar-Revision", revision.to_string()));
    response.insert_header(("ETag", etag));
    if let Some(next) = next_open_ms {
        response.insert_header(("X-Bar-Next", next.to_string()));
    }
    if !gaps.is_empty() {
        // Binance clients still receive the dense array; the additive header
        // is the only signal that a hole was smoothed over.
        response.insert_header(("X-Bar-Open-Gaps", gap_header(&gaps)));
    }
    response.json(kline_rows)
}

#[derive(Debug, Deserialize)]
struct PriceKlinesQuery {
    /// Binance `markPriceKlines` identifies the contract by symbol.
    symbol: Option<String>,
    /// Binance `indexPriceKlines` identifies the underlying by pair, e.g.
    /// `BTCUSDT`. Accepted as an alias for the public symbol.
    pair: Option<String>,
    interval: String,
    #[serde(rename = "startTime")]
    start_time: Option<u64>,
    #[serde(rename = "endTime")]
    end_time: Option<u64>,
    limit: Option<usize>,
}

/// Binance-compatible `GET /fapi/v1/indexPriceKlines`.
#[get("/fapi/v1/indexPriceKlines")]
async fn index_price_klines(
    state: Data<AppState>,
    params: web::Query<PriceKlinesQuery>,
) -> HttpResponse {
    price_klines(state.get_ref(), params.into_inner(), PriceKind::Index).await
}

/// Binance-compatible `GET /fapi/v1/markPriceKlines`.
#[get("/fapi/v1/markPriceKlines")]
async fn mark_price_klines(
    state: Data<AppState>,
    params: web::Query<PriceKlinesQuery>,
) -> HttpResponse {
    price_klines(state.get_ref(), params.into_inner(), PriceKind::Mark).await
}

/// Resolves a price-kline request. Binance's index endpoint uses `pair`
/// (`BTCUSDT`) while the mark endpoint uses the public `symbol`
/// (`btcusdt-perp`); accept either so both shapes work.
fn resolve_price_symbol<'a>(
    config: &'a Config,
    params: &PriceKlinesQuery,
) -> Option<&'a SymbolSpec> {
    if let Some(symbol) = params.symbol.as_deref() {
        return config.symbol(symbol);
    }
    let pair = params.pair.as_deref()?.trim();
    let mut fallback = None;
    for spec in &config.symbols {
        let matches = spec.symbol.eq_ignore_ascii_case(pair)
            || format!("{}{}", spec.base_asset, spec.quote_asset).eq_ignore_ascii_case(pair);
        if !matches {
            continue;
        }
        // A shared service can list a spot pair and a perpetual contract for
        // the same underlying. Price klines belong to the mark-enabled
        // contract; keep the first match only as a fallback.
        if config
            .mark_sources
            .iter()
            .any(|source| source.symbol.eq_ignore_ascii_case(&spec.symbol))
        {
            return Some(spec);
        }
        fallback.get_or_insert(spec);
    }
    fallback
}

/// Aggregated public index/mark OHLC rows from the durable tick table.
///
/// The rows are sparse: windows with no observation are omitted instead of
/// being filled from a stale close, because a mark-history hole usually means
/// the collector was down, not that the price was flat.
async fn price_klines(state: &AppState, params: PriceKlinesQuery, kind: PriceKind) -> HttpResponse {
    let Some(spec) = resolve_price_symbol(&state.config, &params) else {
        return HttpResponse::BadRequest().json(json!({"error": -1121, "msg": "invalid symbol"}));
    };
    let interval_ms = match parse_history_interval(&params.interval) {
        Ok(interval_ms) => interval_ms,
        Err(message) => {
            return HttpResponse::BadRequest().json(json!({"error": -1120, "msg": message}));
        }
    };
    let Some(store) = state.history.as_ref() else {
        return HttpResponse::NotFound().json(json!({"error": "historical store disabled"}));
    };
    let Ok(_permit) = state.history_queries.clone().try_acquire_owned() else {
        return HttpResponse::TooManyRequests()
            .insert_header(("Retry-After", "1"))
            .json(json!({"error": -1003, "msg": "query capacity exhausted; retry"}));
    };
    let limit = params.limit.unwrap_or(500).clamp(1, 1_500);
    let align = |value: u64| value / interval_ms * interval_ms;
    let span = interval_ms.saturating_mul(limit as u64 - 1);
    let (start_ms, end_ms) = match (params.start_time, params.end_time) {
        (Some(start), Some(end)) => {
            let start = align(start);
            let requested_end = align(end.max(start));
            (start, requested_end.min(start.saturating_add(span)))
        }
        (Some(start), None) => {
            let start = align(start);
            (start, start.saturating_add(span))
        }
        (None, Some(end)) => {
            let end = align(end);
            (end.saturating_sub(span), end)
        }
        (None, None) => {
            let latest = match store.latest_price_ts(&spec.symbol).await {
                Ok(latest) => latest,
                Err(error) => {
                    tracing::error!(%error, symbol = %spec.symbol, "price history last-timestamp query failed");
                    return HttpResponse::ServiceUnavailable()
                        .json(json!({"error": "store unavailable"}));
                }
            };
            let Some(latest) = latest else {
                return HttpResponse::Ok().json(Vec::<Value>::new());
            };
            let end = align(latest / 1_000);
            (end.saturating_sub(span), end)
        }
    };
    if end_ms < start_ms {
        return HttpResponse::Ok().json(Vec::<Value>::new());
    }
    let from_us = start_ms.saturating_mul(1_000);
    let to_us = end_ms.saturating_add(interval_ms).saturating_mul(1_000);
    let price_rows = match store
        .price_bars(&spec.symbol, kind, from_us, to_us, interval_ms)
        .await
    {
        Ok(price_rows) => price_rows,
        Err(error) => {
            tracing::error!(%error, symbol = %spec.symbol, ?kind, "price history query failed");
            return HttpResponse::ServiceUnavailable().json(json!({"error": "store unavailable"}));
        }
    };
    let rows: Vec<Value> = price_rows
        .iter()
        .map(|bar| price_kline_row(bar, interval_ms))
        .collect();
    HttpResponse::Ok()
        .insert_header(("X-Price-Kind", kind.label()))
        .json(rows)
}

/// Binance kline array: `[openTime, open, high, low, close, volume,
/// closeTime, quoteVolume, trades, takerBase, takerQuote, ignore]`. Price
/// klines have no volume, so the volume fields stay `"0"` and `trades` is the
/// number of ticks in the window.
fn price_kline_row(bar: &PriceBar, interval_ms: u64) -> Value {
    let open_ms = bar.ts_us / 1_000;
    let close_ms = open_ms.saturating_add(interval_ms).saturating_sub(1);
    json!([
        open_ms,
        bar.open.to_string(),
        bar.high.to_string(),
        bar.low.to_string(),
        bar.close.to_string(),
        "0",
        close_ms,
        "0",
        bar.ticks,
        "0",
        "0",
        "0",
    ])
}

#[derive(Debug, Deserialize)]
struct PremiumIndexQuery {
    symbol: Option<String>,
}

/// Binance-compatible `GET /fapi/v1/premiumIndex`: the latest public
/// mark/index observation with funding state. Additive diagnostic fields make
/// staleness explicit without changing the Binance keys.
#[get("/fapi/v1/premiumIndex")]
async fn premium_index(
    state: Data<AppState>,
    params: web::Query<PremiumIndexQuery>,
) -> HttpResponse {
    let specs: Vec<&SymbolSpec> = match params.symbol.as_deref() {
        Some(name) => match state.config.symbol(name) {
            Some(spec) => vec![spec],
            None => {
                return HttpResponse::BadRequest()
                    .json(json!({"error": -1121, "msg": "invalid symbol"}));
            }
        },
        None => state.config.symbols.iter().collect(),
    };
    let mut rows = Vec::new();
    for spec in specs {
        let runtime = state
            .symbols
            .read()
            .expect("symbol map lock")
            .get(&spec.symbol.to_lowercase())
            .cloned();
        let Some(runtime) = runtime else {
            continue;
        };
        let view = runtime
            .shared
            .lock()
            .expect("state lock")
            .mark_price
            .clone();
        let Some(view) = view else {
            continue;
        };
        rows.push(json!({
            "symbol": spec.symbol,
            "markPrice": view.mark,
            "indexPrice": view.index,
            "estimatedSettlePrice": view.index,
            "lastFundingRate": view.funding_rate,
            "nextFundingTime": view.next_funding_ms,
            "interestRate": "0",
            "time": view.timestamp_ms,
            "openInterest": view.open_interest,
            "insuranceBalance": view.insurance_balance,
            "fundingEpoch": view.funding_epoch,
            "epoch": view.epoch,
            "healthy": view.healthy,
            "reason": view.reason,
            "sources": view.sources,
        }));
    }
    if params.symbol.is_some() {
        match rows.pop() {
            Some(row) => HttpResponse::Ok().json(row),
            None => {
                HttpResponse::ServiceUnavailable().json(json!({"error": "mark source unavailable"}))
            }
        }
    } else {
        HttpResponse::Ok().json(rows)
    }
}

#[derive(Debug, Deserialize)]
struct BarsQuery {
    symbol: String,
    interval: String,
    #[serde(rename = "startTime")]
    start_time: Option<u64>,
    #[serde(rename = "endTime")]
    end_time: Option<u64>,
    #[serde(rename = "startTimeUs")]
    start_time_us: Option<u64>,
    #[serde(rename = "endTimeUs")]
    end_time_us: Option<u64>,
    since: Option<u64>,
    limit: Option<usize>,
    #[serde(rename = "includeOpen", default = "default_true")]
    include_open: bool,
}

fn default_true() -> bool {
    true
}

/// Materialized intervals whose gaps affect a requested series. A derived
/// interval is rolled up from 1m/5m, so either source's hole makes the derived
/// bar incomplete; a materialized interval only depends on itself.
fn gap_scopes(interval_ms: u64) -> &'static [u64] {
    match interval_ms {
        SEC_MS => &[SEC_MS],
        MIN_MS => &[MIN_MS],
        FIVE_MIN_MS => &[FIVE_MIN_MS],
        _ => &[MIN_MS, FIVE_MIN_MS],
    }
}

/// Open gap ranges overlapping a read. A native query that overlaps one fails
/// closed with `409`; the ranges are also exposed in `X-Bar-Open-Gaps`.
/// `None`-interval notices (feed-wide losses and legacy rows) affect every
/// interval; an interval-scoped notice only affects its own series (and any
/// derived series rolled up from it).
async fn open_gaps(
    store: &HistoryStore,
    symbol: &str,
    interval_ms: u64,
    start_us: u64,
    end_us: u64,
) -> io::Result<Vec<(u64, u64)>> {
    let scopes = gap_scopes(interval_ms);
    let mut gaps: Vec<(u64, u64)> = state::load_gaps_overlapping(store, symbol, start_us, end_us)
        .await?
        .into_iter()
        .filter(|gap| gap.open)
        .filter(|gap| {
            gap.interval_ms
                .is_none_or(|interval| scopes.contains(&interval))
        })
        .filter(|gap| gap.end_us > start_us && gap.start_us < end_us)
        .map(|gap| (gap.start_us, gap.end_us))
        .collect();
    gaps.sort_unstable();
    gaps.dedup();
    gaps.truncate(16);
    Ok(gaps)
}

fn gap_header(gaps: &[(u64, u64)]) -> String {
    gaps.iter()
        .map(|(start, end)| format!("{start}:{end}"))
        .collect::<Vec<_>>()
        .join(",")
}

fn gap_conflict(gaps: &[(u64, u64)]) -> HttpResponse {
    HttpResponse::Conflict()
        .insert_header(("X-Bar-Open-Gaps", gap_header(gaps)))
        .json(json!({
            "error": "historical gap",
            "gaps": gaps.iter().map(|(start, end)| json!([start, end])).collect::<Vec<_>>(),
        }))
}

/// Native bar API: exact microseconds, trade ids, `rev`, `seq` and `since`
/// repair. This is the internal counterpart to the Binance-shaped `/klines`.
#[derive(Debug, Deserialize)]
struct RestDepthQuery {
    symbol: String,
    limit: Option<usize>,
}

/// REST depth snapshot for gap recovery (spot `/api/v3/depth` and futures
/// `/fapi/v1/depth`). Mirrors the subscribe-time `depthSnapshot` frame and the
/// latest `lastUpdateId` maintained by the same shadow book.
#[get("/api/v3/depth")]
async fn rest_depth_v3(state: Data<AppState>, params: web::Query<RestDepthQuery>) -> HttpResponse {
    rest_depth(state.get_ref(), params.into_inner())
}

#[get("/fapi/v1/depth")]
async fn rest_depth_fapi(
    state: Data<AppState>,
    params: web::Query<RestDepthQuery>,
) -> HttpResponse {
    rest_depth(state.get_ref(), params.into_inner())
}

fn rest_depth(state: &AppState, params: RestDepthQuery) -> HttpResponse {
    let Some(spec) = state
        .symbols
        .read()
        .expect("symbol map lock")
        .get(&params.symbol.to_ascii_lowercase())
        .cloned()
    else {
        return HttpResponse::BadRequest().json(json!({"error": -1121, "msg": "invalid symbol"}));
    };
    let limit = params.limit.unwrap_or(100).clamp(1, 5_000);
    let runtime = spec.clone();
    let shared = runtime.shared.lock().expect("state lock");
    if shared.depth_stale {
        return HttpResponse::ServiceUnavailable()
            .json(json!({"error": -1001, "msg": "depth unavailable"}));
    }
    let convert = |levels: Vec<(Fixed, Fixed, u32)>| -> Vec<[String; 2]> {
        levels
            .into_iter()
            .map(|(price, volume, _)| [price.to_string(), volume.to_string()])
            .collect()
    };
    let bids = convert(shared.depth.top(OrderSide::Buy, limit));
    let asks = convert(shared.depth.top(OrderSide::Sell, limit));
    HttpResponse::Ok().json(json!({
        "lastUpdateId": shared.last_update_id,
        "bids": bids,
        "asks": asks,
        "E": shared.last_ts_ms,
        "T": shared.last_ts_ms,
        "s": runtime.spec.symbol,
    }))
}

#[get("/bars")]
async fn bars(state: Data<AppState>, params: web::Query<BarsQuery>) -> HttpResponse {
    let Some(spec) = resolve_history_symbol(state.get_ref(), &params.symbol) else {
        return HttpResponse::BadRequest().json(json!({"error": -1121, "msg": "invalid symbol"}));
    };
    let interval_ms = match parse_history_interval(&params.interval) {
        Ok(interval_ms) => interval_ms,
        Err(message) => {
            return HttpResponse::BadRequest().json(json!({"error": -1120, "msg": message}));
        }
    };
    let Some(store) = state.history.as_ref() else {
        return HttpResponse::NotFound().json(json!({"error": "historical store disabled"}));
    };
    let Some(catalog) = state.history_catalog.as_ref() else {
        return HttpResponse::NotFound().json(json!({"error": "historical store disabled"}));
    };
    let slots = &state.history_query_slots;
    let Ok(_permit) = state.history_queries.clone().try_acquire_owned() else {
        return HttpResponse::TooManyRequests()
            .insert_header(("Retry-After", "1"))
            .json(json!({"error": -1003, "msg": "query capacity exhausted; retry"}));
    };
    let limit = params.limit.unwrap_or(1_000).clamp(1, 10_000);
    let progress = state
        .history_status
        .as_ref()
        .map(HistoryStatus::snapshot)
        .unwrap_or_default();
    let durable = match with_query_slot(slots, state::read_state(store, &spec.symbol)).await {
        Ok(value) => value.unwrap_or_default(),
        Err(error) => {
            tracing::error!(%error, symbol = %spec.symbol, "bar state read failed");
            return HttpResponse::ServiceUnavailable().json(json!({"error": "store unavailable"}));
        }
    };
    let sealed_through_us =
        effective_sealed_through(durable.sealed_through_us, progress.get(&spec.symbol));
    let revision = durable.revision;

    if let Some(since) = params.since {
        if !is_materialized(interval_ms) {
            return HttpResponse::BadRequest().json(json!({
                "error": -1120,
                "msg": "since repair requires a materialized interval (1s/1m/5m)"
            }));
        }
        if since <= durable.repair_floor_seq {
            return HttpResponse::Gone()
                .insert_header(("X-Bar-Schema", "2"))
                .insert_header((
                    "X-Bar-Oldest-Seq",
                    (durable.repair_floor_seq + 1).to_string(),
                ))
                .json(json!({"error": "repair cursor too old; take a full snapshot"}));
        }
        let from_us = sealed_through_us.saturating_sub(
            state
                .config
                .history
                .repair_window_secs
                .saturating_mul(1_000_000),
        );
        let to_us = sealed_through_us.saturating_add(interval_ms.saturating_mul(1_000));
        let overlap_us = from_us.saturating_sub(interval_ms.saturating_mul(1_000));
        let gaps = match with_query_slot(
            slots,
            open_gaps(store, &spec.symbol, interval_ms, overlap_us, to_us),
        )
        .await
        {
            Ok(gaps) => gaps,
            Err(error) => {
                tracing::error!(%error, symbol = %spec.symbol, "bar_gaps read failed");
                return HttpResponse::ServiceUnavailable()
                    .json(json!({"error": "store unavailable"}));
            }
        };
        if !gaps.is_empty() {
            return gap_conflict(&gaps);
        }
        match retention_gone(
            catalog,
            &durable,
            from_us.saturating_div(1_000),
            to_us.saturating_add(999).saturating_div(1_000),
        )
        .await
        {
            Ok(Some(response)) => return response,
            Ok(None) => {}
            Err(error) => {
                tracing::error!(%error, "verified retention query failed");
                return HttpResponse::ServiceUnavailable()
                    .json(json!({"error": "store unavailable"}));
            }
        }
        let rows = match with_query_slot(
            slots,
            store.bars_since(interval_ms, &spec.symbol, from_us, to_us, since, limit),
        )
        .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::error!(%error, interval_ms, "bars since query failed");
                return HttpResponse::ServiceUnavailable()
                    .json(json!({"error": "store unavailable"}));
            }
        };
        let result_bars: Vec<Value> = rows
            .iter()
            .map(|row| {
                let close_us = row
                    .ts_us
                    .saturating_add(interval_ms.saturating_mul(1_000))
                    .saturating_sub(1);
                let sealed = close_us <= sealed_through_us;
                query::native_row(row, interval_ms, false, sealed)
            })
            .collect();
        let sealed_header = sealed_through_us.to_string();
        let revision_header = revision.to_string();
        let mut response = HttpResponse::Ok();
        response.insert_header(("X-Bar-Schema", "2"));
        response.insert_header(("X-Bar-Sealed-Through", sealed_header));
        response.insert_header(("X-Bar-Revision", revision_header));
        response.insert_header(("ETag", format!("\"{revision}-{sealed_through_us}\"")));
        return response.json(result_bars);
    }

    let explicit_range = params.start_time_us.is_some()
        || params.end_time_us.is_some()
        || params.start_time.is_some()
        || params.end_time.is_some();
    let default_source = if explicit_range {
        // The bounded range probe below chooses the source.
        MIN_MS
    } else {
        match global_rollup_source(catalog, interval_ms, &spec.symbol).await {
            Ok(source) => source,
            Err(error) => {
                tracing::error!(%error, "historical source probe failed");
                return HttpResponse::ServiceUnavailable()
                    .json(json!({"error": "store unavailable"}));
            }
        }
    };
    let width_us = interval_ms.saturating_mul(1_000).max(1);
    let align = |value: u64| value / width_us * width_us;
    let default_range = params.start_time_us.is_none()
        && params.end_time_us.is_none()
        && params.start_time.is_none()
        && params.end_time.is_none();
    let (mut start_us, end_us) = match (
        params.start_time_us,
        params.end_time_us,
        params.start_time,
        params.end_time,
    ) {
        (Some(start), Some(end), _, _) => {
            let start = align(start);
            let requested_end = align(end.max(start));
            // Bound the SQL scan to the requested page; native_bars still caps
            // the dense response at `limit`.
            let end =
                requested_end.min(start.saturating_add(width_us.saturating_mul(limit as u64 - 1)));
            (start, end)
        }
        (Some(start), None, _, _) => {
            let start = align(start);
            (
                start,
                start.saturating_add(width_us.saturating_mul(limit as u64 - 1)),
            )
        }
        (None, Some(end), _, _) => {
            let end = align(end);
            (
                end.saturating_sub(width_us.saturating_mul(limit as u64 - 1)),
                end,
            )
        }
        (None, None, Some(start), Some(end)) => {
            let start = align(start.saturating_mul(1_000));
            let requested_end = align(end.saturating_mul(1_000).max(start));
            // Bound the SQL scan to the requested page; native_bars still caps
            // the dense response at `limit`.
            let end =
                requested_end.min(start.saturating_add(width_us.saturating_mul(limit as u64 - 1)));
            (start, end)
        }
        (None, None, Some(start), None) => {
            let start = align(start.saturating_mul(1_000));
            (
                start,
                start.saturating_add(width_us.saturating_mul(limit as u64 - 1)),
            )
        }
        (None, None, None, Some(end)) => {
            let end = align(end.saturating_mul(1_000));
            (
                end.saturating_sub(width_us.saturating_mul(limit as u64 - 1)),
                end,
            )
        }
        (None, None, None, None) => match catalog.last_ts(default_source, &spec.symbol).await {
            Ok(Some(last_us)) => {
                let end = align(last_us);
                (
                    end.saturating_sub(width_us.saturating_mul(limit as u64 - 1)),
                    end,
                )
            }
            Ok(None) => (0, 0),
            Err(error) => {
                tracing::error!(%error, "bars last-timestamp query failed");
                return HttpResponse::ServiceUnavailable()
                    .json(json!({"error": "store unavailable"}));
            }
        },
    };
    let end_us = if params.include_open {
        end_us
    } else {
        // The last window whose close is at or before the seal watermark. A
        // "most recent N" request shifts back so it still returns N sealed
        // bars instead of silently returning fewer.
        let last_sealed_open = align(sealed_through_us.saturating_sub(width_us - 1));
        let capped = end_us.min(last_sealed_open);
        if default_range {
            start_us = capped.saturating_sub(width_us.saturating_mul(limit as u64 - 1));
        }
        capped
    };
    if start_us == 0 && end_us == 0
        || (durable.first_ts_us > 0 && end_us.saturating_add(width_us) <= durable.first_ts_us)
    {
        return HttpResponse::Ok()
            .insert_header(("X-Bar-Schema", "2"))
            .insert_header(("X-Bar-Sealed-Through", sealed_through_us.to_string()))
            .insert_header(("X-Bar-Revision", revision.to_string()))
            .json(Vec::<Value>::new());
    }
    let from_us = start_us;
    let to_us = end_us.saturating_add(width_us);
    let gaps = match with_query_slot(
        slots,
        open_gaps(store, &spec.symbol, interval_ms, from_us, to_us),
    )
    .await
    {
        Ok(gaps) => gaps,
        Err(error) => {
            tracing::error!(%error, symbol = %spec.symbol, "bar_gaps read failed");
            return HttpResponse::ServiceUnavailable().json(json!({"error": "store unavailable"}));
        }
    };
    if !gaps.is_empty() {
        return gap_conflict(&gaps);
    }
    let source_interval = if explicit_range {
        match range_rollup_source(slots, store, interval_ms, &spec.symbol, from_us, to_us).await {
            Ok(source) => source,
            Err(error) => {
                tracing::error!(%error, "historical range-coverage probe failed");
                return HttpResponse::ServiceUnavailable()
                    .json(json!({"error": "store unavailable"}));
            }
        }
    } else {
        default_source
    };
    match retention_gone(
        catalog,
        &durable,
        from_us.saturating_div(1_000),
        to_us.saturating_add(999).saturating_div(1_000),
    )
    .await
    {
        Ok(Some(response)) => return response,
        Ok(None) => {}
        Err(error) => {
            tracing::error!(%error, "verified retention query failed");
            return HttpResponse::ServiceUnavailable().json(json!({"error": "store unavailable"}));
        }
    }
    let rows = with_query_slot(slots, async {
        if source_interval == interval_ms {
            store
                .bars_limited(interval_ms, &spec.symbol, from_us, to_us, limit)
                .await
        } else {
            store
                .rollup(interval_ms, source_interval, &spec.symbol, from_us, to_us)
                .await
        }
    });
    let rows = match rows.await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::error!(%error, interval_ms, "native bar query failed");
            return HttpResponse::ServiceUnavailable().json(json!({"error": "store unavailable"}));
        }
    };
    let initial_close = match with_query_slot(
        slots,
        store.previous_close(source_interval, &spec.symbol, start_us),
    )
    .await
    {
        Ok(close) => close,
        Err(error) => {
            tracing::error!(%error, "bars previous-close lookup failed");
            return HttpResponse::ServiceUnavailable().json(json!({"error": "store unavailable"}));
        }
    };
    let window = BarsWindow {
        start_us,
        end_us,
        limit,
        sealed_through_us,
        initial_close,
    };
    let mut native = query::native_bars(rows, interval_ms, &window);
    if !params.include_open {
        native.retain(|row| {
            row.get("T_us")
                .and_then(Value::as_u64)
                .is_some_and(|close_us| close_us <= sealed_through_us)
        });
    }
    let sealed_header = sealed_through_us.to_string();
    let revision_header = revision.to_string();
    let mut response = HttpResponse::Ok();
    response.insert_header(("X-Bar-Schema", "2"));
    response.insert_header(("X-Bar-Sealed-Through", sealed_header));
    response.insert_header(("X-Bar-Revision", revision_header));
    response.insert_header(("ETag", format!("\"{revision}-{sealed_through_us}\"")));
    response.json(native)
}

#[get("/ws")]
async fn ws_bare(
    req: HttpRequest,
    body: web::Payload,
    state: Data<AppState>,
) -> Result<HttpResponse, actix_web::Error> {
    if state.config.fast_only {
        return Ok(terminal_disabled());
    }
    connect(req, body, state, false, FeedProfile::Terminal, Vec::new()).await
}

#[derive(Deserialize)]
struct AliasQuery {
    streams: Option<String>,
}

/// Binance options market endpoint. Without `streams` it is the same bare
/// control socket as `/ws`; with `streams` it uses the combined wrapper.
#[get("/market/stream")]
async fn market_stream(
    req: HttpRequest,
    body: web::Payload,
    query: web::Query<AliasQuery>,
    state: Data<AppState>,
) -> Result<HttpResponse, actix_web::Error> {
    alias_connect(req, body, state, query.streams.clone()).await
}

/// Binance options public endpoint; identical hub and limits as `/market/stream`.
#[get("/public/stream")]
async fn public_stream(
    req: HttpRequest,
    body: web::Payload,
    query: web::Query<AliasQuery>,
    state: Data<AppState>,
) -> Result<HttpResponse, actix_web::Error> {
    alias_connect(req, body, state, query.streams.clone()).await
}

async fn alias_connect(
    req: HttpRequest,
    body: web::Payload,
    state: Data<AppState>,
    streams: Option<String>,
) -> Result<HttpResponse, actix_web::Error> {
    if state.config.fast_only {
        return Ok(terminal_disabled());
    }
    let Some(streams) = streams else {
        return connect(req, body, state, false, FeedProfile::Terminal, Vec::new()).await;
    };
    let streams: Vec<String> = streams
        .split('/')
        .filter(|stream| !stream.is_empty())
        .map(str::to_string)
        .collect();
    if streams.is_empty() {
        return Ok(HttpResponse::BadRequest().json(json!({"error": "streams is required"})));
    }
    connect(req, body, state, true, FeedProfile::Terminal, streams).await
}

#[get("/ws/{stream}")]
async fn ws_single(
    req: HttpRequest,
    body: web::Payload,
    stream: web::Path<String>,
    state: Data<AppState>,
) -> Result<HttpResponse, actix_web::Error> {
    connect(
        req,
        body,
        state,
        false,
        FeedProfile::Fast,
        vec![stream.into_inner()],
    )
    .await
}

#[derive(Deserialize)]
struct CombinedQuery {
    streams: String,
}

#[get("/stream")]
async fn ws_combined(
    req: HttpRequest,
    body: web::Payload,
    query: web::Query<CombinedQuery>,
    state: Data<AppState>,
) -> Result<HttpResponse, actix_web::Error> {
    if state.config.fast_only {
        return Ok(terminal_disabled());
    }
    let streams: Vec<String> = query
        .streams
        .split('/')
        .filter(|stream| !stream.is_empty())
        .map(str::to_string)
        .collect();
    if streams.is_empty() {
        return Ok(HttpResponse::BadRequest().json(json!({"error": "streams is required"})));
    }
    connect(req, body, state, true, FeedProfile::Terminal, streams).await
}

fn terminal_disabled() -> HttpResponse {
    HttpResponse::NotFound().json(json!({
        "code": "fast_only",
        "error": "terminal WebSocket disabled; use /ws/<symbol>@<stream>",
    }))
}

async fn connect(
    req: HttpRequest,
    body: web::Payload,
    state: Data<AppState>,
    combined: bool,
    profile: FeedProfile,
    initial: Vec<String>,
) -> Result<HttpResponse, actix_web::Error> {
    let Some(guard) =
        ConnectionGuard::try_acquire(state.stats.clone(), profile, state.config.max_connections)
    else {
        return Ok(
            HttpResponse::ServiceUnavailable().json(json!({"error": "connection limit reached"}))
        );
    };
    // Reserve the slot before the handshake; if the handshake fails the guard
    // drops and the slot is returned atomically.
    let (response, session, stream) = actix_ws::handle(&req, body)?;
    // A fast connection is pinned to the symbol in its request path.
    let restrict_symbol = (profile == FeedProfile::Fast)
        .then(|| {
            let (raw, _) = initial.first()?.split_once('@')?;
            let map = state.symbols.read().ok()?;
            map.get(&raw.to_ascii_lowercase())
                .map(|runtime| runtime.spec.symbol.clone())
        })
        .flatten();
    let frame_budget = (profile == FeedProfile::Terminal
        && state.config.terminal_max_frames_per_second > 0)
        .then(|| {
            Arc::new(FrameBudget::new(
                state.config.terminal_max_frames_per_second,
            ))
        });
    let queue_budget = Arc::new(QueueBudget::new(
        state.config.max_queue_bytes,
        state.config.max_total_queue_bytes,
        state.stats.clone(),
    ));
    let ctx = SessionCtx {
        config: state.config.clone(),
        symbols: state.symbols.clone(),
        registry: state.registry.clone(),
        stats: state.stats.clone(),
        stop: state.stop.subscribe(),
        combined,
        profile,
        restrict_symbol,
        frame_budget,
        queue_budget,
        forward_tx: None,
        initial,
    };
    // `MessageStream` is not `Send` (it wraps the Actix payload), so the
    // session runs on this Actix worker's current-thread runtime.
    actix_web::rt::spawn(session::run(session, stream, ctx, guard));
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn historical_intervals_are_validated_without_a_store() {
        for label in ["1s", "1m", "5m", "3m", "15m", "1h", "3d"] {
            assert!(parse_history_interval(label).is_ok(), "{label}");
        }
        for label in ["0ms", "2500ms", "2m", "1w", "1M"] {
            assert!(parse_history_interval(label).is_err(), "{label}");
        }
    }

    #[test]
    fn price_kline_pair_prefers_the_mark_enabled_contract() {
        use crate::config::MarkSourceSpec;

        let mut config = Config::for_test("127.0.0.1:0");
        config.symbols = vec![
            SymbolSpec {
                symbol: "btcusdt".to_string(),
                symbol_id: 3,
                base_asset: "BTC".to_string(),
                quote_asset: "USDT".to_string(),
            },
            SymbolSpec {
                symbol: "btcusdt-perp".to_string(),
                symbol_id: 9,
                base_asset: "BTC".to_string(),
                quote_asset: "USDT".to_string(),
            },
        ];
        let query = PriceKlinesQuery {
            symbol: None,
            pair: Some("BTCUSDT".to_string()),
            interval: "1m".to_string(),
            start_time: None,
            end_time: None,
            limit: None,
        };
        assert_eq!(
            resolve_price_symbol(&config, &query).unwrap().symbol,
            "btcusdt"
        );
        config.mark_sources = vec![MarkSourceSpec {
            symbol: "btcusdt-perp".to_string(),
            instrument: 1,
            url: String::new(),
            nats_subject: Some("md.test.mark.1".to_string()),
            poll_ms: 1_000,
        }];
        assert_eq!(
            resolve_price_symbol(&config, &query).unwrap().symbol,
            "btcusdt-perp"
        );
        let by_symbol = PriceKlinesQuery {
            symbol: Some("btcusdt".to_string()),
            pair: None,
            ..query
        };
        assert_eq!(
            resolve_price_symbol(&config, &by_symbol).unwrap().symbol,
            "btcusdt"
        );
    }

    #[test]
    fn price_kline_rows_follow_the_binance_shape() {
        let bar = PriceBar {
            ts_us: 1_796_558_280_000_000,
            open: "100.5"
                .parse::<matchengine_raft::order_book::Fixed>()
                .unwrap(),
            high: "101"
                .parse::<matchengine_raft::order_book::Fixed>()
                .unwrap(),
            low: "99.25"
                .parse::<matchengine_raft::order_book::Fixed>()
                .unwrap(),
            close: "100.75"
                .parse::<matchengine_raft::order_book::Fixed>()
                .unwrap(),
            ticks: 60,
        };
        let row = price_kline_row(&bar, 60_000);
        assert_eq!(row[0], json!(1_796_558_280_000u64));
        assert_eq!(row[1], json!("100.5"));
        assert_eq!(row[2], json!("101"));
        assert_eq!(row[3], json!("99.25"));
        assert_eq!(row[4], json!("100.75"));
        assert_eq!(row[5], json!("0"));
        assert_eq!(row[6], json!(1_796_558_339_999u64));
        assert_eq!(row[7], json!("0"));
        assert_eq!(row[8], json!(60));
    }
}
