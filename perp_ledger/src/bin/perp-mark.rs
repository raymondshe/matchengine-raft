//! Perpetual index/mark service and live mark-trigger worker (#46c).
//!
//! The service aggregates normalized venue observations (mock/lab mode or a
//! source JSON file), publishes a `MarkView` over HTTP, writes the optional
//! coarse `SetMarkCheckpoint`, and can run the live `TriggerPerpConditional`
//! loop. Mark ticks are never written to the perp ledger; only checkpoints and
//! trigger decisions are replicated.
//!
//! ```text
//! perp-mark --ledger-addr 127.0.0.1:7200 --instrument 1 \
//!   --mock-index 60000 --mock-bid 59990 --mock-ask 60010 --mock-last 60000 \
//!   --mock-funding 0.0001 --trigger
//! ```
//!
//! Endpoints: `GET /health`, `GET /ready`, `GET /v1/marks`,
//! `GET /v1/mark/{instrument}`.

use std::collections::BTreeMap;
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::RwLock;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use anyhow::Context;
use axum::Json;
use axum::extract::Path;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use clap::Parser;
use matchengine_perp_ledger::client::PerpLedgerClient;
use matchengine_perp_ledger::mark::MarkConfig;
use matchengine_perp_ledger::mark::MarkEngine;
use matchengine_perp_ledger::mark::MarkView;
use matchengine_perp_ledger::mark::MockQuoteSpec;
use matchengine_perp_ledger::mark::VenueQuote;
use matchengine_perp_ledger::mark::binance_quote;
use matchengine_perp_ledger::mark::bybit_quote;
use matchengine_perp_ledger::mark::gate_quote;
use matchengine_perp_ledger::mark::mock_quotes;
use matchengine_perp_ledger::mark::okx_quote;
use matchengine_perp_ledger::mark::parse_quotes;
use matchengine_perp_ledger::mark::trigger_once;
use matchengine_perp_ledger::types::InstrumentRiskView;
use matchengine_perp_ledger::types::PerpErrorCode;
use matchengine_perp_ledger::types::PerpOutcome;
use matchengine_raft::order_book::Fixed;
use matchengine_service::Backoff;
use matchengine_service::FailureLog;
use serde_json::Value;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing::info;
use tracing::warn;

#[derive(Parser, Debug)]
#[command(about = "Perpetual index/mark publisher and mark-trigger worker")]
struct Opt {
    /// Perp ledger API address (`host:port` or an `http://` URI).
    #[arg(long, default_value = "127.0.0.1:7200")]
    ledger_addr: String,
    /// Replicated instrument id.
    #[arg(long, default_value_t = 1)]
    instrument: u32,
    /// HTTP listen address for the mark API.
    #[arg(long, default_value = "0.0.0.0:7300")]
    listen: SocketAddr,
    /// NATS server URL for the public mark/index fan-out. Optional; the HTTP
    /// API remains the synchronous risk read either way.
    #[arg(long, env = "PERP_MARK_NATS_URL")]
    nats_url: Option<String>,
    /// NATS subject prefix; the service publishes
    /// `<prefix>.mark.<instrument>` (for example `md.eu-1.perp`).
    #[arg(long, env = "PERP_MARK_NATS_SUBJECT_PREFIX")]
    nats_subject_prefix: Option<String>,
    /// Observation cadence.
    #[arg(long, default_value_t = 1000)]
    interval_ms: u64,
    /// Coarse checkpoint cadence; 0 disables checkpoints.
    #[arg(long, default_value_t = 60_000)]
    checkpoint_ms: u64,
    /// Public risk snapshot cadence (open interest, insurance, funding epoch);
    /// 0 disables the additive fields.
    #[arg(long, default_value_t = 5_000)]
    risk_ms: u64,
    /// Run the live mark-based conditional trigger worker.
    #[arg(long, action = clap::ArgAction::SetTrue)]
    trigger: bool,
    /// Maximum conditionals inspected per mark tick.
    #[arg(long, default_value_t = 256)]
    trigger_limit: usize,
    /// Optional normalized source file (`{"quotes":[...]}` or an array).
    /// Omit it to use the deterministic lab mock.
    #[arg(long, conflicts_with = "live")]
    source_file: Option<PathBuf>,
    /// Fetch live Binance/OKX/Bybit USD-M/linear perpetual quotes. This is
    /// the multi-source production path; the mock and the source file are
    /// lab/replay paths.
    #[arg(long, action = clap::ArgAction::SetTrue)]
    live: bool,
    /// MVP mark decision (D6): publish the Binance USD-M index price as the
    /// mark. In live mode only the Binance source is used and the computed
    /// three-reference values remain in the payload for audit. The default
    /// mode is the production three-reference median.
    #[arg(long, action = clap::ArgAction::SetTrue)]
    binance_index: bool,
    /// Binance USD-M futures REST base.
    #[arg(long, default_value = "https://fapi.binance.com")]
    binance_url: String,
    /// Binance symbol, e.g. `BTCUSDT`.
    #[arg(long, default_value = "BTCUSDT")]
    binance_symbol: String,
    /// OKX REST base.
    #[arg(long, default_value = "https://www.okx.com")]
    okx_url: String,
    /// OKX swap instrument id, e.g. `BTC-USDT-SWAP`.
    #[arg(long, default_value = "BTC-USDT-SWAP")]
    okx_inst: String,
    /// OKX index instrument id (the underlying spot pair), e.g. `BTC-USDT`.
    #[arg(long, default_value = "BTC-USDT")]
    okx_index: String,
    /// Bybit REST base.
    #[arg(long, default_value = "https://api.bybit.com")]
    bybit_url: String,
    /// Bybit linear symbol, e.g. `BTCUSDT`.
    #[arg(long, default_value = "BTCUSDT")]
    bybit_symbol: String,
    /// Comma-separated live venues: `binance`, `okx`, `bybit` or `gate`.
    #[arg(long, default_value = "binance,okx,bybit", value_delimiter = ',')]
    venues: Vec<String>,
    /// Gate.io REST base.
    #[arg(long, default_value = "https://api.gateio.ws")]
    gate_url: String,
    /// Gate.io USD-margined contract, e.g. `BTC_USDT`.
    #[arg(long, default_value = "BTC_USDT")]
    gate_contract: String,
    /// Optional HTTP proxy for live venue requests, e.g. a lab egress relay.
    #[arg(long, env = "PERP_MARK_PROXY")]
    proxy: Option<String>,
    /// Minimum independent sources for a healthy index.
    #[arg(long, default_value_t = 1)]
    min_sources: usize,
    /// Mock index price.
    #[arg(long, default_value = "60000")]
    mock_index: String,
    /// Mock best bid.
    #[arg(long, default_value = "59990")]
    mock_bid: String,
    /// Mock best ask.
    #[arg(long, default_value = "60010")]
    mock_ask: String,
    /// Mock last trade.
    #[arg(long, default_value = "60000")]
    mock_last: String,
    /// Mock funding rate (signed fraction).
    #[arg(long, default_value = "0.0001")]
    mock_funding: String,
    /// Number of mock venues (capped at three names: binance, okx, bybit).
    #[arg(long, default_value_t = 3)]
    mock_venues: usize,
    /// Fetch one sample (live, file or mock), print the normalized quotes and
    /// the computed mark as JSON, and exit. Does not contact the ledger.
    #[arg(long, action = clap::ArgAction::SetTrue)]
    probe: bool,
}

