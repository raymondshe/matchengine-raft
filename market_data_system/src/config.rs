//! Service configuration shared by the feed, hub and WebSocket sessions.

use std::collections::HashSet;
use std::time::Duration;

use serde::Serialize;

/// Default Binance-style kline intervals to accept.
pub const DEFAULT_BAR_INTERVALS_MS: &[u64] = &[1_000, 60_000];
/// Default depth levels returned by a subscribe-time snapshot.
pub const DEFAULT_SNAPSHOT_LEVELS: usize = 200;
/// Default number of historical bars in a WebSocket subscribe-time replay.
pub const DEFAULT_HISTORY_SNAPSHOT_BARS: usize = 500;
/// Hard cap on retained/replayed bars per interval. `--history-snapshot-bars`
/// can lower this, never raise it.
pub const MAX_HISTORY_SNAPSHOT_BARS: usize = 1_000;
/// TDengine table identifiers are limited to 32 lowercase ASCII bytes.
pub const MAX_TDENGINE_IDENTIFIER_LEN: usize = 32;
/// Default maximum wait before batching pending 1s bar rows into one upsert.
pub const DEFAULT_HISTORY_FLUSH_DELAY_MS: u64 = 2_000;
/// Default maximum interval between routine `bar_state` checkpoints.
pub const DEFAULT_HISTORY_CHECKPOINT_INTERVAL_MS: u64 = 5_000;

/// Sanitizes a stream symbol for use as a TDengine table/tag identifier.
///
/// `parse_symbol` accepts '-' because it is safe in file names and WebSocket
/// stream keys; TDengine identifiers are not. Replace it with '_' at the
/// storage boundary only, so the public symbol stays unchanged.
pub fn history_table_name(symbol: &str) -> String {
    symbol.replace('-', "_")
}

/// TDengine regular identifiers cannot start with a digit and reserved words
/// would need quoting, which this service does not use.
pub fn is_reserved_tdengine_identifier(name: &str) -> bool {
    matches!(
        name,
        "add"
            | "all"
            | "alter"
            | "and"
            | "as"
            | "avg"
            | "between"
            | "bool"
            | "by"
            | "cache"
            | "cachemodel"
            | "case"
            | "count"
            | "create"
            | "database"
            | "databases"
            | "decimal"
            | "delete"
            | "describe"
            | "distinct"
            | "drop"
            | "duration"
            | "else"
            | "end"
            | "exists"
            | "false"
            | "first"
            | "from"
            | "group"
            | "having"
            | "in"
            | "insert"
            | "int"
            | "interval"
            | "into"
            | "is"
            | "keep"
            | "last"
            | "like"
            | "limit"
            | "max"
            | "min"
            | "not"
            | "now"
            | "null"
            | "offset"
            | "or"
            | "order"
            | "partition"
            | "precision"
            | "replica"
            | "select"
            | "stable"
            | "stables"
            | "sum"
            | "table"
            | "tables"
            | "tags"
            | "then"
            | "timestamp"
            | "top"
            | "true"
            | "union"
            | "update"
            | "using"
            | "values"
            | "vgroups"
            | "where"
            | "when"
    )
}

fn valid_identifier_shape(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_TDENGINE_IDENTIFIER_LEN
        && name
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte == b'_')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        && !is_reserved_tdengine_identifier(name)
}

/// Early-startup check for a symbol that will be used with `--history`.
///
/// Mirrors `HistoryStore::valid_identifier` after sanitization so a bad name
/// fails with a clear CLI error instead of inside `ensure_schema`.
pub fn validate_history_symbol(symbol: &str) -> Result<(), String> {
    let table = history_table_name(symbol);
    if !valid_identifier_shape(&table) {
        return Err(format!(
            "historical store requires a lowercase identifier that does not start with a digit \
             or use a reserved TDengine word, at most {MAX_TDENGINE_IDENTIFIER_LEN} ASCII \
             letters, digits, '-' or '_' (got {symbol:?})"
        ));
    }
    Ok(())
}

