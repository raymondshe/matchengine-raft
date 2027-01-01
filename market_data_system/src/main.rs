//! Standalone market-data system binary.

use std::collections::HashMap;
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use matchengine_marketdata::AeronSpec;
use matchengine_marketdata::BoxedSource;
use matchengine_marketdata::Config;
use matchengine_marketdata::DiscoveryConfig;
use matchengine_marketdata::K8sDiscoveryConfig;
use matchengine_marketdata::NatsSpec;
use matchengine_marketdata::SnapshotRequester;
use matchengine_marketdata::SymbolSpec;
use matchengine_marketdata::archive_path;
use matchengine_marketdata::archive_source;
use matchengine_marketdata::config::MAX_HISTORY_SNAPSHOT_BARS;
use matchengine_marketdata::config::MarkSourceSpec;
use matchengine_marketdata::config::history_table_name;
use matchengine_marketdata::config::validate_history_symbol;
use matchengine_marketdata::jsonl_source;
use matchengine_marketdata::nats_source;
use matchengine_marketdata::start_with_snapshot_requesters;

#[derive(Parser, Debug)]
#[clap(about = "Serve Binance-style WebSocket market data from one or more engine feeds")]
struct Opt {
    /// HTTP/WebSocket listener.
    #[clap(long, default_value = "127.0.0.1:24700")]
    addr: String,

    /// Symbol spec `name:id:base:quote`, repeatable (e.g. eurusd:0:EUR:USD).
    #[clap(long = "symbol", value_name = "NAME:ID:BASE:QUOTE")]
    symbols: Vec<String>,

    /// Read symbol registrations from Kubernetes `MarketDataRegistration` CRs.
    /// The CRs live in etcd and are listed read-only through the API server.
    #[clap(long)]
    discovery_k8s: bool,

    /// Override the Kubernetes API URL (defaults to the in-cluster service).
    #[clap(long)]
    discovery_k8s_api: Option<String>,

    /// Namespace to list registration CRs from (defaults to POD_NAMESPACE).
    #[clap(long, env = "POD_NAMESPACE")]
    discovery_k8s_namespace: Option<String>,

    /// Registration CR list poll cadence in milliseconds.
    #[clap(long, default_value_t = 2000)]
    discovery_k8s_poll_ms: u64,

    /// ServiceAccount bearer-token file for the Kubernetes API.
    #[clap(long)]
    discovery_k8s_token_file: Option<String>,

    /// CA bundle for the Kubernetes API server.
    #[clap(long)]
    discovery_k8s_ca_file: Option<String>,

    /// Optional label selector for the registration CR list.
    #[clap(long)]
    discovery_k8s_selector: Option<String>,

    /// Watched JSON registration file (bare metal and tests).
    #[clap(long, env = "MARKET_DATA_DISCOVERY_FILE")]
    discovery_file: Option<PathBuf>,

    /// Last accepted registration snapshot, loaded before transports connect
    /// and rewritten after changes. Defaults to none.
    #[clap(long, env = "MARKET_DATA_DISCOVERY_STATE")]
    discovery_state: Option<PathBuf>,

    /// NATS discovery bus URL for register/heartbeat/retire announcements.
    #[clap(long, env = "MARKET_DATA_DISCOVERY_NATS")]
    discovery_nats_url: Option<String>,

    /// NATS JetStream URL for the durable KV registry; defaults to
    /// `--discovery-nats-url`.
    #[clap(long, env = "MARKET_DATA_DISCOVERY_NATS_KV_URL")]
    discovery_nats_kv_url: Option<String>,

    /// JetStream KV bucket used as the durable registration registry. When
    /// set, the announce/probe bus is not started.
    #[clap(long, env = "MARKET_DATA_DISCOVERY_NATS_KV_BUCKET")]
    discovery_nats_kv_bucket: Option<String>,