struct AppState {
    views: RwLock<BTreeMap<u32, MarkView>>,
    /// Set once the ledger instrument spec has been resolved. Zero means the
    /// service is still starting, so `/ready` stays 503.
    max_age_ms: AtomicU64,
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    let opt = Opt::parse();
    anyhow::ensure!(opt.interval_ms > 0, "--interval-ms must be positive");
    anyhow::ensure!(
        opt.trigger_limit > 0 && opt.trigger_limit <= 4096,
        "--trigger-limit must be 1..=4096"
    );
    let nats_subject = match (&opt.nats_url, &opt.nats_subject_prefix) {
        (Some(_), Some(prefix)) => Some(mark_subject(prefix, opt.instrument)?),
        (None, None) => None,
        _ => anyhow::bail!("--nats-url and --nats-subject-prefix must be set together"),
    };

    if opt.probe {
        return probe(&opt).await;
    }

    let client = PerpLedgerClient::connect_lazy_uri(&opt.ledger_addr)
        .with_context(|| format!("connect perp ledger {}", opt.ledger_addr))?;

    // Bind the HTTP API before waiting for the ledger. During a ledger
    // rollout the instrument lookup can take a minute; liveness must stay up
    // while readiness reports 503 until the first fresh mark is published.
    let state = Arc::new(AppState {
        views: RwLock::new(BTreeMap::new()),
        max_age_ms: AtomicU64::new(0),
    });
    let app = axum::Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .route("/v1/marks", get(marks))
        .route("/v1/mark/{instrument}", get(mark))
        .with_state(state.clone());
    let listener = TcpListener::bind(opt.listen)
        .await
        .with_context(|| format!("bind mark API {}", opt.listen))?;
    let server = tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, app).await {
            warn!(%error, "mark API stopped");
        }
    });

    let spec = tokio::select! {
        result = wait_for_instrument(&client, opt.instrument) => result?,
        _ = matchengine_perp_ledger::shutdown_signal() => {
            info!("perp mark service shutting down before ledger ready");
            server.abort();
            return Ok(());
        }
    };
    let config = MarkConfig::from_instrument(&spec, opt.min_sources);
    state.max_age_ms.store(config.max_age_ms, Ordering::Release);
    info!(
        instrument = opt.instrument,
        target = spec.target,
        min_sources = config.min_sources,
        max_age_ms = config.max_age_ms,
        price_band_bps = spec.price_band_bps,
        "perp mark service starting"
    );

    let mock = MockConfig::parse(&opt)?;
    let live = opt
        .live
        .then(|| LiveSources::new(&opt))
        .transpose()
        .context("configure live mark sources")?
        .map(Arc::new);
    info!(
        live = live.is_some(),
        venues = ?live.as_ref().map(|sources| sources.venue_names()),
        proxy = ?opt.proxy,
        source_file = opt
            .source_file
            .as_ref()
            .map(|path| path.display().to_string()),
        "perp mark source mode"
    );

    let mut engine = MarkEngine::new();
    // Each venue refreshes independently into a latest-value cache. The mark
    // tick only snapshots that cache, so a slow DNS lookup or HTTP timeout on
    // one optional venue cannot stretch the publication cadence. Freshness is
    // still enforced by MarkEngine using each quote's completion timestamp.
    let live_feed = live.as_ref().map(|sources| {
        LiveQuoteFeed::start(sources.clone(), Duration::from_millis(opt.interval_ms))
    });
    let mut ticker = tokio::time::interval(Duration::from_millis(opt.interval_ms));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The NATS feed is a latest-value watch: a slow or reconnecting publisher
    // never queues a backlog of stale marks, and a reconnect immediately
    // publishes the current observation.
    let (nats_tx, nats_rx) = watch::channel(None::<MarkView>);
    if let (Some(url), Some(subject)) = (opt.nats_url.clone(), nats_subject.clone()) {
        tokio::spawn(publish_mark_feed(url, subject, nats_rx));
    }
    // The publisher and the trigger/checkpoint worker are separate tasks: a
    // 256-conditional burst or a slow ledger RPC must not delay the next mark
    // tick. The trigger task consumes the latest view from a watch channel and
    // coalesces intermediate ticks.
    let (view_tx, view_rx) = watch::channel(None::<MarkView>);
    let risk_cache = Arc::new(RwLock::new(None::<InstrumentRiskView>));
    let risk_task = if opt.risk_ms > 0 {
        let client = client.clone();
        let cache = risk_cache.clone();
        let instrument = opt.instrument;
        let risk_ms = opt.risk_ms;
        Some(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(risk_ms));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut failures = FailureLog::new(Duration::from_secs(30));
            loop {
                ticker.tick().await;
                match client.instrument_risk(instrument).await {
                    Ok(risk) => {
                        if let Some(recovered) = failures.succeed() {
                            info!(
                                attempts = recovered.attempts,
                                elapsed_ms = recovered.elapsed_ms,
                                suppressed = recovered.suppressed,
                                "mark risk snapshot recovered"
                            );
                        }
                        *cache.write().expect("risk cache") = risk;
                    }
                    Err(error) => {
                        if let Some(notice) = failures.fail() {
                            warn!(
                                %error,
                                attempts = notice.attempts,
                                elapsed_ms = notice.elapsed_ms,
                                suppressed = notice.suppressed,
                                "mark risk snapshot failed; keeping the last one"
                            );
                        }
                    }
                }
            }
        }))
    } else {
        None
    };
    let trigger_task = if opt.trigger || opt.checkpoint_ms > 0 {
        let client = client.clone();
        let mut view_rx = view_rx;
        let instrument = opt.instrument;
        let trigger = opt.trigger;
        let trigger_limit = opt.trigger_limit;
        let checkpoint_ms = opt.checkpoint_ms;
        let max_age_ms = config.max_age_ms;
        Some(tokio::spawn(async move {
            let mut last_checkpoint_ms = 0u64;
            let mut last_checkpoint_epoch = 0u64;
            let mut next_checkpoint_attempt_ms = 0u64;
            let mut stale_checkpoint_rejections = 0u32;
            let mut checkpoint_backoff =
                Backoff::new(Duration::from_secs(1), Duration::from_secs(10));
            let mut trigger_failures = FailureLog::new(Duration::from_secs(30));
            let mut checkpoint_failures = FailureLog::new(Duration::from_secs(30));
            loop {
                if view_rx.changed().await.is_err() {
                    break;
                }
                let view = view_rx.borrow_and_update().clone();
                let Some(view) = view else {
                    continue;
                };
                let now = now_ms();
                // Every market in a ledger has its own mark worker but the
                // ledger's mark epoch is global. Using the view's observation
                // epoch after a slow trigger pass can race the other worker's
                // checkpoint and be rejected as StaleMark. Advance the epoch
                // when this task consumes the view so trigger and checkpoint
                // commands use the same globally fresh observation time.
                let live_epoch = view.epoch.max(now);
                let mut fresh_view = view.clone();
                fresh_view.epoch = live_epoch;
                let mut triggered_now = 0usize;
                if trigger && view.healthy && view.fresh_at(now, max_age_ms) {
                    match trigger_once(&client, instrument, &fresh_view, trigger_limit).await {
                        Ok(0) => {
                            if let Some(recovered) = trigger_failures.succeed() {
                                info!(
                                    attempts = recovered.attempts,
                                    elapsed_ms = recovered.elapsed_ms,
                                    suppressed = recovered.suppressed,
                                    "mark trigger pass recovered"
                                );
                            }
                        }
                        Ok(triggered) => {
                            triggered_now = triggered;
                            if let Some(recovered) = trigger_failures.succeed() {
                                info!(
                                    attempts = recovered.attempts,
                                    elapsed_ms = recovered.elapsed_ms,
                                    suppressed = recovered.suppressed,
                                    "mark trigger pass recovered"
                                );
                            }
                            info!(
                                triggered,
                                epoch = fresh_view.epoch,
                                "mark conditionals triggered"
                            )
                        }
                        Err(error) => {
                            if let Some(notice) = trigger_failures.fail() {
                                warn!(
                                    %error,
                                    attempts = notice.attempts,
                                    elapsed_ms = notice.elapsed_ms,
                                    suppressed = notice.suppressed,
                                    "mark trigger pass failed; retrying"
                                );
                            }
                        }
                    }
                }
                if checkpoint_ms > 0
                    && view.healthy
                    && now >= next_checkpoint_attempt_ms
                    && now.saturating_sub(last_checkpoint_ms) >= checkpoint_ms
                {
                    let mut checkpoint_epoch = view
                        .epoch
                        .max(fresh_view.epoch)
                        .max(now_ms())
                        .max(last_checkpoint_epoch.saturating_add(1));
                    if triggered_now > 0 {
                        // A trigger batch advanced the ledger's global epoch to
                        // this view's epoch; the checkpoint must advance it again.
                        checkpoint_epoch = checkpoint_epoch.max(fresh_view.epoch.saturating_add(1));
                    }
                    last_checkpoint_epoch = checkpoint_epoch;
                    match client
                        .set_mark_checkpoint(
                            checkpoint_epoch,
                            vec![(instrument, view.checkpoint())],
                        )
                        .await
                    {
                        Ok(response) if response.is_ok() => {
                            last_checkpoint_ms = now;
                            next_checkpoint_attempt_ms = 0;
                            stale_checkpoint_rejections = 0;
                            checkpoint_backoff.reset();
                            if let Some(recovered) = checkpoint_failures.succeed() {
                                info!(
                                    attempts = recovered.attempts,
                                    elapsed_ms = recovered.elapsed_ms,
                                    suppressed = recovered.suppressed,
                                    "mark checkpoint recovered"
                                );
                            }
                            info!(epoch = checkpoint_epoch, "mark checkpoint written");
                        }
                        Ok(response) => {
                            if matches!(
                                response.outcome,
                                PerpOutcome::Rejected {
                                    code: PerpErrorCode::StaleMark
                                }
                            ) {
                                // Another instrument's worker shares this
                                // ledger-global epoch and occasionally commits
                                // a few milliseconds ahead of us. Retry on the
                                // next mark tick with a fresh epoch instead of
                                // treating the transient race as an incident.
                                stale_checkpoint_rejections =
                                    stale_checkpoint_rejections.saturating_add(1);
                                next_checkpoint_attempt_ms = 0;
                                if stale_checkpoint_rejections < 5 {
                                    continue;
                                }
                            } else {
                                stale_checkpoint_rejections = 0;
                            }
                            next_checkpoint_attempt_ms =
                                now + checkpoint_backoff.next_delay().as_millis() as u64;
                            if let Some(notice) = checkpoint_failures.fail() {
                                warn!(
                                    ?response.outcome,
                                    attempts = notice.attempts,
                                    elapsed_ms = notice.elapsed_ms,
                                    suppressed = notice.suppressed,
                                    "mark checkpoint rejected; will retry with backoff"
                                );
                            }
                        }
                        Err(error) => {
                            next_checkpoint_attempt_ms =
                                now + checkpoint_backoff.next_delay().as_millis() as u64;
                            if let Some(notice) = checkpoint_failures.fail() {
                                warn!(
                                    %error,
                                    attempts = notice.attempts,
                                    elapsed_ms = notice.elapsed_ms,
                                    suppressed = notice.suppressed,
                                    "mark checkpoint failed; will retry with backoff"
                                );
                            }
                        }
                    }
                }
            }
        }))
    } else {
        None
    };
    let mut mark_failures = FailureLog::new(Duration::from_secs(30));
    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            _ = matchengine_perp_ledger::shutdown_signal() => {
                info!("perp mark service shutting down");
                server.abort();
                if let Some(feed) = &live_feed {
                    feed.abort();
                }
                if let Some(task) = &trigger_task {
                    task.abort();
                }
                if let Some(task) = &risk_task {
                    task.abort();
                }
                return Ok(());
            }
        }
        let now_ms = now_ms();
        let mut quotes = if let Some(feed) = &live_feed {
            feed.snapshot()
        } else {
            match &opt.source_file {
                Some(path) => match load_quotes(path) {
                    Ok(quotes) => quotes,
                    Err(error) => {
                        warn!(path = %path.display(), %error, "cannot load mark source file");
                        continue;
                    }
                },
                None => mock.quotes(&spec, now_ms),
            }
        };
        if opt.binance_index {
            quotes.retain(|quote| quote.venue == "binance");
        }
        let mut view = engine.observe(opt.instrument, &quotes, &config, now_ms);
        if let Some(risk) = risk_cache.read().expect("risk cache").as_ref() {
            view.open_interest = risk.open_interest;
            view.insurance_balance = risk
                .insurance
                .as_ref()
                .map_or(Fixed::ZERO, |fund| fund.balance);
            view.funding_epoch = risk.funding.as_ref().map_or(0, |funding| funding.epoch);
        }
        if opt.binance_index && view.index > Fixed::ZERO {
            // D6 MVP: the published mark is the Binance index price itself.
            view.mark = view.index;
        }
        if view.healthy {
            if let Some(recovered) = mark_failures.succeed() {
                info!(
                    instrument = view.instrument,
                    attempts = recovered.attempts,
                    elapsed_ms = recovered.elapsed_ms,
                    suppressed = recovered.suppressed,
                    "mark healthy again"
                );
            }
            info!(
                instrument = view.instrument,
                epoch = view.epoch,
                mark = %view.mark,
                index = %view.index,
                sources = ?view.sources,
                "mark published"
            );
        } else if let Some(notice) = mark_failures.fail() {
            warn!(
                instrument = view.instrument,
                epoch = view.epoch,
                reason = %view.reason,
                attempts = notice.attempts,
                elapsed_ms = notice.elapsed_ms,
                suppressed = notice.suppressed,
                "mark unhealthy"
            );
        }
        {
            let mut views = state.views.write().expect("mark state lock");
            views.insert(view.instrument, view.clone());
        }
        let _ = nats_tx.send(Some(view.clone()));
        let _ = view_tx.send(Some(view));
    }
}