/// Configuration for the optional TDengine-backed historical bar tier.
///
/// Disabled by default: the existing in-memory feed and replay behaviour is
/// unchanged unless `--history` is set. All bar values are stored as exact
/// `DECIMAL(38,18)` text and read back through `CAST(... AS VARCHAR)`.
#[derive(Clone, Debug)]
pub struct HistoryConfig {
    pub enabled: bool,
    /// Serve `/klines` and bar replay from TDengine without writing rows.
    /// Used by the global terminal service: the per-symbol fast services own
    /// the deterministic writer so history is materialized exactly once.
    pub read_only: bool,
    /// `taosAdapter` endpoint, e.g. `http://127.0.0.1:6041`.
    pub url: String,
    pub user: String,
    pub password: String,
    pub database: String,
    /// Create the database/stables on startup; disable for operator-managed schemas.
    pub auto_create: bool,
    pub vgroups: u32,
    pub replica: u32,
    pub keep_days: u32,
    pub batch_rows: usize,
    /// Event-time lag after which a closed window is sealed.
    pub seal_lag_ms: u64,
    /// Bars per interval in a WS subscribe-time replay.
    pub snapshot_bars: usize,
    /// Writer-local rolling trade spool for restart/revision re-derivation.
    pub spool_dir: String,
    pub spool_days: u64,
    /// How far back `/bars?since=` may repair before requiring a full snapshot.
    pub repair_window_secs: u64,
    /// Re-append open gap notices at this cadence so they outlive `KEEP`.
    pub gap_refresh_secs: u64,
    /// Per-query TDengine deadline. A timed-out request counts toward the
    /// store circuit breaker so a stalled database cannot pin writer tasks.
    pub query_timeout_ms: u64,
    /// Initial circuit-breaker open/retry delay; doubles up to `retry_max_ms`.
    pub retry_ms: u64,
    /// Maximum circuit-breaker backoff delay.
    pub retry_max_ms: u64,
    /// Consecutive transient TDengine failures before the breaker opens.
    pub failure_threshold: u32,
    /// SQL rows fetched per bounded gap audit page.
    pub gap_page_limit: usize,
    /// Closed gap audit rows older than this are pruned; open gaps are kept.
    pub gap_retention_days: u64,
    /// How often the writer compacts `bar_state` to one current row/symbol.
    pub state_prune_interval_secs: u64,
    /// Maximum wait before flushing pending 1s rows together; 0 flushes each
    /// writer tick. 1m/5m intervals keep their boundary flush schedule.
    pub flush_delay_ms: u64,
    /// Maximum interval between routine `bar_state` checkpoints; 0 checkpoints
    /// on every tick. Structural, gap, revision and lease changes still force
    /// an immediate checkpoint.
    pub checkpoint_interval_ms: u64,
    /// Maximum accepted delay between observed event time and durable sealed
    /// finality before history readiness reports degraded.
    pub max_seal_lag_secs: u64,
    /// Opt-in single-writer coordination. A non-empty prefix creates one
    /// Kubernetes Lease per symbol (`<prefix>-<symbol>`).
    pub lease_name_prefix: Option<String>,
    pub lease_namespace: String,
    /// Stable writer identity; empty means derive from POD_NAME/HOSTNAME/pid.
    pub lease_identity: String,
    pub lease_ttl_secs: u64,
    pub lease_renew_ms: u64,
    /// Kubernetes API override for a mock/out-of-cluster Lease endpoint.
    pub lease_endpoint: Option<String>,
    pub lease_token_file: Option<String>,
    pub lease_ca_file: Option<String>,
    /// Opt-in REST tail: backfill closed windows with no stored row.
    pub rest_tail_enabled: bool,
    pub rest_tail_url: String,
    /// Upstream symbol override; empty derives an uppercase symbol.
    pub rest_tail_symbol: String,
    pub rest_tail_poll_secs: u64,
    pub rest_tail_weight_per_min: u32,
    pub rest_tail_page_limit: usize,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            read_only: false,
            url: "http://127.0.0.1:6041".to_string(),
            user: "root".to_string(),
            password: "taosdata".to_string(),
            database: "market_bars".to_string(),
            auto_create: true,
            vgroups: 1,
            replica: 1,
            keep_days: 3650,
            batch_rows: 2_000,
            seal_lag_ms: 2_000,
            snapshot_bars: DEFAULT_HISTORY_SNAPSHOT_BARS,
            // Containers use a read-only root filesystem with /tmp writable;
            // production mounts a PVC here if a larger spool is wanted.
            spool_dir: "/tmp/market-data-spool".to_string(),
            spool_days: 7,
            repair_window_secs: 3_600,
            gap_refresh_secs: 86_400,
            query_timeout_ms: 5_000,
            retry_ms: 500,
            retry_max_ms: 30_000,
            failure_threshold: 3,
            gap_page_limit: 512,
            gap_retention_days: 30,
            state_prune_interval_secs: 300,
            flush_delay_ms: DEFAULT_HISTORY_FLUSH_DELAY_MS,
            checkpoint_interval_ms: DEFAULT_HISTORY_CHECKPOINT_INTERVAL_MS,
            max_seal_lag_secs: 120,
            lease_name_prefix: None,
            lease_namespace: "default".to_string(),
            lease_identity: String::new(),
            lease_ttl_secs: 15,
            lease_renew_ms: 5_000,
            lease_endpoint: None,
            lease_token_file: None,
            lease_ca_file: None,
            rest_tail_enabled: false,
            rest_tail_url: "https://api.binance.com".to_string(),
            rest_tail_symbol: String::new(),
            rest_tail_poll_secs: 60,
            rest_tail_weight_per_min: 750,
            rest_tail_page_limit: 1_000,
        }
    }
}