    /// Replicas for a KV bucket created by this process. Use 3 on the
    /// three-pod NATS cluster.
    #[clap(
        long,
        default_value_t = 1,
        env = "MARKET_DATA_DISCOVERY_NATS_KV_REPLICAS"
    )]
    discovery_nats_kv_replicas: usize,

    /// NATS feed URL for discovered symbols; defaults to `--nats-url`.
    #[clap(long, env = "MARKET_DATA_DISCOVERY_NATS_FEED")]
    discovery_nats_feed_url: Option<String>,

    /// Registration cell scope; documents for another cell are quarantined.
    #[clap(long, default_value = "local", env = "MARKET_DATA_DISCOVERY_CELL")]
    discovery_cell: String,

    /// Heartbeat freshness window for discovered symbols.
    #[clap(long, default_value_t = 3000)]
    discovery_ttl_ms: u64,

    /// Grace after a stale heartbeat before the feed is stopped.
    #[clap(long, default_value_t = 30000)]
    discovery_grace_ms: u64,

    /// Maximum number of live discovered symbols.
    #[clap(long, default_value_t = 256)]
    discovery_max_symbols: usize,

    /// Initial backoff before retrying a transient discovered-feed start
    /// failure, in milliseconds.
    #[clap(long, default_value_t = 500, env = "MARKET_DATA_DISCOVERY_RETRY_MS")]
    discovery_retry_ms: u64,

    /// Maximum exponential backoff for discovered-feed retries, in milliseconds.
    #[clap(
        long,
        default_value_t = 30000,
        env = "MARKET_DATA_DISCOVERY_RETRY_MAX_MS"
    )]
    discovery_retry_max_ms: u64,

    /// Perpetual mark source `symbol:instrument:base-url`, repeatable. The
    /// service polls `<base-url>/v1/mark/<instrument>` as the synchronous
    /// fallback and serves `<symbol>@markPrice` / `@markPrice@1s`.
    #[clap(long = "mark-url", value_name = "SYMBOL:INSTRUMENT:URL")]
    mark_urls: Vec<String>,

    /// Perpetual mark source over NATS `symbol:instrument:subject`,
    /// repeatable. The subject carries the latest `MarkView` JSON from
    /// `perp-mark` and is the primary fan-out path.
    #[clap(long = "mark-nats", value_name = "SYMBOL:INSTRUMENT:SUBJECT")]
    mark_nats: Vec<String>,

    /// NATS URL for mark sources; defaults to `--nats-url`.
    #[clap(long, env = "MARK_NATS_URL")]
    mark_nats_url: Option<String>,

    /// Mark source poll cadence in milliseconds.
    #[clap(long, default_value_t = 1000)]
    mark_poll_ms: u64,

    /// Options mark/index source underlying code, e.g. `QQQ`. Enables
    /// `<underlying>@optionMarkPrice` and `!index@arr`. Each pricer `MarkView`
    /// entry is routed to the discovered contract by its public symbol.
    #[clap(long)]
    options_mark_underlying: Option<String>,

    /// Options-ledger underlying id used by the pricer `/v1/mark/<id>` route.
    #[clap(long)]
    options_mark_underlying_id: Option<u32>,

    /// Options pricer base URL, e.g. `http://options-pricer:24810`.
    #[clap(long)]
    options_mark_url: Option<String>,

    /// Exact NATS subject carrying the pricer `MarkView` JSON.
    #[clap(long)]
    options_mark_nats_subject: Option<String>,

    /// Options mark poll/watchdog cadence in milliseconds.
    #[clap(long, default_value_t = 1000)]
    options_mark_poll_ms: u64,

    /// Optional options open-interest source (the BFF's public
    /// `/eapi/v1/openInterest` URL). Polled every 60 s.
    #[clap(long)]
    options_mark_oi_url: Option<String>,

    /// Engine market-data JSONL file, repeatable and aligned with --symbol.
    #[clap(long, env = "MARKET_DATA_LOG")]
    market_data_log: Vec<PathBuf>,

    /// Record every consumed message to `<dir>/<symbol>.jsonl`.
    #[clap(long, env = "MARKET_DATA_ARCHIVE_DIR")]
    archive_dir: Option<PathBuf>,

    /// Replay `<dir>/<symbol>.jsonl` instead of a live source.
    #[clap(long, env = "MARKET_DATA_REPLAY_DIR")]
    replay_dir: Option<PathBuf>,

    /// NATS server URL for the direct Profile N source (one URL serves every symbol).
    #[clap(long, env = "NATS_URL")]
    nats_url: Option<String>,

    /// NATS subject prefix per symbol, including cell and feed group
    /// (repeat once per `--symbol`).
    #[clap(long, env = "NATS_SUBJECT_PREFIX")]
    nats_subject_prefix: Vec<String>,

    /// First NATS stream id per symbol; repeat once per `--symbol` (default 2001).
    #[clap(long, value_name = "ID", default_value = "2001")]
    nats_stream_base: Vec<u16>,

    /// Aeron channel per symbol (one value is reused for every symbol).
    #[clap(long, env = "AERON_CHANNEL")]
    aeron_channel: Vec<String>,

    /// First Aeron stream id per symbol; repeat once per `--symbol` (default 2001).
    #[clap(long, value_name = "ID", default_value = "2001")]
    aeron_stream_base: Vec<u16>,

    /// Aeron media-driver directory per symbol (one value is reused).
    #[clap(long, env = "AERON_DIR")]
    aeron_dir: Vec<String>,

    /// Start an embedded media driver (demos/tests).
    #[clap(long)]
    aeron_embedded_driver: bool,

    /// Kline intervals to accept, in milliseconds.
    #[clap(long, value_delimiter = ',', default_value = "1000,60000")]
    bar_intervals_ms: Vec<u64>,

    /// All-market ticker array cadence in milliseconds (0 disables).
    #[clap(long, default_value_t = 1000)]
    all_market_interval_ms: u64,

    /// Maximum concurrent WebSocket connections.
    #[clap(long, default_value_t = 256)]
    max_connections: usize,

    /// Maximum live stream subscriptions across the process.
    #[clap(long, default_value_t = 16384)]
    max_subscriptions: usize,

    /// Maximum queued outbound bytes for one connection.
    #[clap(long, default_value_t = 1_048_576)]
    max_queue_bytes: usize,

    /// Maximum queued outbound bytes across all connections.
    #[clap(long, default_value_t = 268_435_456)]
    max_total_queue_bytes: usize,

    /// Timeout for one WebSocket write, ping/pong or close, in seconds.
    #[clap(long, default_value_t = 10)]
    write_timeout_secs: u64,

    /// Maximum streams on a terminal multi-symbol connection (Binance uses 1024).
    #[clap(long, default_value_t = 1024)]
    max_streams: usize,

    /// Maximum streams on a fast single-symbol connection.
    #[clap(long, default_value_t = 32)]
    fast_max_streams: usize,

    /// Serve only the fast single-symbol profile (disable `/ws` and `/stream`).
    #[clap(long)]
    fast_only: bool,

    /// Terminal display conflation window for latest-value streams, in ms (0 disables).
    #[clap(long, default_value_t = 100)]
    terminal_conflation_ms: u64,

    /// Terminal per-connection frame budget for conflatable streams per second (0 disables).
    #[clap(long, default_value_t = 2000)]
    terminal_max_frames_per_second: u64,

    /// Per-connection sequenced queue capacity.
    #[clap(long, default_value_t = 1024)]
    queue: usize,

    /// Maximum concurrent `/klines` and `/bars` TDengine queries.
    #[clap(long, default_value_t = 64)]
    max_history_queries: usize,

    /// Expose engine extension streams (@sweep, @status, @lifecycle).
    ///
    /// Off by default so a public deployment serves the Binance-compatible
    /// stream catalogue only.
    #[clap(long)]
    extensions: bool,

    /// Disable the extension `@lifecycle` stream.
    #[clap(long)]
    no_lifecycle: bool,

    /// Server ping interval in seconds.
    #[clap(long, default_value_t = 180)]
    ping_secs: u64,

    /// Pong timeout in seconds.
    #[clap(long, default_value_t = 600)]
    pong_timeout_secs: u64,

    /// Forced reconnect lifetime in seconds (0 disables).
    #[clap(long, default_value_t = 86_400)]
    connection_lifetime_secs: u64,

    /// Mark a symbol not ready when no frame/heartbeat arrives within this window.
    #[clap(long, default_value_t = 30)]
    heartbeat_timeout_secs: u64,

    /// Depth levels in a subscribe-time snapshot.
    #[clap(long, default_value_t = 200)]
    snapshot_levels: usize,

    /// Enable the TDengine-backed historical bar tier (1s/1m rows and /klines).
    #[clap(long)]
    history: bool,
    /// Serve history reads only; do not start the TDengine bar writer.
    #[clap(long, default_value_t = false)]
    history_read_only: bool,
    /// taosAdapter endpoint for the historical store.
    #[clap(long, env = "TDENGINE_URL", default_value = "http://127.0.0.1:6041")]
    tdengine_url: String,
    #[clap(long, env = "TDENGINE_USER", default_value = "root")]
    tdengine_user: String,
    #[clap(long, env = "TDENGINE_PASSWORD", default_value = "taosdata")]
    tdengine_password: String,
    #[clap(long, env = "TDENGINE_DATABASE", default_value = "market_bars")]
    tdengine_database: String,
    /// Create the database and stables on startup.
    #[clap(long, default_value_t = true, action = clap::ArgAction::Set)]
    tdengine_auto_create: bool,
    #[clap(long, default_value_t = 1)]
    tdengine_vgroups: u32,
    #[clap(long, default_value_t = 1)]
    tdengine_replica: u32,
    #[clap(long, default_value_t = 3650)]
    tdengine_keep_days: u32,
    #[clap(long, default_value_t = 2000)]
    tdengine_batch_rows: usize,
    /// Event-time lag before a closed window is sealed.
    #[clap(long, default_value_t = 2000)]
    history_seal_lag_ms: u64,
    /// Bars per interval in a WS subscribe-time replay.
    #[clap(long, default_value_t = 500)]
    history_snapshot_bars: usize,
    /// Writer-local rolling trade spool directory.
    #[clap(
        long,
        env = "MARKET_DATA_SPOOL_DIR",
        default_value = "/tmp/market-data-spool"
    )]
    spool_dir: String,
    /// Days of raw trades retained in the spool.
    #[clap(long, env = "MARKET_DATA_SPOOL_DAYS", default_value_t = 7)]
    spool_days: u64,
    /// How far back `/bars?since=` may repair.
    #[clap(long, default_value_t = 3600)]
    repair_window_secs: u64,
    /// Re-append open gap notices at this cadence, in seconds (0 disables).
    #[clap(long, default_value_t = 86_400)]
    history_gap_refresh_secs: u64,
    /// Per-query TDengine deadline, in milliseconds.
    #[clap(long, default_value_t = 5_000)]
    tdengine_query_timeout_ms: u64,
    /// Initial circuit-breaker retry delay after TDengine failures.
    #[clap(long, default_value_t = 500)]
    tdengine_retry_ms: u64,
    /// Maximum circuit-breaker backoff delay, in milliseconds.
    #[clap(long, default_value_t = 30_000)]
    tdengine_retry_max_ms: u64,
    /// Consecutive transient TDengine failures before opening the circuit.
    #[clap(long, default_value_t = 3)]
    tdengine_failure_threshold: u32,
    /// Rows per bounded gap audit query page.
    #[clap(long, default_value_t = 512)]
    history_gap_page_limit: usize,
    /// Days of closed gap audit rows retained (open gaps are never pruned).
    #[clap(long, default_value_t = 30)]
    history_gap_retention_days: u64,
    /// Cadence for compacting bar_state to one current row per symbol.
    #[clap(long, default_value_t = 300)]
    history_state_prune_interval_secs: u64,
    /// Maximum wait before flushing pending 1s bars together; 0 flushes every tick.
    #[clap(
        long,
        env = "MARKET_DATA_HISTORY_FLUSH_DELAY_MS",
        default_value_t = 2000
    )]
    history_flush_delay_ms: u64,
    /// Maximum interval between routine bar_state checkpoints; 0 writes every tick.
    #[clap(
        long,
        env = "MARKET_DATA_HISTORY_CHECKPOINT_INTERVAL_MS",
        default_value_t = 5000
    )]
    history_checkpoint_interval_ms: u64,
    /// Maximum seal lag before history readiness reports degraded.
    #[clap(long, default_value_t = 120)]
    history_max_seal_lag_secs: u64,
    /// Enable per-symbol Kubernetes Leases with this name prefix (empty disables).
    #[clap(long, env = "MARKET_DATA_LEASE_PREFIX")]
    history_lease_prefix: Option<String>,
    #[clap(long, env = "MARKET_DATA_LEASE_NAMESPACE")]
    history_lease_namespace: Option<String>,
    #[clap(long, env = "MARKET_DATA_LEASE_IDENTITY")]
    history_lease_identity: Option<String>,
    #[clap(long, env = "MARKET_DATA_LEASE_TTL_SECS", default_value_t = 15)]
    history_lease_ttl_secs: u64,
    #[clap(long, env = "MARKET_DATA_LEASE_RENEW_MS", default_value_t = 5000)]
    history_lease_renew_ms: u64,
    /// Kubernetes API base URL for the history Lease. Empty uses the
    /// in-cluster service account. A mock/out-of-cluster endpoint may be
    /// unauthenticated.
    #[clap(long, env = "MARKET_DATA_LEASE_ENDPOINT")]
    history_lease_endpoint: Option<String>,
    #[clap(long, env = "MARKET_DATA_LEASE_TOKEN_FILE")]
    history_lease_token_file: Option<String>,
    #[clap(long, env = "MARKET_DATA_LEASE_CA_FILE")]
    history_lease_ca_file: Option<String>,
    /// Enable the REST tail: backfill closed windows with no stored row.
    #[clap(long, env = "MARKET_DATA_REST_TAIL")]
    history_rest_tail: bool,
    /// Upstream REST endpoint (Binance-compatible /api/v3/klines).
    #[clap(
        long,
        env = "MARKET_DATA_REST_TAIL_URL",
        default_value = "https://api.binance.com"
    )]
    history_rest_tail_url: String,
    /// Upstream symbol; empty derives an uppercase symbol from the local one.
    #[clap(long, env = "MARKET_DATA_REST_TAIL_SYMBOL", default_value = "")]
    history_rest_tail_symbol: String,
    #[clap(long, env = "MARKET_DATA_REST_TAIL_POLL_SECS", default_value_t = 60)]
    history_rest_tail_poll_secs: u64,
    #[clap(
        long,
        env = "MARKET_DATA_REST_TAIL_WEIGHT_PER_MIN",
        default_value_t = 750
    )]
    history_rest_tail_weight_per_min: u32,
    #[clap(long, env = "MARKET_DATA_REST_TAIL_PAGE_LIMIT", default_value_t = 1000)]
    history_rest_tail_page_limit: usize,
}