/// One-shot source/mark sample for operators and live-source tests.
async fn probe(opt: &Opt) -> anyhow::Result<()> {
    let now = now_ms();
    let quotes = if opt.live {
        LiveSources::new(opt)?.probe_quotes().await
    } else if let Some(path) = &opt.source_file {
        load_quotes(path).map_err(anyhow::Error::msg)?
    } else {
        MockConfig::parse(opt)?.quotes_at(8 * 60 * 60 * 1000, now)
    };
    let config = MarkConfig {
        min_sources: opt.min_sources.max(1),
        max_source_deviation_bps: 500,
        max_mark_deviation_bps: 500,
        funding_interval_ms: 8 * 60 * 60 * 1000,
        basis_alpha: Fixed::from_raw(matchengine_raft::order_book::fixed::SCALE / 5),
        max_age_ms: 5_000,
    };
    let mut engine = MarkEngine::new();
    let view = engine.observe(opt.instrument, &quotes, &config, now);
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({ "quotes": quotes, "mark": view }))?
    );
    Ok(())
}

async fn wait_for_instrument(
    client: &PerpLedgerClient,
    instrument: u32,
) -> anyhow::Result<matchengine_perp_ledger::types::InstrumentSpec> {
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

/// One configured live venue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LiveVenue {
    Binance,
    Okx,
    Bybit,
    Gate,
}