/// One instrument served by this instance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SymbolSpec {
    /// Lowercase stream symbol, e.g. `eurusd`.
    pub symbol: String,
    /// Numeric symbol id expected in that feed.
    pub symbol_id: u32,
    /// Base asset code used in fee fields.
    pub base_asset: String,
    /// Quote asset code used in fee fields.
    pub quote_asset: String,
}

/// A market-data index/mark source (perpetual, delivery or an external spot
/// reference such as SPYI/USD).
///
/// NATS is the primary fan-out (`perp-mark` publishes `<prefix>.mark.<id>`);
/// the HTTP URL remains the synchronous fallback when the subject goes quiet
/// or NATS is not configured.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarkSourceSpec {
    /// Lowercase stream symbol, e.g. `btcusdt-perp` or `spyiusd`.
    pub symbol: String,
    /// Source instrument id used by `/v1/mark/<instrument>`.
    pub instrument: u32,
    /// Base URL of the mark service, e.g. `http://perp-mark:7300`. Empty when
    /// only the NATS feed is configured.
    pub url: String,
    /// Exact NATS subject carrying the latest `MarkView`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nats_subject: Option<String>,
    /// Poll cadence in milliseconds (HTTP fallback and stale/watchdog checks).
    pub poll_ms: u64,
}

/// One options mark/index source served as `<underlying>@optionMarkPrice` and
/// `!index@arr`. The pricer publishes one `MarkView` per underlying; each
/// entry carries the public contract symbol and Greeks.
#[derive(Clone, Debug)]
pub struct OptionMarkSpec {
    /// Lowercase stream symbol for the underlying, e.g. `qqq`.
    pub underlying: String,
    /// Display code in payloads, e.g. `QQQ`.
    pub underlying_code: String,
    /// Options-ledger underlying id used by `/v1/mark/<id>`.
    pub underlying_id: u32,
    /// Pricer base URL, e.g. `http://options-pricer:24810`. Empty when the
    /// source is NATS-only.
    pub url: String,
    /// Exact NATS subject carrying the latest `MarkView`.
    pub nats_subject: Option<String>,
    /// Optional BFF `/eapi/v1/openInterest` URL for the public OI stream.
    pub oi_url: String,
    /// Poll/watchdog cadence in milliseconds.
    pub poll_ms: u64,
}

/// Aeron source for one symbol.
#[derive(Clone, Debug)]
pub struct AeronSpec {
    pub channel: String,
    pub stream_base: u16,
    pub dir: Option<String>,
    pub embedded: bool,
}

/// Direct NATS source for one symbol (Profile N).
#[derive(Clone, Debug)]
pub struct NatsSpec {
    /// Server URL, e.g. `nats://nats.match-eu-1.svc.cluster.local:4222`.
    pub url: String,
    /// Subject prefix including the cell and feed group; the source appends
    /// `.<stream_id>` for each subscription.
    pub subject_prefix: String,
    /// First engine stream id in the prefix (`base..base+6`).
    pub stream_base: u16,
}

/// WebSocket feed class.
///
/// Binance exposes one Streams protocol with raw/combined endpoints and a
/// 1024-stream cap. We keep that protocol but split connections into two
/// server-enforced classes: a fast single-symbol feed for API/algo clients and
/// a terminal multi-symbol feed with display conflation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedProfile {
    Fast,
    Terminal,
}