fn normalize_nats_prefix(raw: &str) -> Result<String, String> {
    let prefix = raw.trim().trim_end_matches('.');
    if prefix.is_empty() {
        return Err("--nats-subject-prefix must not be empty".to_string());
    }
    if prefix.starts_with('.') {
        return Err(format!(
            "--nats-subject-prefix must not start with '.': {raw}"
        ));
    }
    for token in prefix.split('.') {
        if token.is_empty() {
            return Err(format!(
                "--nats-subject-prefix must not contain empty tokens: {raw}"
            ));
        }
        if !token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        {
            return Err(format!(
                "--nats-subject-prefix tokens may contain only ASCII letters, digits, '_' or '-': {raw}"
            ));
        }
    }
    Ok(prefix.to_string())
}

fn parse_mark_instrument(raw: &str, flag: &str) -> Result<u32, String> {
    let instrument: u32 = raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid instrument in {flag}: {raw}"))?;
    if instrument == 0 {
        return Err(format!("{flag} instrument must be positive"));
    }
    Ok(instrument)
}

fn validate_mark_subject(subject: &str) -> Result<(), String> {
    if subject.is_empty() {
        return Err("mark NATS subject must not be empty".to_string());
    }
    if subject.len() > 512 {
        return Err("mark NATS subject is too long".to_string());
    }
    for token in subject.split('.') {
        if token.is_empty() {
            return Err("mark NATS subject must not contain empty tokens".to_string());
        }
        if !token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        {
            return Err(format!(
                "mark NATS subject tokens may contain only ASCII letters, digits, '_' or '-': {subject}"
            ));
        }
    }
    Ok(())
}