impl LiveVenue {
    fn name(self) -> &'static str {
        match self {
            Self::Binance => "binance",
            Self::Okx => "okx",
            Self::Bybit => "bybit",
            Self::Gate => "gate",
        }
    }
}

/// Enabled live venues.
#[derive(Debug, Clone, Copy)]
struct LiveVenues {
    binance: bool,
    okx: bool,
    bybit: bool,
    gate: bool,
}

impl LiveVenues {
    fn parse(values: &[String]) -> anyhow::Result<Self> {
        let mut venues = Self {
            binance: false,
            okx: false,
            bybit: false,
            gate: false,
        };
        for value in values {
            for name in value.split(',') {
                match name.trim() {
                    "" => {}
                    "binance" => venues.binance = true,
                    "okx" => venues.okx = true,
                    "bybit" => venues.bybit = true,
                    "gate" | "gateio" => venues.gate = true,
                    other => anyhow::bail!(
                        "unknown live venue {other:?}; expected binance, okx, bybit or gate"
                    ),
                }
            }
        }
        anyhow::ensure!(
            venues.binance || venues.okx || venues.bybit || venues.gate,
            "at least one live venue is required"
        );
        Ok(venues)
    }

    fn kinds(&self) -> Vec<LiveVenue> {
        let mut venues = Vec::with_capacity(4);
        if self.binance {
            venues.push(LiveVenue::Binance);
        }
        if self.okx {
            venues.push(LiveVenue::Okx);
        }
        if self.bybit {
            venues.push(LiveVenue::Bybit);
        }
        if self.gate {
            venues.push(LiveVenue::Gate);
        }
        venues
    }