impl FeedProfile {
    pub fn label(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Terminal => "terminal",
        }
    }

    pub fn max_streams(self, config: &Config) -> usize {
        match self {
            Self::Fast => config.fast_max_streams,
            Self::Terminal => config.max_streams,
        }
    }

    pub fn is_terminal(self) -> bool {
        self == Self::Terminal
    }
}

/// Runtime configuration for one market-data instance.
///
/// An instance serves one or more instruments. Each symbol has its own feed
/// source, shadow state and snapshot cache; the WebSocket hub is shared, so a
/// client can switch symbols over a single connection with
/// `UNSUBSCRIBE`/`SUBSCRIBE`.
#[derive(Clone, Debug)]
pub struct Config {
    /// HTTP/WebSocket listener, e.g. `127.0.0.1:24700`.
    pub addr: String,
    /// Instruments served by this instance.
    pub symbols: Vec<SymbolSpec>,
    /// Kline intervals to accept and to quote-volume-accumulate.
    pub bar_intervals_ms: Vec<u64>,
    /// Cadence for the all-market `!miniTicker@arr` / `!ticker@arr` arrays.
    /// `0` disables publication.
    pub all_market_interval_ms: u64,
    /// Maximum concurrent WebSocket connections.
    pub max_connections: usize,
    /// Maximum live stream subscriptions across the whole process.
    pub max_subscriptions: usize,
    /// Maximum bytes queued for one connection.
    pub max_queue_bytes: usize,
    /// Maximum bytes queued across every connection.
    pub max_total_queue_bytes: usize,
    /// Bound on one WebSocket write/close/control send.
    pub write_timeout: Duration,
    /// Maximum streams on a terminal (multi-symbol) connection. Binance allows 1024.
    pub max_streams: usize,
    /// Maximum streams on a fast single-symbol connection.
    pub fast_max_streams: usize,
    /// Serve only the fast single-symbol profile. Terminal `/ws` and
    /// `/stream?streams=...` endpoints return 404.
    pub fast_only: bool,
    /// Terminal display conflation window for latest-value streams
    /// (`bookTicker`, partial depth). 0 disables conflation.
    pub terminal_conflation_ms: u64,
    /// Terminal per-connection frame budget for conflatable streams per second.
    /// 0 disables the budget; sequenced streams are never throttled here.
    pub terminal_max_frames_per_second: u64,
    /// Maximum concurrent `/klines` and `/bars` TDengine queries.
    pub max_history_queries: usize,
    /// Per-connection sequenced FIFO capacity.
    pub queue: usize,
    /// Whether the engine extension streams (`@sweep`, `@status`,
    /// `@lifecycle`) are exposed alongside the Binance-compatible streams.
    pub extensions: bool,
    /// Whether the `@lifecycle` stream is exposed.
    pub lifecycle: bool,
    /// Server ping interval.
    pub ping_interval: Duration,
    /// Disconnect when no pong arrives within this window.
    pub pong_timeout: Duration,
    /// Forced reconnect after this lifetime.
    pub connection_lifetime: Duration,
    /// Mark a symbol not ready when no frame/heartbeat arrives within this window.
    pub heartbeat_timeout: Duration,
    /// Depth levels in a subscribe-time snapshot.
    pub snapshot_levels: usize,
    /// Broadcast channel capacity per stream key.
    pub broadcast_capacity: usize,
    /// Optional TDengine historical bar tier.
    pub history: HistoryConfig,
    /// Index/mark sources (perpetual, delivery or external spot references)
    /// served as `<symbol>@markPrice`.
    pub mark_sources: Vec<MarkSourceSpec>,
    /// NATS URL for mark sources that subscribe to a `perp-mark` subject.
    /// Usually the same server as the engine feed.
    pub mark_nats_url: Option<String>,
    /// Optional options mark/index source for one underlying.
    pub options_mark: Option<OptionMarkSpec>,
    /// Runtime symbol discovery (`--discovery-file` / `--discovery-nats-url`).
    pub discovery: crate::discovery::DiscoveryConfig,
}