fn parse_symbol(raw: &str) -> Result<SymbolSpec, String> {
    let parts: Vec<&str> = raw.split(':').collect();
    if parts.len() != 4 {
        return Err(format!("--symbol must be name:id:base:quote (got {raw})"));
    }
    let symbol = parts[0].trim().to_ascii_lowercase();
    if symbol.is_empty() {
        return Err("--symbol name must not be empty".to_string());
    }
    if !symbol
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        return Err(format!(
            "--symbol name must contain only ASCII letters, digits, '_' or '-' (got {symbol})"
        ));
    }
    let symbol_id = parts[1]
        .parse()
        .map_err(|_| format!("invalid symbol id in --symbol {raw}"))?;
    Ok(SymbolSpec {
        symbol,
        symbol_id,
        base_asset: parts[2].to_string(),
        quote_asset: parts[3].to_string(),
    })
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let opt = Opt::parse();
    let discovery_configured = opt.discovery_file.is_some()
        || opt.discovery_k8s
        || opt.discovery_nats_url.is_some()
        || opt.discovery_nats_kv_bucket.is_some();
    if opt.symbols.is_empty() && !discovery_configured {
        return Err(
            "at least one --symbol or a discovery transport (--discovery-file, \
             --discovery-k8s, --discovery-nats-url or --discovery-nats-kv-bucket) is required"
                .into(),
        );
    }
    let mut symbols = Vec::with_capacity(opt.symbols.len());
    let mut seen = HashSet::new();
    let mut seen_ids = HashSet::new();
    for raw in &opt.symbols {
        let spec = parse_symbol(raw)?;
        if !seen.insert(spec.symbol.clone()) {
            return Err(format!("duplicate --symbol {}", spec.symbol).into());
        }
        if !seen_ids.insert(spec.symbol_id) {
            return Err(format!("duplicate --symbol id {}", spec.symbol_id).into());
        }
        symbols.push(spec);
    }

    let mut mark_sources: HashMap<String, MarkSourceSpec> = HashMap::new();
    let poll_ms = opt.mark_poll_ms.clamp(100, 60_000);
    for raw in &opt.mark_urls {
        let parts: Vec<&str> = raw.splitn(3, ':').collect();
        if parts.len() != 3 {
            return Err(
                format!("--mark-url must be symbol:instrument:base-url (got {raw})").into(),
            );
        }
        let symbol = parts[0].trim().to_ascii_lowercase();
        // A discovery-enabled service creates the symbol from its
        // `MarketDataRegistration` after startup; the mark source waits for
        // that runtime (see `server.rs`) instead of failing the deployment.
        if !discovery_configured && !symbols.iter().any(|spec| spec.symbol == symbol) {
            return Err(format!("--mark-url references unknown symbol {symbol}").into());
        }
        let instrument = parse_mark_instrument(parts[1], "--mark-url")?;
        let url = parts[2].trim().trim_end_matches('/').to_string();
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err(format!("--mark-url must be an http(s) URL (got {url})").into());
        }
        let entry = mark_sources
            .entry(symbol.clone())
            .or_insert_with(|| MarkSourceSpec {
                symbol: symbol.clone(),
                instrument,
                url: String::new(),
                nats_subject: None,
                poll_ms,
            });
        if entry.instrument != instrument {
            return Err(format!("conflicting instruments for mark source {symbol}").into());
        }
        if !entry.url.is_empty() {
            return Err(format!("duplicate --mark-url for {symbol}").into());
        }
        entry.url = url;
    }
    for raw in &opt.mark_nats {
        let parts: Vec<&str> = raw.splitn(3, ':').collect();
        if parts.len() != 3 {
            return Err(
                format!("--mark-nats must be symbol:instrument:subject (got {raw})").into(),
            );
        }
        let symbol = parts[0].trim().to_ascii_lowercase();
        if !discovery_configured && !symbols.iter().any(|spec| spec.symbol == symbol) {
            return Err(format!("--mark-nats references unknown symbol {symbol}").into());
        }
        let instrument = parse_mark_instrument(parts[1], "--mark-nats")?;
        let subject = parts[2].trim().to_string();
        validate_mark_subject(&subject)
            .map_err(|error| format!("--mark-nats {}: {error}", symbol))?;
        let entry = mark_sources
            .entry(symbol.clone())
            .or_insert_with(|| MarkSourceSpec {
                symbol: symbol.clone(),
                instrument,
                url: String::new(),
                nats_subject: None,
                poll_ms,
            });
        if entry.instrument != instrument {
            return Err(format!("conflicting instruments for mark source {symbol}").into());
        }
        if entry.nats_subject.is_some() {
            return Err(format!("duplicate --mark-nats for {symbol}").into());
        }
        entry.nats_subject = Some(subject);
    }
    let mark_nats_configured = mark_sources
        .values()
        .any(|spec| spec.nats_subject.is_some());
    let mark_nats_url = opt.mark_nats_url.clone().or_else(|| opt.nats_url.clone());
    if mark_nats_configured && mark_nats_url.is_none() {
        return Err("--mark-nats requires --mark-nats-url or --nats-url".into());
    }
    let mut mark_sources: Vec<MarkSourceSpec> = mark_sources.into_values().collect();
    mark_sources.sort_by(|a, b| a.symbol.cmp(&b.symbol));

    // Validate the historical-store identifiers at startup. The store sanitizes
    // '-' into '_' at the storage boundary, but names that cannot be sanitized
    // (too long, or colliding after sanitization) must fail here with a clear
    // message rather than deep inside `ensure_schema`.
    if opt.history {
        validate_history_symbol(&opt.tdengine_database)
            .map_err(|error| format!("--tdengine-database: {error}"))?;
        let mut tables = HashSet::new();
        for spec in &symbols {
            validate_history_symbol(&spec.symbol)
                .map_err(|error| format!("--symbol {}: {error}", spec.symbol))?;
            if !tables.insert(history_table_name(&spec.symbol)) {
                return Err(format!(
                    "--symbol {} collides with another symbol after sanitizing '-' to '_'",
                    spec.symbol
                )
                .into());
            }
        }
    }

    let mut config = Config::new(opt.addr, symbols.clone());
    if !opt.bar_intervals_ms.is_empty() {
        config.bar_intervals_ms = opt.bar_intervals_ms;
    }
    config.normalize_bar_intervals()?;
    config.all_market_interval_ms = opt.all_market_interval_ms;
    config.max_connections = opt.max_connections;
    config.max_subscriptions = opt.max_subscriptions.max(1);
    config.max_queue_bytes = opt.max_queue_bytes.max(1);
    config.max_total_queue_bytes = opt.max_total_queue_bytes.max(config.max_queue_bytes);
    config.write_timeout = Duration::from_secs(opt.write_timeout_secs.max(1));
    config.max_streams = opt.max_streams.max(1);
    config.fast_max_streams = opt.fast_max_streams.max(1);
    config.fast_only = opt.fast_only;
    config.terminal_conflation_ms = opt.terminal_conflation_ms;
    config.terminal_max_frames_per_second = opt.terminal_max_frames_per_second;
    config.queue = opt.queue.max(1);
    config.max_history_queries = opt.max_history_queries.max(1);
    config.extensions = opt.extensions;
    config.lifecycle = opt.extensions && !opt.no_lifecycle;
    config.ping_interval = Duration::from_secs(opt.ping_secs.max(1));
    config.pong_timeout = Duration::from_secs(opt.pong_timeout_secs.max(1));
    config.connection_lifetime = if opt.connection_lifetime_secs == 0 {
        Duration::from_secs(u64::MAX / 2)
    } else {
        Duration::from_secs(opt.connection_lifetime_secs)
    };
    config.heartbeat_timeout = Duration::from_secs(opt.heartbeat_timeout_secs.max(1));
    config.snapshot_levels = opt.snapshot_levels.max(1);
    config.mark_sources = mark_sources;
    config.mark_nats_url = mark_nats_url;
    let options_mark_requested = opt.options_mark_underlying.is_some()
        || opt.options_mark_underlying_id.is_some()
        || opt.options_mark_url.is_some()
        || opt.options_mark_nats_subject.is_some();
    if options_mark_requested {
        let code = opt
            .options_mark_underlying
            .as_deref()
            .map(str::trim)
            .filter(|code| !code.is_empty())
            .ok_or("--options-mark-underlying is required with options mark flags")?;
        let underlying_id = opt
            .options_mark_underlying_id
            .filter(|id| *id != 0)
            .ok_or("--options-mark-underlying-id is required with options mark flags")?;
        let url = opt
            .options_mark_url
            .as_deref()
            .map(str::trim)
            .map(|url| url.trim_end_matches('/').to_string())
            .unwrap_or_default();
        if !(url.is_empty() || url.starts_with("http://") || url.starts_with("https://")) {
            return Err("--options-mark-url must be an http(s) URL".into());
        }
        let subject = opt
            .options_mark_nats_subject
            .as_deref()
            .map(str::trim)
            .filter(|subject| !subject.is_empty())
            .map(str::to_string);
        if let Some(subject) = &subject {
            validate_mark_subject(subject)
                .map_err(|error| format!("--options-mark-nats-subject: {error}"))?;
        }
        if url.is_empty() && subject.is_none() {
            return Err(
                "an options mark source needs --options-mark-url or --options-mark-nats-subject"
                    .into(),
            );
        }
        if subject.is_some() && config.mark_nats_url.is_none() {
            return Err(
                "--options-mark-nats-subject requires --mark-nats-url or --nats-url".into(),
            );
        }
        let oi_url = opt
            .options_mark_oi_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .unwrap_or_default();
        if !(oi_url.is_empty() || oi_url.starts_with("http://") || oi_url.starts_with("https://")) {
            return Err("--options-mark-oi-url must be an http(s) URL".into());
        }
        config.options_mark = Some(matchengine_marketdata::config::OptionMarkSpec {
            underlying: code.to_ascii_lowercase(),
            underlying_code: code.to_ascii_uppercase(),
            underlying_id,
            url,
            nats_subject: subject,
            oi_url: oi_url.to_string(),
            poll_ms: opt.options_mark_poll_ms.clamp(100, 60_000),
        });
    }
    config.discovery = DiscoveryConfig {
        enabled: discovery_configured,
        cell: opt.discovery_cell,
        file: opt.discovery_file,
        state_file: opt.discovery_state,
        k8s: None,
        nats_url: opt.discovery_nats_url,
        nats_kv_url: opt.discovery_nats_kv_url.or_else(|| opt.nats_url.clone()),
        nats_kv_bucket: opt.discovery_nats_kv_bucket,
        nats_kv_replicas: opt.discovery_nats_kv_replicas.max(1),
        nats_feed_url: opt.discovery_nats_feed_url.or_else(|| opt.nats_url.clone()),
        aeron_dir: opt.aeron_dir.first().cloned(),
        aeron_embedded: opt.aeron_embedded_driver,
        ttl_ms: opt.discovery_ttl_ms,
        grace_ms: opt.discovery_grace_ms,
        probe_ms: 5_000,
        file_poll_ms: 250,
        max_symbols: opt.discovery_max_symbols.max(1),
        retry_ms: opt.discovery_retry_ms.max(10),
        retry_max_ms: opt
            .discovery_retry_max_ms
            .max(opt.discovery_retry_ms.max(10)),
        source_factory: None,
    };
    if opt.discovery_k8s {
        let mut k8s = K8sDiscoveryConfig::in_cluster();
        if let Some(api) = opt.discovery_k8s_api {
            k8s.api_url = api;
        }
        if let Some(namespace) = opt.discovery_k8s_namespace {
            k8s.namespace = namespace;
        }
        k8s.poll_ms = opt.discovery_k8s_poll_ms.max(250);
        if let Some(token) = opt.discovery_k8s_token_file {
            k8s.token_file = token;
        }
        if let Some(ca) = opt.discovery_k8s_ca_file {
            k8s.ca_file = Some(ca);
        }
        k8s.label_selector = opt.discovery_k8s_selector;
        config.discovery.k8s = Some(k8s);
    }
    config.history.enabled = opt.history;
    config.history.read_only = opt.history_read_only;
    config.history.url = opt.tdengine_url;
    config.history.user = opt.tdengine_user;
    config.history.password = opt.tdengine_password;
    config.history.database = opt.tdengine_database;
    config.history.auto_create = opt.tdengine_auto_create;
    config.history.vgroups = opt.tdengine_vgroups.max(1);
    config.history.replica = opt.tdengine_replica.max(1);
    config.history.keep_days = opt.tdengine_keep_days.max(1);
    config.history.batch_rows = opt.tdengine_batch_rows.max(1);
    config.history.seal_lag_ms = opt.history_seal_lag_ms;
    config.history.snapshot_bars = opt
        .history_snapshot_bars
        .clamp(1, MAX_HISTORY_SNAPSHOT_BARS);
    config.history.spool_dir = opt.spool_dir;
    config.history.spool_days = opt.spool_days.max(1);
    config.history.repair_window_secs = opt.repair_window_secs.max(60);
    config.history.gap_refresh_secs = opt.history_gap_refresh_secs;
    config.history.query_timeout_ms = opt.tdengine_query_timeout_ms.max(100);
    config.history.retry_ms = opt.tdengine_retry_ms.max(10);
    config.history.retry_max_ms = opt.tdengine_retry_max_ms.max(config.history.retry_ms);
    config.history.failure_threshold = opt.tdengine_failure_threshold.max(1);
    config.history.gap_page_limit = opt.history_gap_page_limit.clamp(32, 10_000);
    config.history.gap_retention_days = opt.history_gap_retention_days.max(1);
    config.history.state_prune_interval_secs = opt.history_state_prune_interval_secs.max(10);
    config.history.flush_delay_ms = opt.history_flush_delay_ms.min(60_000);
    config.history.checkpoint_interval_ms = opt.history_checkpoint_interval_ms.min(300_000);
    config.history.max_seal_lag_secs = opt.history_max_seal_lag_secs;
    config.history.lease_name_prefix = opt.history_lease_prefix.filter(|name| !name.is_empty());
    config.history.lease_namespace = opt
        .history_lease_namespace
        .or_else(|| {
            std::env::var("POD_NAMESPACE")
                .ok()
                .filter(|v| !v.is_empty())
        })
        .unwrap_or_else(|| "default".to_string());
    config.history.lease_identity = opt.history_lease_identity.unwrap_or_else(|| {
        std::env::var("POD_NAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| format!("pid-{}", std::process::id()))
    });
    config.history.lease_ttl_secs = opt.history_lease_ttl_secs.max(5);
    config.history.lease_renew_ms = opt.history_lease_renew_ms.max(1_000);
    config.history.lease_endpoint = opt.history_lease_endpoint;
    config.history.lease_token_file = opt.history_lease_token_file;
    config.history.lease_ca_file = opt.history_lease_ca_file;
    config.history.rest_tail_enabled = opt.history_rest_tail;
    config.history.rest_tail_url = opt.history_rest_tail_url;
    config.history.rest_tail_symbol = opt.history_rest_tail_symbol;
    config.history.rest_tail_poll_secs = opt.history_rest_tail_poll_secs.max(5);
    config.history.rest_tail_weight_per_min = opt.history_rest_tail_weight_per_min.max(2);
    config.history.rest_tail_page_limit = opt.history_rest_tail_page_limit.clamp(1, 1_000);

    if opt.replay_dir.is_some()
        && (!opt.market_data_log.is_empty()
            || !opt.aeron_channel.is_empty()
            || opt.nats_url.is_some())
    {
        return Err(
            "--replay-dir cannot be combined with --market-data-log, --aeron-channel or --nats-url"
                .into(),
        );
    }
    if opt.nats_url.is_some() && !opt.aeron_channel.is_empty() {
        return Err("--nats-url cannot be combined with --aeron-channel".into());
    }
    if !symbols.is_empty() && opt.nats_url.is_some() && opt.nats_subject_prefix.is_empty() {
        return Err("--nats-url requires --nats-subject-prefix".into());
    }
    if !symbols.is_empty()
        && !opt.nats_subject_prefix.is_empty()
        && opt.nats_subject_prefix.len() != symbols.len()
    {
        return Err("--nats-subject-prefix must be repeated once per --symbol".into());
    }
    if opt.replay_dir.is_some() && opt.archive_dir.is_some() {
        return Err("--archive-dir cannot be combined with --replay-dir".into());
    }

    let mut snapshot_requesters: HashMap<String, SnapshotRequester> = HashMap::new();
    let mut sources: Vec<(SymbolSpec, BoxedSource)> = if symbols.is_empty() {
        // Discovery-only deployment: feeds are created when registrations
        // arrive. No static source is required.
        Vec::new()
    } else if let Some(dir) = &opt.replay_dir {
        for spec in &symbols {
            let path = archive_path(dir, &spec.symbol);
            if !path.exists() {
                return Err(format!("replay file does not exist: {}", path.display()).into());
            }
        }
        symbols
            .iter()
            .map(|spec| (spec.clone(), jsonl_source(archive_path(dir, &spec.symbol))))
            .collect()
    } else if !opt.market_data_log.is_empty() {
        if opt.market_data_log.len() != symbols.len() {
            return Err("--market-data-log must be repeated once per --symbol".into());
        }
        symbols
            .iter()
            .cloned()
            .zip(
                opt.market_data_log
                    .iter()
                    .map(|path| jsonl_source(path.clone())),
            )
            .collect()
    } else if let Some(url) = &opt.nats_url {
        let url = url.clone();
        let mut prefixes = Vec::with_capacity(opt.nats_subject_prefix.len());
        for raw in &opt.nats_subject_prefix {
            prefixes.push(
                normalize_nats_prefix(raw)
                    .map_err(|error| format!("--nats-subject-prefix: {error}"))?,
            );
        }
        let mut sources = Vec::with_capacity(symbols.len());
        for (index, spec) in symbols.iter().enumerate() {
            let subject_prefix = prefixes
                .get(index)
                .ok_or("--nats-subject-prefix is empty")?
                .clone();
            let stream_base = opt
                .nats_stream_base
                .get(index)
                .or_else(|| opt.nats_stream_base.first())
                .copied()
                .unwrap_or(2001);
            let nats = NatsSpec {
                url: url.clone(),
                subject_prefix,
                stream_base,
            };
            let source = nats_source(&nats, spec.symbol_id);
            snapshot_requesters.insert(spec.symbol.clone(), source.requester);
            sources.push((spec.clone(), source.frames));
        }
        sources
    } else if !opt.aeron_channel.is_empty() {
        let mut sources = Vec::with_capacity(symbols.len());
        for (index, spec) in symbols.iter().enumerate() {
            let channel = opt
                .aeron_channel
                .get(index)
                .or_else(|| opt.aeron_channel.first())
                .ok_or("--aeron-channel is empty")?;
            // Each symbol owns its embedded media driver and directory. A
            // shared driver cannot reset a single symbol's stale Aeron image;
            // per-symbol drivers also keep one receiver per group/port.
            let dir = opt
                .aeron_dir
                .get(index)
                .or_else(|| opt.aeron_dir.first())
                .cloned()
                .unwrap_or_else(|| "/dev/shm/aeron".to_string());
            let dir = Some(format!("{dir}-{}", spec.symbol));
            let stream_base = opt
                .aeron_stream_base
                .get(index)
                .or_else(|| opt.aeron_stream_base.first())
                .copied()
                .unwrap_or(2001);
            let aeron = AeronSpec {
                channel: channel.clone(),
                stream_base,
                dir,
                embedded: opt.aeron_embedded_driver,
            };
            let (source, requester) = aeron_source_for(&aeron, spec.symbol_id).await?;
            snapshot_requesters.insert(spec.symbol.clone(), requester);
            sources.push((spec.clone(), source));
        }
        sources
    } else {
        return Err(
            "--market-data-log, --aeron-channel, --nats-url or --replay-dir is required".into(),
        );
    };

    if let Some(dir) = &opt.archive_dir {
        sources = sources
            .into_iter()
            .map(|(spec, source)| {
                let path = archive_path(dir, &spec.symbol);
                println!("  archive:         {} -> {}", spec.symbol, path.display());
                (spec, archive_source(source, path))
            })
            .collect();
    }

    let running = start_with_snapshot_requesters(config, sources, snapshot_requesters).await?;
    println!("market-data system: ws://{}/ws", running.addr);
    println!(
        "  raw stream:      ws://{}/ws/<symbol>@<stream>",
        running.addr
    );
    println!(
        "  combined:        ws://{}/stream?streams=...",
        running.addr
    );
    println!("  health/ready:    http://{}/health, /ready", running.addr);
    println!(
        "  symbols:         {}",
        symbols
            .iter()
            .map(|spec| format!("{}({})", spec.symbol, spec.symbol_id))
            .collect::<Vec<_>>()
            .join(", ")
    );
    println!("Press Ctrl-C to stop.");

    let mut failure = running.failure();
    tokio::select! {
        result = wait_for_shutdown_signal() => result?,
        _ = failure.changed() => {
            let reason = running.failure_reason();
            running.shutdown().await;
            return Err(format!("critical market-data task failed: {reason}").into());
        }
    }
    running.shutdown().await;
    Ok(())
}