    fn enabled(&self, venue: LiveVenue) -> bool {
        match venue {
            LiveVenue::Binance => self.binance,
            LiveVenue::Okx => self.okx,
            LiveVenue::Bybit => self.bybit,
            LiveVenue::Gate => self.gate,
        }
    }

    fn names(&self) -> Vec<&'static str> {
        self.kinds().into_iter().map(LiveVenue::name).collect()
    }
}

/// Live multi-venue source adapters. Binance/OKX/Bybit use the optional proxy;
/// Gate is fetched directly so it still works when the proxy is unavailable.
/// Each enabled venue is refreshed by its own background task into
/// `LiveQuoteFeed`; a failed venue is omitted by the mark engine's freshness
/// filter rather than failing the whole publication tick.
struct LiveSources {
    http: reqwest::Client,
    direct_http: reqwest::Client,
    venues: LiveVenues,
    binance_url: String,
    binance_symbol: String,
    okx_url: String,
    okx_inst: String,
    okx_index: String,
    bybit_url: String,
    bybit_symbol: String,
    gate_url: String,
    gate_contract: String,
}

impl LiveSources {
    fn new(opt: &Opt) -> anyhow::Result<Self> {
        let venues = LiveVenues::parse(&opt.venues)?;
        let mut builder = reqwest::Client::builder()
            .timeout(Duration::from_secs(4))
            .user_agent("matchengine-perp-mark/0.1");
        if let Some(proxy) = &opt.proxy {
            builder = builder.proxy(
                reqwest::Proxy::all(proxy)
                    .with_context(|| format!("invalid live proxy {proxy:?}"))?,
            );
        }
        let http = builder.build().context("build mark HTTP client")?;
        let direct_http = reqwest::Client::builder()
            .timeout(Duration::from_millis(2_500))
            .user_agent("matchengine-perp-mark/0.1")
            .build()
            .context("build direct mark HTTP client")?;
        Ok(Self {
            http,
            direct_http,
            venues,
            binance_url: opt.binance_url.trim_end_matches('/').to_string(),
            binance_symbol: opt.binance_symbol.clone(),
            okx_url: opt.okx_url.trim_end_matches('/').to_string(),
            okx_inst: opt.okx_inst.clone(),
            okx_index: opt.okx_index.clone(),
            bybit_url: opt.bybit_url.trim_end_matches('/').to_string(),
            bybit_symbol: opt.bybit_symbol.clone(),
            gate_url: opt.gate_url.trim_end_matches('/').to_string(),
            gate_contract: opt.gate_contract.clone(),
        })
    }

    fn venue_names(&self) -> Vec<&'static str> {
        self.venues.names()
    }

    /// One-shot concurrent fetch used by `--probe`. Long-running mode uses
    /// `LiveQuoteFeed` instead so network latency never blocks mark ticks.
    async fn probe_quotes(&self) -> Vec<VenueQuote> {
        let (binance, okx, bybit, gate) = tokio::join!(
            self.probe_venue(LiveVenue::Binance),
            self.probe_venue(LiveVenue::Okx),
            self.probe_venue(LiveVenue::Bybit),
            self.probe_venue(LiveVenue::Gate),
        );
        [binance, okx, bybit, gate].into_iter().flatten().collect()
    }

    async fn probe_venue(&self, venue: LiveVenue) -> Option<VenueQuote> {
        if !self.venues.enabled(venue) {
            return None;
        }
        match self.fetch(venue).await {
            Ok(quote) => Some(quote),
            Err(error) => {
                warn!(venue = venue.name(), %error, "mark source unavailable");
                None
            }
        }
    }

    async fn fetch(&self, venue: LiveVenue) -> Result<VenueQuote, String> {
        match venue {
            LiveVenue::Binance => self.binance().await,
            LiveVenue::Okx => self.okx().await,
            LiveVenue::Bybit => self.bybit().await,
            LiveVenue::Gate => self.gate().await,
        }
    }

    async fn get_json(&self, url: String) -> Result<Value, String> {
        Self::get_json_with(&self.http, url).await
    }

    async fn get_json_direct(&self, url: String) -> Result<Value, String> {
        Self::get_json_with(&self.direct_http, url).await
    }

    async fn get_json_with(client: &reqwest::Client, url: String) -> Result<Value, String> {
        match client.get(&url).send().await {
            Ok(response) if response.status().is_success() => response
                .json::<Value>()
                .await
                .map_err(|error| format!("{url}: decode: {error}")),
            Ok(response) => Err(format!("{url}: HTTP {}", response.status())),
            Err(error) => Err(format!("{url}: {error}")),
        }
    }

    async fn binance(&self) -> Result<VenueQuote, String> {
        let premium = self
            .get_json(format!(
                "{}/fapi/v1/premiumIndex?symbol={}",
                self.binance_url, self.binance_symbol
            ))
            .await?;
        let book = self
            .get_json(format!(
                "{}/fapi/v1/ticker/bookTicker?symbol={}",
                self.binance_url, self.binance_symbol
            ))
            .await?;
        let ticker = self
            .get_json(format!(
                "{}/fapi/v1/ticker/price?symbol={}",
                self.binance_url, self.binance_symbol
            ))
            .await?;
        // Timestamp at response completion, not request start, so a slow fetch
        // cannot enter the cache with an already aged timestamp.
        let timestamp_ms = now_ms();
        binance_quote(&premium, &book, &ticker, timestamp_ms)
            .ok_or_else(|| "binance payload missing required quote fields".to_string())
    }

    async fn okx(&self) -> Result<VenueQuote, String> {
        let (mark, index, ticker, funding) = tokio::join!(
            self.get_json(format!(
                "{}/api/v5/public/mark-price?instId={}",
                self.okx_url, self.okx_inst
            )),
            self.get_json(format!(
                "{}/api/v5/market/index-tickers?instId={}",
                self.okx_url, self.okx_index
            )),
            self.get_json(format!(
                "{}/api/v5/market/ticker?instId={}",
                self.okx_url, self.okx_inst
            )),
            self.get_json(format!(
                "{}/api/v5/public/funding-rate?instId={}",
                self.okx_url, self.okx_inst
            )),
        );
        let (mark, index, ticker, funding) = (mark?, index?, ticker?, funding?);
        let timestamp_ms = now_ms();
        okx_quote(&mark, &index, &ticker, &funding, timestamp_ms)
            .ok_or_else(|| "okx payload missing required quote fields".to_string())
    }

    async fn bybit(&self) -> Result<VenueQuote, String> {
        let tickers = self
            .get_json(format!(
                "{}/v5/market/tickers?category=linear&symbol={}",
                self.bybit_url, self.bybit_symbol
            ))
            .await?;
        let timestamp_ms = now_ms();
        bybit_quote(&tickers, timestamp_ms)
            .ok_or_else(|| "bybit payload missing required quote fields".to_string())
    }

    async fn gate(&self) -> Result<VenueQuote, String> {
        let (tickers, contract) = tokio::join!(
            self.get_json_direct(format!(
                "{}/api/v4/futures/usdt/tickers?contract={}",
                self.gate_url, self.gate_contract
            )),
            self.get_json_direct(format!(
                "{}/api/v4/futures/usdt/contracts/{}",
                self.gate_url, self.gate_contract
            )),
        );
        let (tickers, contract) = (tickers?, contract?);
        let timestamp_ms = now_ms();
        gate_quote(&tickers, &contract, timestamp_ms)
            .ok_or_else(|| "gate payload missing required quote fields".to_string())
    }
}