impl Config {
    pub fn new(addr: impl Into<String>, symbols: Vec<SymbolSpec>) -> Self {
        Self {
            addr: addr.into(),
            symbols,
            bar_intervals_ms: DEFAULT_BAR_INTERVALS_MS.to_vec(),
            all_market_interval_ms: 1_000,
            max_connections: 256,
            // A 4,096-connection tier must not create millions of receivers.
            max_subscriptions: 16_384,
            max_queue_bytes: 1_048_576,
            max_total_queue_bytes: 268_435_456,
            write_timeout: Duration::from_secs(10),
            // Binance allows up to 1024 streams on one connection.
            max_streams: 1_024,
            // A fast connection carries one symbol; the full catalogue is ~16 streams.
            fast_max_streams: 32,
            fast_only: false,
            // Terminal clients render at human speed; conflate latest-value streams.
            terminal_conflation_ms: 100,
            terminal_max_frames_per_second: 2_000,
            max_history_queries: 64,
            queue: 1_024,
            // Public defaults: only Binance-compatible streams are exposed.
            extensions: false,
            lifecycle: false,
            ping_interval: Duration::from_secs(180),
            pong_timeout: Duration::from_secs(600),
            connection_lifetime: Duration::from_secs(24 * 60 * 60),
            heartbeat_timeout: Duration::from_secs(30),
            snapshot_levels: DEFAULT_SNAPSHOT_LEVELS,
            broadcast_capacity: 1_024,
            history: HistoryConfig::default(),
            mark_sources: Vec::new(),
            mark_nats_url: None,
            options_mark: None,
            discovery: crate::discovery::DiscoveryConfig::default(),
        }
    }

    /// Test/CI configuration: one EUR/USD symbol, short timers, small limits.
    pub fn for_test(addr: impl Into<String>) -> Self {
        Self::new(
            addr,
            vec![SymbolSpec {
                symbol: "eurusd".to_string(),
                symbol_id: 0,
                base_asset: "EUR".to_string(),
                quote_asset: "USD".to_string(),
            }],
        )
        .with_test_limits()
    }

    /// Test/CI configuration with no static symbols, for discovery tests.
    pub fn for_discovery_test(addr: impl Into<String>) -> Self {
        Self::new(addr, Vec::new()).with_test_limits()
    }

    fn with_test_limits(mut self) -> Self {
        self.max_connections = 16;
        self.max_subscriptions = 256;
        self.max_queue_bytes = 64 * 1024;
        self.max_total_queue_bytes = 8 * 1024 * 1024;
        self.write_timeout = Duration::from_millis(500);
        self.max_streams = 8;
        self.fast_max_streams = 8;
        self.fast_only = false;
        self.terminal_conflation_ms = 100;
        self.terminal_max_frames_per_second = 1_000;
        self.queue = 64;
        self.max_history_queries = 8;
        self.ping_interval = Duration::from_secs(30);
        self.pong_timeout = Duration::from_secs(60);
        self.connection_lifetime = Duration::from_secs(300);
        self.heartbeat_timeout = Duration::from_secs(5);
        self.snapshot_levels = 50;
        self.broadcast_capacity = 64;
        // The test suite exercises the full catalogue, including extensions.
        self.extensions = true;
        self.lifecycle = true;
        // Keep runtime tests immediate; timing tests override these explicitly.
        self.history.flush_delay_ms = 0;
        self.history.checkpoint_interval_ms = 0;
        self
    }

    /// Looks up a configured symbol by stream name (case-insensitive).
    pub fn symbol(&self, name: &str) -> Option<&SymbolSpec> {
        self.symbols
            .iter()
            .find(|spec| spec.symbol.eq_ignore_ascii_case(name))
    }

    /// Rejects zero kline intervals (which would divide by zero in the feed)
    /// and removes duplicates while preserving the caller's order.
    pub fn normalize_bar_intervals(&mut self) -> Result<(), String> {
        if self.bar_intervals_ms.is_empty() {
            return Err("--bar-intervals-ms requires at least one interval".to_string());
        }
        if self.bar_intervals_ms.contains(&0) {
            return Err("--bar-intervals-ms values must be greater than zero".to_string());
        }
        let mut seen = HashSet::new();
        self.bar_intervals_ms
            .retain(|interval| seen.insert(*interval));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_defaults_batch_fast_bars_and_throttle_checkpoints() {
        let history = HistoryConfig::default();
        assert_eq!(DEFAULT_HISTORY_FLUSH_DELAY_MS, 2_000);
        assert_eq!(DEFAULT_HISTORY_CHECKPOINT_INTERVAL_MS, 5_000);
        assert_eq!(2_000, history.flush_delay_ms);
        assert_eq!(5_000, history.checkpoint_interval_ms);

        let config = Config::for_test("127.0.0.1:0");
        assert_eq!(0, config.history.flush_delay_ms);
        assert_eq!(0, config.history.checkpoint_interval_ms);
    }
}