async fn wait_for_shutdown_signal() -> Result<(), Box<dyn std::error::Error>> {
    matchengine_service::shutdown_signal_io().await?;
    Ok(())
}

#[cfg(feature = "aeron")]
async fn aeron_source_for(
    aeron: &AeronSpec,
    symbol_id: u32,
) -> Result<(BoxedSource, SnapshotRequester), Box<dyn std::error::Error>> {
    let source = matchengine_marketdata::aeron_source_with_requester(aeron, symbol_id).await?;
    Ok((source.frames, source.requester))
}

#[cfg(not(feature = "aeron"))]
async fn aeron_source_for(
    _aeron: &AeronSpec,
    _symbol_id: u32,
) -> Result<(BoxedSource, SnapshotRequester), Box<dyn std::error::Error>> {
    Err("--aeron-channel requires building with --features aeron".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use matchengine_marketdata::config::MAX_TDENGINE_IDENTIFIER_LEN;

    #[test]
    fn nats_subject_prefixes_reject_wildcards_and_ambiguous_tokens() {
        assert_eq!(
            "md.eu-1.btc",
            normalize_nats_prefix(" md.eu-1.btc. ").unwrap()
        );
        for invalid in ["", ".", "md..btc", "md.*", "md.>", "md.btc/usd", "md btc"] {
            assert!(
                normalize_nats_prefix(invalid).is_err(),
                "accepted unsafe prefix {invalid:?}"
            );
        }
    }

    #[test]
    fn mark_nats_subjects_require_exact_tokens() {
        assert!(validate_mark_subject("md.eu-1.perp.mark.1").is_ok());
        for invalid in ["", ".mark", "mark.", "md..mark", "md.*", "md.>", "md mark"] {
            assert!(
                validate_mark_subject(invalid).is_err(),
                "accepted unsafe subject {invalid:?}"
            );
        }
        assert_eq!(parse_mark_instrument(" 7 ", "--mark-nats").unwrap(), 7);
        assert!(parse_mark_instrument("0", "--mark-nats").is_err());
        assert!(parse_mark_instrument("x", "--mark-nats").is_err());
    }

    #[test]
    fn symbol_names_are_safe_for_archive_paths() {
        assert!(parse_symbol("EURUSD:0:EUR:USD").is_ok());
        assert!(parse_symbol("btc_usdt:1:BTC:USDT").is_ok());
        assert!(parse_symbol("btc-usdt:1:BTC:USDT").is_ok());
        assert!(parse_symbol("../escape:0:EUR:USD").is_err());
        assert!(parse_symbol("a/b:0:EUR:USD").is_err());
    }

    #[test]
    fn history_identifiers_sanitize_hyphens_and_reject_invalid_names() {
        assert_eq!("btc_usdt", history_table_name("btc-usdt"));
        assert!(validate_history_symbol("btc-usdt").is_ok());
        assert!(validate_history_symbol(&"x".repeat(MAX_TDENGINE_IDENTIFIER_LEN)).is_ok());
        assert!(validate_history_symbol(&"x".repeat(MAX_TDENGINE_IDENTIFIER_LEN + 1)).is_err());
        assert!(validate_history_symbol("BTC").is_err());
        assert!(validate_history_symbol("123bars").is_err());
        assert!(validate_history_symbol("select").is_err());
        assert!(validate_history_symbol("_bars").is_ok());
        assert!(validate_history_symbol("bars").is_ok());
    }

    #[test]
    fn bar_intervals_must_be_positive_and_are_deduplicated() {
        let mut config = Config::for_test("127.0.0.1:0");
        config.bar_intervals_ms = vec![1000, 60_000, 1000, 5000];
        config.normalize_bar_intervals().unwrap();
        assert_eq!(vec![1000, 60_000, 5000], config.bar_intervals_ms);

        config.bar_intervals_ms = vec![1000, 0];
        assert!(config.normalize_bar_intervals().is_err());
    }
}