/// Latest successfully fetched quote per venue plus the refresh tasks.
struct LiveQuoteFeed {
    quotes: Arc<RwLock<BTreeMap<String, VenueQuote>>>,
    order: Vec<&'static str>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl LiveQuoteFeed {
    fn start(sources: Arc<LiveSources>, refresh: Duration) -> Self {
        let quotes = Arc::new(RwLock::new(BTreeMap::new()));
        let order = sources.venue_names();
        let refresh = refresh.max(Duration::from_millis(10));
        let mut tasks = Vec::with_capacity(order.len());
        for venue in sources.venues.kinds() {
            let sources_for_venue = sources.clone();
            let quotes_for_venue = quotes.clone();
            tasks.push(tokio::spawn(run_venue_feed(
                venue.name(),
                refresh,
                move || {
                    let sources = sources_for_venue.clone();
                    async move { sources.fetch(venue).await }
                },
                quotes_for_venue,
            )));
        }
        Self {
            quotes,
            order,
            tasks,
        }
    }

    /// Non-blocking snapshot in configured venue order. Freshness filtering
    /// still happens in `MarkEngine::observe`.
    fn snapshot(&self) -> Vec<VenueQuote> {
        let quotes = self.quotes.read().expect("live quote cache lock");
        self.order
            .iter()
            .filter_map(|venue| quotes.get(*venue).cloned())
            .collect()
    }

    fn abort(&self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

async fn run_venue_feed<F, Fut>(
    venue: &'static str,
    refresh: Duration,
    mut fetch: F,
    quotes: Arc<RwLock<BTreeMap<String, VenueQuote>>>,
) where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<VenueQuote, String>>,
{
    let mut failures = FailureLog::new(Duration::from_secs(30));
    let mut retry = Backoff::new(
        refresh.max(Duration::from_millis(100)),
        Duration::from_secs(15),
    );
    loop {
        match fetch().await {
            Ok(quote) => {
                if let Some(recovered) = failures.succeed() {
                    info!(
                        venue,
                        attempts = recovered.attempts,
                        elapsed_ms = recovered.elapsed_ms,
                        suppressed = recovered.suppressed,
                        "mark source recovered"
                    );
                }
                quotes
                    .write()
                    .expect("live quote cache lock")
                    .insert(venue.to_string(), quote);
                retry.reset();
                tokio::time::sleep(refresh).await;
            }
            Err(error) => {
                if let Some(notice) = failures.fail() {
                    warn!(
                        venue,
                        %error,
                        attempts = notice.attempts,
                        elapsed_ms = notice.elapsed_ms,
                        suppressed = notice.suppressed,
                        "mark source failed; keeping last cached quote"
                    );
                }
                tokio::time::sleep(retry.next_delay()).await;
            }
        }
    }
}

#[derive(Debug, Clone)]
struct MockConfig {
    index: Fixed,
    bid: Fixed,
    ask: Fixed,
    last: Fixed,
    funding: Fixed,
    venues: usize,
}

impl MockConfig {
    fn parse(opt: &Opt) -> anyhow::Result<Self> {
        Ok(Self {
            index: parse_fixed("mock-index", &opt.mock_index)?,
            bid: parse_fixed("mock-bid", &opt.mock_bid)?,
            ask: parse_fixed("mock-ask", &opt.mock_ask)?,
            last: parse_fixed("mock-last", &opt.mock_last)?,
            funding: parse_fixed("mock-funding", &opt.mock_funding)?,
            venues: opt.mock_venues.clamp(1, 3),
        })
    }

    fn quotes(
        &self,
        spec: &matchengine_perp_ledger::types::InstrumentSpec,
        now_ms: u64,
    ) -> Vec<VenueQuote> {
        self.quotes_at(spec.funding_interval_ms, now_ms)
    }

    fn quotes_at(&self, funding_interval_ms: u64, now_ms: u64) -> Vec<VenueQuote> {
        let next_funding_ms = now_ms.saturating_add(funding_interval_ms / 2);
        mock_quotes(
            &MockQuoteSpec {
                index: self.index,
                bid: self.bid,
                ask: self.ask,
                last: self.last,
                funding_rate: self.funding,
                next_funding_ms,
                venues: self.venues,
            },
            now_ms,
        )
    }
}

fn parse_fixed(field: &str, value: &str) -> anyhow::Result<Fixed> {
    value
        .parse::<Fixed>()
        .with_context(|| format!("invalid {field} {value:?}"))
}

fn load_quotes(path: &PathBuf) -> Result<Vec<VenueQuote>, String> {
    let raw = std::fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    parse_quotes(&raw)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// `<prefix>.mark.<instrument>` subject for the public mark feed.
fn mark_subject(prefix: &str, instrument: u32) -> anyhow::Result<String> {
    let prefix = prefix.trim().trim_matches('.');
    anyhow::ensure!(!prefix.is_empty(), "NATS subject prefix is empty");
    anyhow::ensure!(
        prefix
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')),
        "NATS subject prefix contains an unsupported character"
    );
    anyhow::ensure!(
        !prefix.split('.').any(str::is_empty),
        "NATS subject prefix contains an empty token"
    );
    Ok(format!("{prefix}.mark.{instrument}"))
}

/// Publishes the latest `MarkView` to Core NATS until the process exits.
///
/// Core NATS is at-most-once; the market-data service keeps its HTTP poll as a
/// fallback and marks the view stale when the subject goes quiet. The publisher
/// reconnects independently, so a NATS outage never stops mark computation,
/// triggers or checkpoints.
async fn publish_mark_feed(
    url: String,
    subject: String,
    mut views: watch::Receiver<Option<MarkView>>,
) {
    let mut backoff = Backoff::new(Duration::from_secs(1), Duration::from_secs(30));
    let mut connect_failures = FailureLog::new(Duration::from_secs(30));
    loop {
        match async_nats::connect(&url).await {
            Ok(client) => {
                backoff.reset();
                if let Some(recovered) = connect_failures.succeed() {
                    info!(
                        attempts = recovered.attempts,
                        elapsed_ms = recovered.elapsed_ms,
                        suppressed = recovered.suppressed,
                        "mark NATS publisher connect recovered"
                    );
                }
                info!(%url, %subject, "mark NATS publisher connected");
                let mut failed = false;
                let initial = { views.borrow_and_update().clone() };
                if let Some(view) = initial
                    && let Err(error) = publish_view(&client, &subject, &view).await
                {
                    warn!(%error, %subject, "mark NATS publish failed");
                    failed = true;
                }
                while !failed {
                    if views.changed().await.is_err() {
                        return;
                    }
                    let Some(view) = views.borrow_and_update().clone() else {
                        continue;
                    };
                    if let Err(error) = publish_view(&client, &subject, &view).await {
                        warn!(%error, %subject, "mark NATS publish failed; reconnecting");
                        failed = true;
                    }
                }
            }
            Err(error) => {
                if let Some(notice) = connect_failures.fail() {
                    warn!(
                        %url,
                        %error,
                        attempts = notice.attempts,
                        elapsed_ms = notice.elapsed_ms,
                        suppressed = notice.suppressed,
                        "mark NATS publisher connect failed; retrying with backoff"
                    );
                }
            }
        }
        tokio::time::sleep(backoff.next_delay()).await;
    }
}

async fn publish_view(
    client: &async_nats::Client,
    subject: &str,
    view: &MarkView,
) -> Result<(), async_nats::PublishError> {
    let payload = serde_json::to_vec(view).expect("MarkView serializes");
    client.publish(subject.to_string(), payload.into()).await
}

async fn health() -> impl IntoResponse {
    (StatusCode::OK, Json(json!({"status": "ok"})))
}

async fn ready(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let now = now_ms();
    let max_age_ms = state.max_age_ms.load(Ordering::Acquire);
    let healthy = max_age_ms > 0
        && state
            .views
            .read()
            .expect("mark state lock")
            .values()
            .any(|view| view.fresh_at(now, max_age_ms));
    if healthy {
        (StatusCode::OK, Json(json!({"ready": true})))
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"ready": false})),
        )
    }
}

async fn marks(State(state): State<Arc<AppState>>) -> Json<Value> {
    let views: Vec<MarkView> = state
        .views
        .read()
        .expect("mark state lock")
        .values()
        .cloned()
        .collect();
    Json(json!({ "marks": views }))
}

async fn mark(
    State(state): State<Arc<AppState>>,
    Path(instrument): Path<u32>,
) -> impl IntoResponse {
    let view = state
        .views
        .read()
        .expect("mark state lock")
        .get(&instrument)
        .cloned();
    match view {
        Some(view) => (StatusCode::OK, Json(view)).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "mark not published"})),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mark_subject_appends_the_instrument() {
        assert_eq!(
            mark_subject("md.eu-1.perp", 1).unwrap(),
            "md.eu-1.perp.mark.1"
        );
        assert_eq!(
            mark_subject(".md.eu-1.perp.", 2).unwrap(),
            "md.eu-1.perp.mark.2"
        );
    }

    #[test]
    fn mark_subject_rejects_wildcards_and_empty_prefixes() {
        assert!(mark_subject("", 1).is_err());
        assert!(mark_subject("md..perp", 1).is_err());
        assert!(mark_subject("md.*.perp", 1).is_err());
        assert!(mark_subject("md.>.perp", 1).is_err());
    }

    #[tokio::test]
    async fn health_stays_up_while_waiting_for_the_ledger() {
        let state = Arc::new(AppState {
            views: RwLock::new(BTreeMap::new()),
            max_age_ms: AtomicU64::new(0),
        });
        assert_eq!(health().await.into_response().status(), StatusCode::OK);
        assert_eq!(
            ready(State(state)).await.into_response().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    fn test_quote(venue: &str, timestamp_ms: u64) -> VenueQuote {
        VenueQuote {
            venue: venue.to_string(),
            index: "60000".parse().unwrap(),
            bid: "59990".parse().unwrap(),
            ask: "60010".parse().unwrap(),
            last: "60000".parse().unwrap(),
            funding_rate: "0.0001".parse().unwrap(),
            next_funding_ms: timestamp_ms.saturating_add(3_600_000),
            timestamp_ms,
        }
    }

    fn test_mark_config(max_age_ms: u64) -> MarkConfig {
        MarkConfig {
            min_sources: 1,
            max_source_deviation_bps: 500,
            max_mark_deviation_bps: 500,
            funding_interval_ms: 8 * 60 * 60 * 1000,
            basis_alpha: Fixed::from_raw(matchengine_raft::order_book::fixed::SCALE / 5),
            max_age_ms,
        }
    }

    #[tokio::test]
    async fn live_quote_timestamp_is_taken_when_the_response_completes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = axum::Router::new().route(
            "/v5/market/tickers",
            get(|| async {
                tokio::time::sleep(Duration::from_millis(75)).await;
                Json(json!({
                    "result": {
                        "list": [{
                            "indexPrice": "60000",
                            "bid1Price": "59990",
                            "ask1Price": "60010",
                            "lastPrice": "60000",
                            "fundingRate": "0.0001",
                            "nextFundingTime": "1796630400000"
                        }]
                    }
                }))
            }),
        );
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let opt = Opt::parse_from([
            "perp-mark",
            "--live",
            "--venues",
            "bybit",
            "--bybit-url",
            &format!("http://{addr}"),
        ]);
        let sources = LiveSources::new(&opt).unwrap();
        let started = now_ms();
        let quote = sources.fetch(LiveVenue::Bybit).await.expect("bybit quote");
        assert_eq!(quote.venue, "bybit");
        assert!(
            quote.timestamp_ms >= started.saturating_add(60),
            "timestamp must be taken after the delayed response: started={started} quote={}",
            quote.timestamp_ms
        );
        server.abort();
    }

    #[tokio::test]
    async fn slow_or_failing_venue_neither_blocks_ticks_nor_bypasses_freshness() {
        let gate_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ticker_calls = gate_calls.clone();
        let contract_calls = gate_calls.clone();
        let app = axum::Router::new()
            .route(
                "/v5/market/tickers",
                get(|| async {
                    Json(json!({
                        "result": {
                            "list": [{
                                "indexPrice": "60000",
                                "bid1Price": "59990",
                                "ask1Price": "60010",
                                "lastPrice": "60000",
                                "fundingRate": "0.0001",
                                "nextFundingTime": "1796630400000"
                            }]
                        }
                    }))
                }),
            )
            .route(
                "/api/v4/futures/usdt/tickers",
                get(move || {
                    let calls = ticker_calls.clone();
                    async move {
                        if calls.fetch_add(1, Ordering::SeqCst) < 2 {
                            Json(json!([{
                                "last": "60000",
                                "funding_rate": "0.0001",
                                "index_price": "60000",
                                "highest_bid": "59990",
                                "lowest_ask": "60010"
                            }]))
                        } else {
                            // The second Gate refresh hangs like the slow DNS
                            // path; the tick loop must keep publishing from
                            // other venues while this request is pending.
                            tokio::time::sleep(Duration::from_secs(30)).await;
                            Json(json!([]))
                        }
                    }
                }),
            )
            .route(
                "/api/v4/futures/usdt/contracts/{contract}",
                get(move || {
                    let calls = contract_calls.clone();
                    async move {
                        if calls.fetch_add(1, Ordering::SeqCst) < 2 {
                            Json(json!({
                                "name": "BTC_USDT",
                                "funding_next_apply": 1796630400u64
                            }))
                        } else {
                            tokio::time::sleep(Duration::from_secs(30)).await;
                            Json(json!({}))
                        }
                    }
                }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let base = format!("http://{addr}");
        let opt = Opt::parse_from([
            "perp-mark",
            "--live",
            "--venues",
            "bybit,gate",
            "--bybit-url",
            &base,
            "--gate-url",
            &base,
        ]);
        let feed = LiveQuoteFeed::start(
            Arc::new(LiveSources::new(&opt).unwrap()),
            Duration::from_millis(10),
        );
        tokio::time::timeout(Duration::from_millis(500), async {
            loop {
                if feed.snapshot().len() == 2 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("initial bybit and gate quotes");

        // Let the cached Gate quote age past the freshness window while its
        // second fetch is stuck; bybit keeps refreshing.
        tokio::time::sleep(Duration::from_millis(150)).await;
        let config = test_mark_config(80);
        let mut engine = MarkEngine::new();
        let snapshot = feed.snapshot();
        assert!(
            snapshot.iter().any(|quote| quote.venue == "gate"),
            "last-good Gate quote stays cached for audit/backoff"
        );
        let view = engine.observe(1, &snapshot, &config, now_ms());
        assert!(view.healthy, "{view:?}");
        assert_eq!(view.sources, ["bybit"]);

        // Healthy mark ticks keep running promptly while Gate is still pending.
        let deadline = tokio::time::Instant::now() + Duration::from_millis(150);
        let mut healthy_ticks = 0usize;
        while tokio::time::Instant::now() < deadline {
            let view = engine.observe(1, &feed.snapshot(), &config, now_ms());
            if view.healthy && view.sources == ["bybit"] {
                healthy_ticks += 1;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            healthy_ticks >= 3,
            "expected healthy ticks with stuck Gate source, got {healthy_ticks}"
        );
        feed.abort();
        server.abort();
    }

    #[tokio::test]
    async fn failed_source_keeps_last_quote_but_engine_filters_it_once_stale() {
        let cache = Arc::new(RwLock::new(BTreeMap::new()));
        let old_ts = 1_000_000u64;
        cache
            .write()
            .unwrap()
            .insert("slow".to_string(), test_quote("slow", old_ts));
        let (failed_tx, failed_rx) = tokio::sync::oneshot::channel();
        let mut failed_tx = Some(failed_tx);
        let task = tokio::spawn(run_venue_feed(
            "slow",
            Duration::from_millis(10),
            move || {
                let failed_tx = failed_tx.take();
                async move {
                    if let Some(tx) = failed_tx {
                        let _ = tx.send(());
                    }
                    Err("venue down".to_string())
                }
            },
            cache.clone(),
        ));
        failed_rx.await.expect("first failed fetch");
        let quotes: Vec<VenueQuote> = cache.read().unwrap().values().cloned().collect();
        assert_eq!(quotes.len(), 1);
        assert_eq!(quotes[0].timestamp_ms, old_ts);

        let config = test_mark_config(50);
        let mut engine = MarkEngine::new();
        let fresh = engine.observe(1, &quotes, &config, old_ts + 50);
        assert!(fresh.healthy, "{fresh:?}");
        let stale = engine.observe(1, &quotes, &config, old_ts + 51);
        assert!(!stale.healthy, "stale cached quote must not be accepted");
        assert!(stale.reason.contains("fresh"), "{}", stale.reason);
        task.abort();
    }
}
