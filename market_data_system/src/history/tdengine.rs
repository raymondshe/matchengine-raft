//! Minimal TDengine SQL-over-REST client for historical bars.
//!
//! `taosAdapter` is stateless and returns DECIMAL columns as exact strings when
//! they are cast to `VARCHAR`. The serving path never decodes a binary DECIMAL
//! into a 96-bit client type, and never uses `f64`.

use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use reqwest::Client;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;

use crate::config::HistoryConfig;
use crate::config::SymbolSpec;
use crate::config::history_table_name;

use super::BarRow;
use super::BarRowValidationError;
use super::FIVE_MIN_MS;
use super::MIN_MS;
use super::PriceBar;
use super::PriceKind;
use super::SEC_MS;
use super::decimal;
use super::state;

/// One TDengine REST response is buffered before JSON decoding; cap it so a
/// query cannot allocate an unbounded body under a fixed timeout.
const MAX_SQL_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
const SCHEMA_VERSION: u32 = 1;

const BARS_COLUMNS: &[(&str, &str)] = &[
    ("ts", "TIMESTAMP"),
    ("open", "DECIMAL"),
    ("high", "DECIMAL"),
    ("low", "DECIMAL"),
    ("close", "DECIMAL"),
    ("volume", "DECIMAL"),
    ("quote_volume", "DECIMAL"),
    ("taker_base", "DECIMAL"),
    ("taker_quote", "DECIMAL"),
    ("trades", "BIGINTUNSIGNED"),
    ("last_ts", "TIMESTAMP"),
    ("first_log", "BIGINT"),
    ("first_ord", "INT"),
    ("last_log", "BIGINT"),
    ("last_ord", "INT"),
    ("rev", "INT"),
    ("source", "TINYINT"),
    ("sealed", "BOOL"),
    ("seq", "BIGINT"),
];
const STATE_COLUMNS: &[(&str, &str)] = &[
    ("ts", "TIMESTAMP"),
    ("sealed_through", "TIMESTAMP"),
    ("first_ts", "TIMESTAMP"),
    ("revision", "BIGINT"),
    ("repair_floor_seq", "BIGINT"),
    ("last_log", "BIGINT"),
    ("last_ord", "INT"),
    ("writer_epoch", "VARCHAR"),
    ("fence", "BIGINT"),
];
const GAP_COLUMNS: &[(&str, &str)] = &[
    ("ts", "TIMESTAMP"),
    ("gap_start", "TIMESTAMP"),
    ("gap_end", "TIMESTAMP"),
    ("open", "BOOL"),
    ("i", "VARCHAR"),
    ("reason", "TINYINT"),
    ("detail", "VARCHAR"),
];
const REVISION_COLUMNS: &[(&str, &str)] = &[
    ("ts", "TIMESTAMP"),
    ("i", "VARCHAR"),
    ("open_ts", "TIMESTAMP"),
    ("rev", "INT"),
    ("old_json", "VARCHAR"),
    ("new_json", "VARCHAR"),
    ("source", "VARCHAR"),
];
const IMPORT_COLUMNS: &[(&str, &str)] = &[
    ("ts", "TIMESTAMP"),
    ("file_name", "VARCHAR"),
    ("sha256", "VARCHAR"),
    ("row_count", "BIGINT"),
    ("status", "VARCHAR"),
];
const META_COLUMNS: &[(&str, &str)] = &[
    ("ts", "TIMESTAMP"),
    ("schema_version", "INT"),
    ("created_at", "TIMESTAMP"),
    ("note", "VARCHAR"),
];
/// Raw public mark/index observations. `idx` is the index price, `mark` the
/// three-reference mark; both are exact `DECIMAL(38,18)`.
const PRICE_COLUMNS: &[(&str, &str)] =
    &[("ts", "TIMESTAMP"), ("mark", "DECIMAL"), ("idx", "DECIMAL")];

/// Database KEEP as read back from TDengine, not as requested in configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VerifiedRetention {
    pub keep_days: u64,
}

impl VerifiedRetention {
    /// Conservative lower boundary for data that may still be retained.
    ///
    /// A half-open request range whose exclusive end is at or before this
    /// millisecond is wholly expired. This does not assert that data newer than
    /// the boundary exists; pre-listing emptiness and known gaps are separate.
    pub fn boundary_ms(&self, now_ms: u64) -> u64 {
        let retained_ms = u128::from(self.keep_days) * 86_400_000;
        if retained_ms >= u128::from(now_ms) {
            0
        } else {
            now_ms - retained_ms as u64
        }
    }
}

#[derive(Debug, Deserialize)]
struct RestResponse {
    code: Option<i32>,
    #[serde(default)]
    desc: String,
    data: Option<Vec<Vec<Value>>>,
}

/// Point-in-time health of the shared TDengine circuit breaker.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct HistoryStoreHealth {
    /// True while queries are admitted (circuit closed or half-open probe).
    pub available: bool,
    pub circuit_open: bool,
    pub consecutive_failures: u32,
    pub open_until_ms: Option<u64>,
    pub total_failures: u64,
    pub total_successes: u64,
    pub rejected: u64,
    pub timed_out: u64,
    pub last_error: Option<String>,
    pub last_failure_ms: u64,
    pub last_success_ms: u64,
    pub query_timeout_ms: u64,
    pub retry_ms: u64,
    pub retry_max_ms: u64,
    pub failure_threshold: u32,
}

#[derive(Debug, Default)]
struct BreakerState {
    consecutive_failures: u32,
    open_until: Option<Instant>,
    probe_in_flight: bool,
    total_failures: u64,
    total_successes: u64,
    rejected: u64,
    timed_out: u64,
    last_error: Option<String>,
    last_failure_ms: u64,
    last_success_ms: u64,
}

fn skip_breaker_for_schema_error(error: &io::Error) -> bool {
    let message = error.to_string();
    message.contains("Invalid column name")
        || message.contains("SQL error 9730")
        || message.contains("Table does not exist")
}

/// Classifies an error as a transient dependency failure that should open the
/// circuit. Schema/legacy-column errors are deterministic and must still reach
/// the caller's migration fallback immediately.
pub fn is_transient_tdengine_error(error: &io::Error) -> bool {
    if skip_breaker_for_schema_error(error) {
        return false;
    }
    if matches!(
        error.kind(),
        io::ErrorKind::TimedOut
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::NotConnected
            | io::ErrorKind::UnexpectedEof
    ) {
        return true;
    }
    let message = error.to_string();
    message.contains("TDengine request")
        || message.contains("TDengine response")
        || message.contains("TDengine HTTP error")
        || message.contains("TDengine SQL error")
        || message.contains("circuit open")
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Clone)]
pub struct HistoryStore {
    http: Client,
    base: String,
    user: String,
    password: String,
    pub database: String,
    query_timeout_ms: u64,
    retry_ms: u64,
    retry_max_ms: u64,
    failure_threshold: u32,
    gap_page_limit: usize,
    gap_retention_days: u64,
    state_prune_interval_secs: u64,
    max_seal_lag_secs: u64,
    breaker: Arc<Mutex<BreakerState>>,
}

impl HistoryStore {
    pub fn new(config: &HistoryConfig) -> io::Result<Self> {
        let query_timeout_ms = config.query_timeout_ms.max(100);
        let http = Client::builder()
            .timeout(Duration::from_millis(query_timeout_ms))
            .build()
            .map_err(|error| io::Error::other(format!("TDengine HTTP client: {error}")))?;
        Ok(Self {
            http,
            base: config.url.trim_end_matches('/').to_string(),
            user: config.user.clone(),
            password: config.password.clone(),
            // The database name is also the /rest/sql/<db> path segment, so
            // sanitize it once here and use the same identifier everywhere.
            database: history_table_name(&config.database),
            query_timeout_ms,
            retry_ms: config.retry_ms.max(10),
            retry_max_ms: config.retry_max_ms.max(config.retry_ms.max(10)),
            failure_threshold: config.failure_threshold.max(1),
            gap_page_limit: config.gap_page_limit.clamp(32, 10_000),
            gap_retention_days: config.gap_retention_days.max(1),
            state_prune_interval_secs: config.state_prune_interval_secs.max(1),
            max_seal_lag_secs: config.max_seal_lag_secs,
            breaker: Arc::new(Mutex::new(BreakerState::default())),
        })
    }

    pub fn gap_page_limit(&self) -> usize {
        self.gap_page_limit
    }

    pub fn gap_retention_days(&self) -> u64 {
        self.gap_retention_days
    }

    pub fn state_prune_interval_secs(&self) -> u64 {
        self.state_prune_interval_secs
    }

    pub fn max_seal_lag_secs(&self) -> u64 {
        self.max_seal_lag_secs
    }

    /// Every `bar_state_<symbol>` subtable in the database. Used by the
    /// maintenance compactor to compact retired symbols too, not only symbols
    /// currently registered with this process.
    pub async fn bar_state_tables(&self) -> io::Result<Vec<String>> {
        let rows = self
            .sql(&format!(
                "SELECT table_name FROM information_schema.ins_tables WHERE db_name={} \
                 AND table_name LIKE 'bar_state_%'",
                sql_literal(&self.database)
            ))
            .await?;
        let mut names = Vec::with_capacity(rows.len());
        for row in rows {
            let Some(name) = row.first().and_then(Value::as_str) else {
                continue;
            };
            if let Some(symbol) = name.strip_prefix("bar_state_") {
                names.push(symbol.to_string());
            }
        }
        names.sort();
        names.dedup();
        Ok(names)
    }

    /// Snapshot of the circuit breaker and query counters for health/metrics.
    pub fn health(&self) -> HistoryStoreHealth {
        let state = self.breaker.lock().expect("history breaker lock");
        let now = Instant::now();
        let open_until = state.open_until;
        let circuit_open = open_until.is_some_and(|until| until > now);
        let open_until_ms = open_until.map(|until| {
            let remaining = until.saturating_duration_since(now).as_millis() as u64;
            now_ms().saturating_add(remaining)
        });
        HistoryStoreHealth {
            available: !circuit_open,
            circuit_open,
            consecutive_failures: state.consecutive_failures,
            open_until_ms,
            total_failures: state.total_failures,
            total_successes: state.total_successes,
            rejected: state.rejected,
            timed_out: state.timed_out,
            last_error: state.last_error.clone(),
            last_failure_ms: state.last_failure_ms,
            last_success_ms: state.last_success_ms,
            query_timeout_ms: self.query_timeout_ms,
            retry_ms: self.retry_ms,
            retry_max_ms: self.retry_max_ms,
            failure_threshold: self.failure_threshold,
        }
    }

    /// True while the breaker admits queries.
    pub fn available(&self) -> bool {
        self.health().available
    }

    /// Acquires admission from the shared breaker; returns a fast error while
    /// the circuit is open or records a single half-open probe in flight.
    fn breaker_admit(&self, statement: &str) -> io::Result<()> {
        let mut state = self.breaker.lock().expect("history breaker lock");
        if let Some(until) = state.open_until {
            let now = Instant::now();
            if now < until {
                state.rejected = state.rejected.saturating_add(1);
                let retry_ms = until.duration_since(now).as_millis();
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    format!(
                        "TDengine circuit open; retry in {retry_ms}ms (statement: {})",
                        statement.chars().take(180).collect::<String>()
                    ),
                ));
            }
            if state.probe_in_flight {
                state.rejected = state.rejected.saturating_add(1);
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "TDengine circuit half-open probe in flight",
                ));
            }
            state.probe_in_flight = true;
        }
        Ok(())
    }

    fn breaker_success(&self) {
        let mut state = self.breaker.lock().expect("history breaker lock");
        state.consecutive_failures = 0;
        state.open_until = None;
        state.probe_in_flight = false;
        state.total_successes = state.total_successes.saturating_add(1);
        state.last_success_ms = now_ms();
        state.last_error = None;
    }

    fn breaker_failure(&self, error: &io::Error) {
        let mut state = self.breaker.lock().expect("history breaker lock");
        let now = Instant::now();
        let now_wall = now_ms();
        state.total_failures = state.total_failures.saturating_add(1);
        state.last_failure_ms = now_wall;
        state.last_error = Some(error.to_string());
        if error.kind() == io::ErrorKind::TimedOut || error.to_string().contains("timed out") {
            state.timed_out = state.timed_out.saturating_add(1);
        }
        if !is_transient_tdengine_error(error) {
            // The server answered; schema/legacy errors use the caller's
            // migration fallback and must not trip the circuit.
            state.consecutive_failures = 0;
            state.open_until = None;
            state.probe_in_flight = false;
            return;
        }
        state.consecutive_failures = state.consecutive_failures.saturating_add(1);
        state.probe_in_flight = false;
        if state.consecutive_failures >= self.failure_threshold {
            let exponent = state
                .consecutive_failures
                .saturating_sub(self.failure_threshold)
                .min(10);
            let delay_ms = self
                .retry_ms
                .saturating_mul(1u64 << exponent)
                .min(self.retry_max_ms);
            state.open_until = Some(now + Duration::from_millis(delay_ms));
        } else {
            state.open_until = None;
        }
    }

    /// Runs one SQL statement and returns its rows.
    pub async fn sql(&self, statement: &str) -> io::Result<Vec<Vec<Value>>> {
        let url = format!("{}/rest/sql/{}", self.base, self.database);
        self.sql_url(url, statement).await
    }

    /// Runs one SQL statement with a bounded transient retry/backoff. Used by
    /// startup verification; runtime callers retry through their own cadence
    /// and the circuit breaker.
    pub async fn sql_retry(&self, statement: &str, attempts: u32) -> io::Result<Vec<Vec<Value>>> {
        let attempts = attempts.max(1);
        let mut last_error = None;
        for attempt in 0..attempts {
            match self.sql(statement).await {
                Ok(rows) => return Ok(rows),
                Err(error) => {
                    let retryable = is_transient_tdengine_error(&error);
                    last_error = Some(error);
                    if !retryable || attempt + 1 >= attempts {
                        break;
                    }
                    let delay_ms = self
                        .retry_ms
                        .saturating_mul(1u64 << attempt.min(6))
                        .min(self.retry_max_ms);
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
            }
        }
        Err(last_error.unwrap_or_else(|| io::Error::other("TDengine retry had no result")))
    }

    /// Runs one SQL statement against the server root, without a database
    /// path segment. `CREATE DATABASE` needs this on a fresh TDengine; the
    /// database-specific endpoint fails before the database exists.
    async fn sql_root(&self, statement: &str) -> io::Result<Vec<Vec<Value>>> {
        let url = format!("{}/rest/sql", self.base);
        self.sql_url(url, statement).await
    }

    async fn sql_url(&self, url: String, statement: &str) -> io::Result<Vec<Vec<Value>>> {
        self.breaker_admit(statement)?;
        let result = self.execute_sql_url(url, statement).await;
        match &result {
            Ok(_) => self.breaker_success(),
            Err(error) => self.breaker_failure(error),
        }
        result
    }

    async fn execute_sql_url(&self, url: String, statement: &str) -> io::Result<Vec<Vec<Value>>> {
        let response = self
            .http
            .post(url)
            .basic_auth(&self.user, Some(&self.password))
            .body(statement.to_string())
            .send()
            .await
            .map_err(|error| {
                if error.is_timeout() {
                    io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!(
                            "TDengine request timed out after {}ms: {error}",
                            self.query_timeout_ms
                        ),
                    )
                } else {
                    io::Error::other(format!("TDengine request: {error}"))
                }
            })?;
        let status = response.status();
        if !status.is_success() {
            let retryable = matches!(status.as_u16(), 429 | 500..=599);
            let message = format!(
                "TDengine HTTP error {status} (statement: {})",
                statement.chars().take(180).collect::<String>()
            );
            return Err(if retryable {
                io::Error::new(io::ErrorKind::ConnectionAborted, message)
            } else {
                io::Error::other(message)
            });
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_SQL_RESPONSE_BYTES as u64)
        {
            return Err(io::Error::other(format!(
                "TDengine response exceeds {} bytes (statement: {})",
                MAX_SQL_RESPONSE_BYTES,
                statement.chars().take(180).collect::<String>()
            )));
        }
        let bytes = response.bytes().await.map_err(|error| {
            if error.is_timeout() {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "TDengine response timed out after {}ms: {error}",
                        self.query_timeout_ms
                    ),
                )
            } else {
                io::Error::other(format!("TDengine response body: {error}"))
            }
        })?;
        if bytes.len() > MAX_SQL_RESPONSE_BYTES {
            return Err(io::Error::other(format!(
                "TDengine response exceeds {} bytes (statement: {})",
                MAX_SQL_RESPONSE_BYTES,
                statement.chars().take(180).collect::<String>()
            )));
        }
        let body: RestResponse = serde_json::from_slice(&bytes)
            .map_err(|error| io::Error::other(format!("TDengine response ({status}): {error}")))?;
        let Some(code) = body.code else {
            return Err(io::Error::other(format!(
                "TDengine response missing code (statement: {})",
                statement.chars().take(180).collect::<String>()
            )));
        };
        if code != 0 {
            return Err(io::Error::other(format!(
                "TDengine SQL error {code}: {} (statement: {})",
                body.desc,
                statement.chars().take(180).collect::<String>()
            )));
        }
        match body.data {
            Some(data) => Ok(data),
            None if is_query(statement) => Err(io::Error::other(format!(
                "TDengine query response missing data (statement: {})",
                statement.chars().take(180).collect::<String>()
            ))),
            None => Ok(Vec::new()),
        }
    }

    pub async fn ping(&self) -> io::Result<()> {
        self.sql_retry("SELECT SERVER_VERSION()", 3)
            .await
            .map(|_| ())
    }

    /// Verifies the database's actual KEEP setting through TDengine metadata.
    ///
    /// TDengine 3.3 exposes `information_schema.ins_databases.keep` as text and
    /// commonly renders the three storage-tier values as `days,days,days`.
    /// Only a single positive day count or three identical positive counts are
    /// accepted. Multi-tier retention has no single safe boundary and is
    /// rejected rather than guessed. Missing databases, duplicate/malformed rows
    /// and query failures are errors.
    pub async fn verified_retention(&self) -> io::Result<VerifiedRetention> {
        let statement = retention_statement(&self.database);
        let rows = self.sql(&statement).await?;
        if rows.len() != 1 {
            return Err(io::Error::other(format!(
                "TDengine retention verification expected one database row for {}, got {}",
                self.database,
                rows.len()
            )));
        }
        let row = &rows[0];
        if row.len() != 1 {
            return Err(io::Error::other(format!(
                "TDengine retention verification expected one KEEP column, got {}",
                row.len()
            )));
        }
        let keep_days = parse_keep_days(&row[0]).ok_or_else(|| {
            io::Error::other(format!(
                "invalid TDengine KEEP for {}: {:?}",
                self.database, row[0]
            ))
        })?;
        Ok(VerifiedRetention { keep_days })
    }

    /// Verified retention cutoff for the supplied wall-clock millisecond.
    /// Errors mean retention cannot be classified safely; callers must not
    /// interpret an empty historical result as pre-listing emptiness.
    pub async fn retention_boundary_ms(&self, now_ms: u64) -> io::Result<u64> {
        Ok(self.verified_retention().await?.boundary_ms(now_ms))
    }

    /// Creates the database and the four tables used by phase P0/P1. Safe to
    /// call on every start. Production deployments can set `auto_create=false`
    /// and apply the DDL from the runbook instead.
    pub async fn ensure_schema(
        &self,
        config: &HistoryConfig,
        symbols: &[SymbolSpec],
    ) -> io::Result<()> {
        if !config.auto_create {
            return self.verify_schema(config, symbols).await;
        }
        let db_name = history_table_name(&self.database);
        let db = valid_identifier(&db_name)?;
        if config.auto_create {
            self.sql_root(&format!(
                "CREATE DATABASE IF NOT EXISTS {db} PRECISION 'us' KEEP {} DURATION {} \
                 VGROUPS {} REPLICA {} CACHEMODEL 'last_row'",
                config.keep_days,
                database_duration(config.keep_days),
                config.vgroups,
                config.replica
            ))
            .await?;
        }
        // The same client is used with /rest/sql/<db>, so the database must
        // already exist even when auto_create is disabled.
        for interval in ["1s", "1m", "5m"] {
            self.sql(&format!(
                "CREATE STABLE IF NOT EXISTS bars_{interval} (\
                 ts TIMESTAMP, open DECIMAL(38,18), high DECIMAL(38,18), \
                 low DECIMAL(38,18), close DECIMAL(38,18), volume DECIMAL(38,18), \
                 quote_volume DECIMAL(38,18), taker_base DECIMAL(38,18), \
                 taker_quote DECIMAL(38,18), trades BIGINT UNSIGNED, last_ts TIMESTAMP, \
                 first_log BIGINT, first_ord INT, last_log BIGINT, last_ord INT, \
                 rev INT, source TINYINT, sealed BOOL, seq BIGINT\
                 ) TAGS (symbol VARCHAR(32))"
            ))
            .await?;
        }
        self.sql(
            "CREATE STABLE IF NOT EXISTS bar_state (\
             ts TIMESTAMP, sealed_through TIMESTAMP, first_ts TIMESTAMP, revision BIGINT, \
             repair_floor_seq BIGINT, last_log BIGINT, last_ord INT, writer_epoch VARCHAR(64), \
             fence BIGINT\
             ) TAGS (symbol VARCHAR(32))",
        )
        .await?;
        // Upgrade an existing state stable in place. New databases already have
        // the column; `ALTER STABLE ... ADD COLUMN` is not idempotent.
        let columns = self.sql("DESCRIBE bar_state").await?;
        let has_fence = columns.iter().any(|row| {
            row.first()
                .and_then(Value::as_str)
                .is_some_and(|name| name == "fence")
        });
        if !has_fence {
            self.sql("ALTER STABLE bar_state ADD COLUMN fence BIGINT")
                .await?;
        }
        self.sql(
            "CREATE STABLE IF NOT EXISTS bar_gaps (\
             ts TIMESTAMP, gap_start TIMESTAMP, gap_end TIMESTAMP, open BOOL, \
             i VARCHAR(16), reason TINYINT, detail VARCHAR(256)\
             ) TAGS (symbol VARCHAR(32))",
        )
        .await?;
        // Upgrade an existing gap stable in place. Legacy rows have NULL
        // interval/reason/detail; NULL interval means every interval.
        let columns = self.sql("DESCRIBE bar_gaps").await?;
        for (name, definition) in [
            ("i", "VARCHAR(16)"),
            ("reason", "TINYINT"),
            ("detail", "VARCHAR(256)"),
        ] {
            let present = columns.iter().any(|row| {
                row.first()
                    .and_then(Value::as_str)
                    .is_some_and(|column| column == name)
            });
            if !present {
                self.sql(&format!(
                    "ALTER STABLE bar_gaps ADD COLUMN {name} {definition}"
                ))
                .await?;
            }
        }
        self.sql(
            "CREATE STABLE IF NOT EXISTS bar_revisions (\
             ts TIMESTAMP, i VARCHAR(16), open_ts TIMESTAMP, rev INT, \
             old_json VARCHAR(16384), new_json VARCHAR(16384), source VARCHAR(16)\
             ) TAGS (symbol VARCHAR(32))",
        )
        .await?;
        self.sql(
            "CREATE STABLE IF NOT EXISTS bar_imports (\
             ts TIMESTAMP, file_name VARCHAR(256), sha256 VARCHAR(64), row_count BIGINT, status VARCHAR(32)\
             ) TAGS (symbol VARCHAR(32))",
        )
        .await?;
        self.sql("CREATE TABLE IF NOT EXISTS bar_meta (ts TIMESTAMP, schema_version INT, created_at TIMESTAMP, note VARCHAR(256))")
            .await?;
        self.sql("INSERT INTO bar_meta VALUES (NOW, 1, NOW, 'historical bars P1')")
            .await?;
        // Public mark/index ticks are additive: a deployment that only serves
        // trade bars keeps its existing schema. Aggregation to klines happens
        // at read time with TDengine INTERVAL/FIRST/LAST.
        self.sql(
            "CREATE STABLE IF NOT EXISTS price_ticks (\
             ts TIMESTAMP, mark DECIMAL(38,18), idx DECIMAL(38,18)\
             ) TAGS (symbol VARCHAR(32))",
        )
        .await?;

        for symbol in symbols {
            let table_symbol = history_table_name(&symbol.symbol);
            let name = valid_identifier(&table_symbol)?;
            self.sql(&format!(
                "CREATE TABLE IF NOT EXISTS price_ticks_{name} USING price_ticks TAGS ('{name}')"
            ))
            .await?;
            for interval in ["1s", "1m", "5m"] {
                self.sql(&format!(
                    "CREATE TABLE IF NOT EXISTS bars_{interval}_{name} \
                     USING bars_{interval} TAGS ('{name}')"
                ))
                .await?;
            }
            for stable in ["bar_state", "bar_gaps", "bar_revisions", "bar_imports"] {
                self.sql(&format!(
                    "CREATE TABLE IF NOT EXISTS {stable}_{name} USING {stable} TAGS ('{name}')"
                ))
                .await?;
            }
        }
        self.verify_schema(config, symbols).await
    }

    /// Verifies an operator-managed schema without issuing DDL or metadata
    /// writes. Used when `--tdengine-auto-create=false` and by read-only
    /// services.
    pub async fn verify_schema(
        &self,
        config: &HistoryConfig,
        symbols: &[SymbolSpec],
    ) -> io::Result<()> {
        let db_name = history_table_name(&self.database);
        let db = valid_identifier(&db_name)?;
        let rows = self
            .sql(&format!(
                "SELECT name, `precision`, `keep`, `replica`, `vgroups`, `cachemodel` \
                 FROM information_schema.ins_databases WHERE name={}",
                sql_literal(db)
            ))
            .await?;
        if rows.len() != 1 {
            return Err(io::Error::other(format!(
                "TDengine schema verification expected one database row for {db}, got {}",
                rows.len()
            )));
        }
        let row = &rows[0];
        if row.len() < 6 {
            return Err(io::Error::other(format!(
                "TDengine schema verification short database row: {} columns",
                row.len()
            )));
        }
        let precision = required_string(&row[1], "database.precision")?;
        if !precision.eq_ignore_ascii_case("us") {
            return Err(io::Error::other(format!(
                "TDengine database {db} precision is {precision:?}, expected us"
            )));
        }
        let keep_days = parse_keep_days(&row[2]).ok_or_else(|| {
            io::Error::other(format!("invalid TDengine KEEP for {db}: {:?}", row[2]))
        })?;
        let replica = required_int_u32(&row[3], "database.replica")?;
        let vgroups = required_int_u32(&row[4], "database.vgroups")?;
        let cache = required_string(&row[5], "database.cachemodel")?;
        if !config.read_only {
            if keep_days < u64::from(config.keep_days) {
                return Err(io::Error::other(format!(
                    "TDengine database {db} KEEP {keep_days}d is shorter than requested {}d",
                    config.keep_days
                )));
            }
            if replica < config.replica {
                return Err(io::Error::other(format!(
                    "TDengine database {db} REPLICA {replica} is below requested {}",
                    config.replica
                )));
            }
            if vgroups < config.vgroups {
                return Err(io::Error::other(format!(
                    "TDengine database {db} VGROUPS {vgroups} is below requested {}",
                    config.vgroups
                )));
            }
            if !cache.eq_ignore_ascii_case("last_row") {
                return Err(io::Error::other(format!(
                    "TDengine database {db} CACHEMODEL is {cache:?}, expected last_row"
                )));
            }
        }

        for interval in ["1s", "1m", "5m"] {
            self.verify_table(&format!("bars_{interval}"), BARS_COLUMNS, true)
                .await?;
        }
        self.verify_table("bar_state", STATE_COLUMNS, true).await?;
        self.verify_table("bar_gaps", GAP_COLUMNS, true).await?;
        self.verify_table("bar_revisions", REVISION_COLUMNS, true)
            .await?;
        self.verify_table("bar_imports", IMPORT_COLUMNS, true)
            .await?;
        self.verify_table("bar_meta", META_COLUMNS, false).await?;
        // `price_ticks` is additive and created by the history writer. A
        // read-only replica may start before its writer has created it (and
        // before any mark source exists), so a missing table only disables the
        // mark/index REST history rather than failing startup.
        if let Err(error) = self.verify_table("price_ticks", PRICE_COLUMNS, true).await {
            tracing::warn!(%error, "price_ticks schema missing; mark/index history disabled");
        }

        let versions = self
            .sql("SELECT schema_version FROM bar_meta ORDER BY ts DESC LIMIT 1")
            .await?;
        let version = versions
            .first()
            .and_then(|row| row.first())
            .ok_or_else(|| io::Error::other("bar_meta has no schema_version row"))?;
        let version = required_int_u32(version, "bar_meta.schema_version")?;
        if version != SCHEMA_VERSION {
            return Err(io::Error::other(format!(
                "TDengine bar_meta schema_version is {version}, expected {SCHEMA_VERSION}"
            )));
        }

        for symbol in symbols {
            let table_symbol = history_table_name(&symbol.symbol);
            let name = valid_identifier(&table_symbol)?;
            for interval in ["1s", "1m", "5m"] {
                self.verify_table(&format!("bars_{interval}_{name}"), BARS_COLUMNS, true)
                    .await?;
            }
            for (stable, columns) in [
                ("bar_state", STATE_COLUMNS),
                ("bar_gaps", GAP_COLUMNS),
                ("bar_revisions", REVISION_COLUMNS),
                ("bar_imports", IMPORT_COLUMNS),
            ] {
                self.verify_table(&format!("{stable}_{name}"), columns, true)
                    .await?;
            }
        }
        Ok(())
    }

    async fn verify_table(
        &self,
        table: &str,
        expected: &[(&str, &str)],
        require_symbol_tag: bool,
    ) -> io::Result<()> {
        let rows = self.sql(&format!("DESCRIBE {table}")).await?;
        let mut columns = HashMap::new();
        let mut has_symbol_tag = false;
        for row in &rows {
            let name = row.first().and_then(Value::as_str).ok_or_else(|| {
                io::Error::other(format!("invalid DESCRIBE row for {table}: {row:?}"))
            })?;
            let kind = row
                .get(1)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_ascii_uppercase()
                .replace(' ', "");
            let tag = row.get(3).and_then(Value::as_str) == Some("TAG");
            if name == "symbol" && tag {
                has_symbol_tag = true;
            }
            columns.insert(name.to_string(), kind);
        }
        for (name, expected_kind) in expected {
            let kind = columns.get(*name).ok_or_else(|| {
                io::Error::other(format!("TDengine table {table} is missing column {name}"))
            })?;
            let matches = if *expected_kind == "DECIMAL" {
                kind.starts_with("DECIMAL")
            } else if *expected_kind == "VARCHAR" {
                kind == "VARCHAR" || kind.starts_with("VARCHAR(")
            } else {
                kind == *expected_kind
            };
            if !matches {
                return Err(io::Error::other(format!(
                    "TDengine table {table}.{name} has type {kind}, expected {expected_kind}"
                )));
            }
        }
        if require_symbol_tag && !has_symbol_tag {
            return Err(io::Error::other(format!(
                "TDengine table {table} is missing the symbol tag"
            )));
        }
        Ok(())
    }

    /// Drops the store, used by integration tests to isolate databases.
    pub async fn drop_database(&self) -> io::Result<()> {
        let db_name = history_table_name(&self.database);
        let db = valid_identifier(&db_name)?;
        // A DROP against /rest/sql without a database is handled by a fresh
        // client with the same credentials.
        let url = format!("{}/rest/sql", self.base);
        let response = self
            .http
            .post(url)
            .basic_auth(&self.user, Some(&self.password))
            .body(format!("DROP DATABASE IF EXISTS {db}"))
            .send()
            .await
            .map_err(|error| io::Error::other(format!("TDengine drop: {error}")))?;
        let status = response.status();
        if !status.is_success() {
            return Err(io::Error::other(format!(
                "TDengine drop HTTP error {status}"
            )));
        }
        let body: RestResponse = response.json().await.map_err(|error| {
            io::Error::other(format!("TDengine drop response ({status}): {error}"))
        })?;
        let Some(code) = body.code else {
            return Err(io::Error::other("TDengine drop response missing code"));
        };
        if code != 0 {
            return Err(io::Error::other(format!(
                "TDengine drop error: {}",
                body.desc
            )));
        }
        Ok(())
    }

    /// Reads the current state row and rejects a writer whose fencing token is
    /// older than the persisted one. Returns `PermissionDenied` so callers can
    /// distinguish a fencing loss from a transient SQL failure.
    pub async fn fence_check(&self, symbol: &str, fence: u64) -> io::Result<()> {
        if let Some(state) = state::read_state(self, symbol).await?
            && state.fence > fence
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "stale history writer fence {fence} for {symbol}; durable fence is {}",
                    state.fence
                ),
            ));
        }
        Ok(())
    }

    /// Fenced upsert: checks the durable writer fence immediately before and
    /// after the write. The pre-check rejects a writer that already lost the
    /// Lease; the post-check detects a takeover that raced the in-flight
    /// write, so the stale writer cannot advance its cursor or finality.
    pub async fn upsert_fenced(
        &self,
        interval_ms: u64,
        symbol: &str,
        rows: &[BarRow],
        fence: u64,
    ) -> io::Result<()> {
        self.fence_check(symbol, fence).await?;
        self.upsert_owned(interval_ms, symbol, rows).await?;
        self.fence_check(symbol, fence).await
    }

    /// Upserts rows after the caller has verified that it still owns the
    /// symbol's Lease and its durable fence. The steady-state writer uses this
    /// fast path so healthy bar writes issue one INSERT without two
    /// `bar_state` SELECT round trips; uncertain ownership still goes through
    /// `upsert_fenced`/explicit pre and post checks.
    pub async fn upsert_owned(
        &self,
        interval_ms: u64,
        symbol: &str,
        rows: &[BarRow],
    ) -> io::Result<()> {
        self.upsert(interval_ms, symbol, rows).await
    }

    /// Upserts rows into one subtable. An existing `(symbol, ts)` is replaced,
    /// so retries are idempotent. One statement targets one subtable: TDengine
    /// batches are not atomic across subtables.
    ///
    /// Every row is validated before any SQL is constructed. The returned
    /// `io::Error` retains a [`BarRowValidationError`] as its source, identifying
    /// the window and field to quarantine.
    pub async fn upsert(&self, interval_ms: u64, symbol: &str, rows: &[BarRow]) -> io::Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        for row in rows {
            decimal::validate_bar(row)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        }
        let table = table_name(interval_ms, symbol)?;
        let mut statement = format!("INSERT INTO {table} VALUES ");
        for (index, row) in rows.iter().enumerate() {
            if index > 0 {
                statement.push(' ');
            }
            statement.push_str(&row_values(row));
        }
        self.sql(&statement).await.map(|_| ())
    }

    /// Persists all valid rows and returns rejected rows for quarantine.
    ///
    /// This is the poison-row isolation boundary for writer/import batches: one
    /// invalid row is omitted before SQL construction and cannot make valid
    /// siblings fail repeatedly. If all rows are invalid no SQL is sent. SQL
    /// failures for the valid subset are still returned as errors.
    pub async fn upsert_valid_rows(
        &self,
        interval_ms: u64,
        symbol: &str,
        rows: &[BarRow],
    ) -> io::Result<Vec<BarRowValidationError>> {
        let mut valid = Vec::with_capacity(rows.len());
        let mut rejected = Vec::new();
        for row in rows {
            match decimal::validate_bar(row) {
                Ok(()) => valid.push(row.clone()),
                Err(error) => rejected.push(error),
            }
        }
        self.upsert(interval_ms, symbol, &valid).await?;
        Ok(rejected)
    }

    /// Reads raw stored rows in `[from_us, to_us)`.
    pub async fn bars(
        &self,
        interval_ms: u64,
        symbol: &str,
        from_us: u64,
        to_us: u64,
    ) -> io::Result<Vec<BarRow>> {
        self.bars_bounded(interval_ms, symbol, from_us, to_us, None)
            .await
    }

    /// Reads at most `limit` raw stored rows in `[from_us, to_us)`.
    ///
    /// Request handlers use this to push the response page size into SQL, so
    /// a wide client range cannot make the server materialize every retained
    /// row and then discard all but the page in memory. An empty range or a
    /// zero limit returns no rows without issuing SQL.
    pub async fn bars_limited(
        &self,
        interval_ms: u64,
        symbol: &str,
        from_us: u64,
        to_us: u64,
        limit: usize,
    ) -> io::Result<Vec<BarRow>> {
        if limit == 0 {
            validate_range(from_us, to_us)?;
            return Ok(Vec::new());
        }
        self.bars_bounded(interval_ms, symbol, from_us, to_us, Some(limit))
            .await
    }

    async fn bars_bounded(
        &self,
        interval_ms: u64,
        symbol: &str,
        from_us: u64,
        to_us: u64,
        limit: Option<usize>,
    ) -> io::Result<Vec<BarRow>> {
        validate_range(from_us, to_us)?;
        if from_us == to_us {
            return Ok(Vec::new());
        }
        let table = self.bar_table(interval_ms, symbol)?;
        let limit = limit.map_or_else(String::new, |limit| format!(" LIMIT {limit}"));
        let statement = format!(
            "SELECT {COLUMNS} FROM {table} WHERE ts >= {from_us} AND ts < {to_us} ORDER BY ts{limit}"
        );
        self.query_bars(&statement).await
    }

    /// Whether a materialized source table has any rows at all.
    ///
    /// `Ok(false)` means a successful query found no rows. Identifier and SQL
    /// failures are returned as errors and must not be treated as emptiness.
    pub async fn has_bars(&self, interval_ms: u64, symbol: &str) -> io::Result<bool> {
        let table = self.bar_table(interval_ms, symbol)?;
        let rows = self.sql(&format!("SELECT 1 FROM {table} LIMIT 1")).await?;
        Ok(!rows.is_empty())
    }

    /// Whether `interval_ms` has at least one stored row in `[from_us, to_us)`.
    ///
    /// This is range-local availability, not proof that every no-trade window
    /// is complete. Callers must still reject known open gaps and expired
    /// ranges before densifying. Query errors and reversed ranges are errors;
    /// an empty half-open range is `Ok(false)` without issuing SQL.
    pub async fn has_bars_in_range(
        &self,
        interval_ms: u64,
        symbol: &str,
        from_us: u64,
        to_us: u64,
    ) -> io::Result<bool> {
        validate_range(from_us, to_us)?;
        if from_us == to_us {
            return Ok(false);
        }
        let table = self.bar_table(interval_ms, symbol)?;
        let rows = self
            .sql(&format!(
                "SELECT 1 FROM {table} WHERE ts >= {from_us} AND ts < {to_us} LIMIT 1"
            ))
            .await?;
        Ok(!rows.is_empty())
    }

    /// Row with the highest `market_seq` in `[from_us, to_us)` (`ts` breaks
    /// ties), used to compare materialization frontiers when selecting a
    /// rollup source for a bounded request. Ordering by `seq` rather than `ts`
    /// also observes late updates to an older window.
    pub async fn latest_bar_in_range(
        &self,
        interval_ms: u64,
        symbol: &str,
        from_us: u64,
        to_us: u64,
    ) -> io::Result<Option<BarRow>> {
        validate_range(from_us, to_us)?;
        if from_us == to_us {
            return Ok(None);
        }
        let table = self.bar_table(interval_ms, symbol)?;
        let rows = self
            .query_bars(&format!(
                "SELECT {COLUMNS} FROM {table} WHERE ts >= {from_us} AND ts < {to_us} \
                 ORDER BY seq DESC, ts DESC LIMIT 1"
            ))
            .await?;
        Ok(rows.into_iter().next())
    }

    /// Rolls a materialized source series into a coarser interval at read time.
    ///
    /// `source_ms` is chosen by the caller: `bars_5m` when it has data and the
    /// target is a whole number of 5-minute windows, otherwise `bars_1m`.
    pub async fn rollup(
        &self,
        interval_ms: u64,
        source_ms: u64,
        symbol: &str,
        from_us: u64,
        to_us: u64,
    ) -> io::Result<Vec<BarRow>> {
        validate_range(from_us, to_us)?;
        if from_us == to_us {
            return Ok(Vec::new());
        }
        let table = self.bar_table(source_ms, symbol)?;
        let window = tdengine_interval(interval_ms).ok_or_else(|| {
            io::Error::other(format!("unsupported historical interval {interval_ms}ms"))
        })?;
        let statement = format!(
            "SELECT _wstart AS ts, CAST(FIRST(open) AS VARCHAR), CAST(MAX(high) AS VARCHAR), \
             CAST(MIN(low) AS VARCHAR), CAST(LAST(close) AS VARCHAR), \
             CAST(SUM(volume) AS VARCHAR), CAST(SUM(quote_volume) AS VARCHAR), \
             CAST(SUM(taker_base) AS VARCHAR), CAST(SUM(taker_quote) AS VARCHAR), \
             SUM(trades), LAST(last_ts), \
             CAST(MIN(CAST(first_log AS DECIMAL(38,0)) * 4294967296 + first_ord) AS VARCHAR), \
             CAST(MAX(CAST(last_log AS DECIMAL(38,0)) * 4294967296 + last_ord) AS VARCHAR), \
             MAX(rev), MAX(source), MAX(CAST(sealed AS INT)), MAX(seq) \
             FROM {table} WHERE ts >= {from_us} AND ts < {to_us} INTERVAL({window})"
        );
        self.query_rollup_bars(&statement).await
    }

    /// Close of the last stored bar before `ts_us`, used to synthesize flat
    /// windows. Never sourced from a wall clock.
    pub async fn previous_close(
        &self,
        interval_ms: u64,
        symbol: &str,
        ts_us: u64,
    ) -> io::Result<Option<matchengine_raft::order_book::Fixed>> {
        validate_range(0, ts_us)?;
        let table = self.bar_table(interval_ms, symbol)?;
        let data = self
            .sql(&format!(
                "SELECT CAST(close AS VARCHAR) FROM {table} WHERE ts < {ts_us} ORDER BY ts DESC LIMIT 1"
            ))
            .await?;
        let Some(row) = data.first() else {
            return Ok(None);
        };
        if row.len() != 1 {
            return Err(io::Error::other(format!(
                "invalid previous-close row: {} columns",
                row.len()
            )));
        }
        decimal_at(row, 0).map(Some)
    }

    /// Appends one public mark/index observation. One row per observed
    /// millisecond; a duplicate timestamp replaces the row, so a retry is
    /// idempotent.
    pub async fn upsert_price_tick(
        &self,
        symbol: &str,
        ts_ms: u64,
        mark: matchengine_raft::order_book::Fixed,
        index: matchengine_raft::order_book::Fixed,
    ) -> io::Result<()> {
        if mark <= matchengine_raft::order_book::Fixed::ZERO
            || index <= matchengine_raft::order_book::Fixed::ZERO
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "mark/index must be positive",
            ));
        }
        validate_price_decimal(mark, "mark")?;
        validate_price_decimal(index, "index")?;
        let ts_us = ts_ms
            .checked_mul(1_000)
            .filter(|value| *value <= i64::MAX as u64)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("mark timestamp {ts_ms}ms is outside TIMESTAMP range"),
                )
            })?;
        let table = price_table(symbol)?;
        self.sql(&format!(
            "INSERT INTO {table} VALUES ({ts_us}, {}, {})",
            decimal::to_sql(mark),
            decimal::to_sql(index)
        ))
        .await
        .map(|_| ())
    }

    /// Aggregated mark/index OHLC windows, newest query bounded by
    /// `[from_us, to_us)`.
    pub async fn price_bars(
        &self,
        symbol: &str,
        kind: PriceKind,
        from_us: u64,
        to_us: u64,
        interval_ms: u64,
    ) -> io::Result<Vec<PriceBar>> {
        validate_range(from_us, to_us)?;
        if from_us == to_us {
            return Ok(Vec::new());
        }
        let table = price_table(symbol)?;
        let column = kind.column();
        let window = price_interval(interval_ms).ok_or_else(|| {
            io::Error::other(format!("unsupported mark history interval {interval_ms}ms"))
        })?;
        let data = self
            .sql(&format!(
                "SELECT _wstart AS ts, CAST(FIRST({column}) AS VARCHAR), \
                 CAST(MAX({column}) AS VARCHAR), CAST(MIN({column}) AS VARCHAR), \
                 CAST(LAST({column}) AS VARCHAR), COUNT(*) \
                 FROM {table} WHERE ts >= {from_us} AND ts < {to_us} INTERVAL({window})"
            ))
            .await?;
        let mut bars = Vec::with_capacity(data.len());
        for (index, values) in data.into_iter().enumerate() {
            bars.push(parse_price_bar(&values).map_err(|error| {
                io::Error::other(format!("invalid TDengine price row {index}: {error}"))
            })?);
        }
        Ok(bars)
    }

    /// Newest stored public price timestamp in microseconds.
    pub async fn latest_price_ts(&self, symbol: &str) -> io::Result<Option<u64>> {
        let table = price_table(symbol)?;
        // TDengine rejects `MAX(ts)` on the primary timestamp column; LAST
        // reads the last cached value and is the supported form.
        let data = self.sql(&format!("SELECT LAST(ts) FROM {table}")).await?;
        let Some(row) = data.first() else {
            return Ok(None);
        };
        if row.len() != 1 {
            return Err(io::Error::other(format!(
                "invalid latest-price row: {} columns",
                row.len()
            )));
        }
        if row[0].is_null() {
            return Ok(None);
        }
        timestamp_us(&row[0], "latest_price.ts").map(Some)
    }

    /// Bars whose `seq` is at least `since`, inside a bounded repair slice.
    /// Ordered by `seq` so a client repairing missed frames gets the current
    /// state of each affected window, newest first.
    pub async fn bars_since(
        &self,
        interval_ms: u64,
        symbol: &str,
        from_us: u64,
        to_us: u64,
        since: u64,
        limit: usize,
    ) -> io::Result<Vec<BarRow>> {
        validate_range(from_us, to_us)?;
        if from_us == to_us {
            return Ok(Vec::new());
        }
        let table = self.bar_table(interval_ms, symbol)?;
        // A coarser bar that opens before the slice can still be changed by a
        // trade inside it; select windows that overlap the slice, not only
        // windows whose open time is inside it.
        let first_open_us = from_us.saturating_sub(interval_ms.saturating_mul(1_000));
        self.query_bars(&format!(
            "SELECT {COLUMNS} FROM {table} WHERE ts > {first_open_us} AND ts < {to_us} \
             AND seq >= {since} ORDER BY seq DESC, ts DESC LIMIT {limit}"
        ))
        .await
    }

    /// Highest `market_seq` among bars whose window ends at or before
    /// `cutoff_us`. This is the repair floor: a cursor at or below it cannot
    /// prove that every later change is still inside the repair slice.
    pub async fn repair_floor_seq(&self, symbol: &str, cutoff_us: u64) -> io::Result<u64> {
        if cutoff_us == 0 {
            return Ok(0);
        }
        let mut floor = 0u64;
        for interval in [SEC_MS, MIN_MS, FIVE_MIN_MS] {
            let table = self.bar_table(interval, symbol)?;
            let width_us = interval.saturating_mul(1_000);
            // Only windows that end at or before the slice are outside it.
            // A coarser window that starts before the cutoff but overlaps the
            // slice can still change inside it, so it belongs to repair.
            let Some(older_than_us) = cutoff_us.checked_sub(width_us) else {
                continue;
            };
            let rows = self
                .sql(&format!(
                    "SELECT MAX(seq) FROM {table} WHERE ts <= {older_than_us}"
                ))
                .await?;
            let Some(value) = rows.first().and_then(|row| row.first()) else {
                continue;
            };
            if value.is_null() {
                continue;
            }
            floor = floor.max(required_bigint_u64(value, "bars.repair_floor_seq")?);
        }
        Ok(floor)
    }

    /// Newest stored row, used to reconcile the first live/replayed trade after
    /// a restart with rows that may have succeeded before another interval
    /// failed. A missing row is normal for a new symbol.
    pub async fn latest_bar(&self, interval_ms: u64, symbol: &str) -> io::Result<Option<BarRow>> {
        let table = self.bar_table(interval_ms, symbol)?;
        let rows = self
            .query_bars(&format!(
                "SELECT {COLUMNS} FROM {table} ORDER BY ts DESC LIMIT 1"
            ))
            .await?;
        Ok(rows.into_iter().next())
    }

    /// Last stored open time, for "most recent N bars" requests.
    pub async fn last_ts(&self, interval_ms: u64, symbol: &str) -> io::Result<Option<u64>> {
        let table = self.bar_table(interval_ms, symbol)?;
        // TDengine 3.3.6 rejects MAX() on TIMESTAMP; an ordered LIMIT 1 is
        // exact and uses the same primary index as a point lookup.
        let data = self
            .sql(&format!("SELECT ts FROM {table} ORDER BY ts DESC LIMIT 1"))
            .await?;
        let Some(row) = data.first() else {
            return Ok(None);
        };
        if row.len() != 1 {
            return Err(io::Error::other(format!(
                "invalid last-timestamp row: {} columns",
                row.len()
            )));
        }
        timestamp_us(&row[0], "ts").map(Some)
    }

    /// First stored open time.
    ///
    /// Used to classify a range as pre-listing rather than expired. `MIN()` is
    /// rejected on TDengine TIMESTAMP, so this is an ordered point read.
    pub async fn earliest_ts(&self, interval_ms: u64, symbol: &str) -> io::Result<Option<u64>> {
        let table = self.bar_table(interval_ms, symbol)?;
        let data = self
            .sql(&format!("SELECT ts FROM {table} ORDER BY ts ASC LIMIT 1"))
            .await?;
        let Some(row) = data.first() else {
            return Ok(None);
        };
        if row.len() != 1 {
            return Err(io::Error::other(format!(
                "invalid first-timestamp row: {} columns",
                row.len()
            )));
        }
        timestamp_us(&row[0], "ts").map(Some)
    }

    fn bar_table(&self, interval_ms: u64, symbol: &str) -> io::Result<String> {
        table_name(interval_ms, symbol)
    }

    async fn query_bars(&self, statement: &str) -> io::Result<Vec<BarRow>> {
        let data = self.sql(statement).await?;
        let mut rows = Vec::with_capacity(data.len());
        for (index, values) in data.into_iter().enumerate() {
            rows.push(parse_row(&values).map_err(|error| {
                io::Error::other(format!("invalid TDengine bar row {index}: {error}"))
            })?);
        }
        Ok(rows)
    }

    async fn query_rollup_bars(&self, statement: &str) -> io::Result<Vec<BarRow>> {
        let data = self.sql(statement).await?;
        let mut rows = Vec::with_capacity(data.len());
        for (index, values) in data.into_iter().enumerate() {
            rows.push(parse_rollup_row(&values).map_err(|error| {
                io::Error::other(format!("invalid TDengine rollup row {index}: {error}"))
            })?);
        }
        Ok(rows)
    }
}

const COLUMNS: &str = "ts, CAST(open AS VARCHAR), CAST(high AS VARCHAR), CAST(low AS VARCHAR), \
    CAST(close AS VARCHAR), CAST(volume AS VARCHAR), CAST(quote_volume AS VARCHAR), \
    CAST(taker_base AS VARCHAR), CAST(taker_quote AS VARCHAR), trades, last_ts, \
    first_log, first_ord, last_log, last_ord, rev, source, sealed, seq";

fn row_values(row: &BarRow) -> String {
    let opt_u64 = |value: Option<u64>| {
        value
            .map(|v| v.to_string())
            .unwrap_or_else(|| "NULL".into())
    };
    let opt_u32 = |value: Option<u32>| {
        value
            .map(|v| v.to_string())
            .unwrap_or_else(|| "NULL".into())
    };
    format!(
        "({}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {})",
        row.ts_us,
        decimal::to_sql(row.open),
        decimal::to_sql(row.high),
        decimal::to_sql(row.low),
        decimal::to_sql(row.close),
        decimal::to_sql(row.volume),
        decimal::to_sql(row.quote_volume),
        decimal::to_sql(row.taker_base),
        decimal::to_sql(row.taker_quote),
        row.trades,
        opt_u64(row.last_ts_us),
        opt_u64(row.first_log),
        opt_u32(row.first_ord),
        opt_u64(row.last_log),
        opt_u32(row.last_ord),
        row.rev,
        row.source,
        if row.sealed { "true" } else { "false" },
        row.seq
    )
}

fn decimal_at(values: &[Value], index: usize) -> io::Result<matchengine_raft::order_book::Fixed> {
    let value = value_at(values, index, "DECIMAL")?;
    let text = required_string(value, &format!("DECIMAL column {index}"))?;
    decimal::parse(text)
        .ok_or_else(|| io::Error::other(format!("invalid DECIMAL at column {index}: {text:?}")))
}

fn parse_row(values: &[Value]) -> io::Result<BarRow> {
    if values.len() < 19 {
        return Err(io::Error::other(format!(
            "short bar row: {} columns",
            values.len()
        )));
    }
    let mut row = BarRow::new(timestamp_us(&values[0], "ts")?);
    row.open = decimal_at(values, 1)?;
    row.high = decimal_at(values, 2)?;
    row.low = decimal_at(values, 3)?;
    row.close = decimal_at(values, 4)?;
    row.volume = decimal_at(values, 5)?;
    row.quote_volume = decimal_at(values, 6)?;
    row.taker_base = decimal_at(values, 7)?;
    row.taker_quote = decimal_at(values, 8)?;
    row.trades = required_u64(&values[9], "trades")?;
    row.last_ts_us = optional_timestamp_us(&values[10], "last_ts")?;
    row.first_log = optional_bigint_u64(&values[11], "first_log")?;
    row.first_ord = optional_int_u32(&values[12], "first_ord")?;
    row.last_log = optional_bigint_u64(&values[13], "last_log")?;
    row.last_ord = optional_int_u32(&values[14], "last_ord")?;
    row.rev = required_i32(&values[15], "rev")?;
    row.source = required_i8(&values[16], "source")?;
    row.sealed = bar_sealed(&values[17])?;
    row.seq = required_bigint_u64(&values[18], "seq")?;
    Ok(row)
}

fn parse_rollup_row(values: &[Value]) -> io::Result<BarRow> {
    if values.len() < 17 {
        return Err(io::Error::other(format!(
            "short rollup bar row: {} columns",
            values.len()
        )));
    }
    let mut row = BarRow::new(timestamp_us(&values[0], "ts")?);
    row.open = decimal_at(values, 1)?;
    row.high = decimal_at(values, 2)?;
    row.low = decimal_at(values, 3)?;
    row.close = decimal_at(values, 4)?;
    row.volume = decimal_at(values, 5)?;
    row.quote_volume = decimal_at(values, 6)?;
    row.taker_base = decimal_at(values, 7)?;
    row.taker_quote = decimal_at(values, 8)?;
    row.trades = required_u64(&values[9], "trades")?;
    row.last_ts_us = optional_timestamp_us(&values[10], "last_ts")?;
    (row.first_log, row.first_ord) = pair_at(&values[11], "first_pair")?;
    (row.last_log, row.last_ord) = pair_at(&values[12], "last_pair")?;
    row.rev = required_i32(&values[13], "rev")?;
    row.source = required_i8(&values[14], "source")?;
    row.sealed = bar_sealed(&values[15])?;
    row.seq = required_bigint_u64(&values[16], "seq")?;
    Ok(row)
}

/// Decodes a `(log_index << 32) | ordinal` composite selected by `MIN`/`MAX`
/// in a SQL rollup. The pair always comes from one child row.
fn pair_at(value: &Value, column: &str) -> io::Result<(Option<u64>, Option<u32>)> {
    if value.is_null() {
        return Ok((None, None));
    }
    let text = value
        .as_str()
        .ok_or_else(|| io::Error::other(format!("invalid {column}: {value:?}")))?;
    let pair: u128 = text
        .split('.')
        .next()
        .unwrap_or(text)
        .parse()
        .map_err(|_| io::Error::other(format!("invalid {column}: {value:?}")))?;
    let log = u64::try_from(pair >> 32)
        .map_err(|_| io::Error::other(format!("{column} log overflow: {value:?}")))?;
    let ord = (pair & 0xFFFF_FFFF) as u32;
    Ok((Some(log), Some(ord)))
}

fn value_at<'a>(values: &'a [Value], index: usize, column: &str) -> io::Result<&'a Value> {
    values
        .get(index)
        .ok_or_else(|| io::Error::other(format!("missing TDengine column {index} ({column})")))
}

/// Strict TIMESTAMP decoder shared by bars, state and gap rows.
///
/// Accepted forms are an exact non-negative integer microsecond value (JSON
/// number or digit-only string), or an RFC3339/ISO-8601 UTC date-time with `T`
/// or a space separator, optional 1-6 digit fractional seconds, and either `Z`
/// or a numeric `+HH:MM`/`-HH:MM` offset. Values outside TDengine's signed
/// 64-bit microsecond TIMESTAMP range, pre-epoch values, nulls, floats and
/// timestamps without a timezone are rejected.
pub(crate) fn timestamp_us(value: &Value, column: &str) -> io::Result<u64> {
    let parsed = match value {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => parse_timestamp_us(text),
        _ => None,
    };
    parsed
        .filter(|value| *value <= i64::MAX as u64)
        .ok_or_else(|| {
            io::Error::other(format!("invalid TDengine TIMESTAMP in {column}: {value:?}"))
        })
}

/// Nullable counterpart of [`timestamp_us`]. Only JSON null means absent;
/// every other value goes through the same strict decoder.
pub(crate) fn optional_timestamp_us(value: &Value, column: &str) -> io::Result<Option<u64>> {
    if value.is_null() {
        Ok(None)
    } else {
        timestamp_us(value, column).map(Some)
    }
}

/// Canonical BOOL decoder. TDengine's REST adapter emits JSON booleans; integer
/// and string lookalikes are intentionally not accepted.
pub(crate) fn boolean(value: &Value, column: &str) -> io::Result<bool> {
    value
        .as_bool()
        .ok_or_else(|| io::Error::other(format!("invalid TDengine BOOL in {column}: {value:?}")))
}

/// Bar rollups explicitly cast `sealed` to INT for `MAX`. Accept only that
/// documented 0/1 representation in addition to the canonical JSON BOOL.
fn bar_sealed(value: &Value) -> io::Result<bool> {
    match value {
        Value::Bool(value) => Ok(*value),
        Value::Number(number) if number.as_u64() == Some(0) => Ok(false),
        Value::Number(number) if number.as_u64() == Some(1) => Ok(true),
        _ => Err(io::Error::other(format!(
            "invalid TDengine BOOL in sealed: {value:?}"
        ))),
    }
}

/// Exact unsigned integer decoder. Digit-only strings are accepted because
/// taosAdapter versions differ in their numeric JSON mapping.
pub(crate) fn required_u64(value: &Value, column: &str) -> io::Result<u64> {
    let parsed = match value {
        Value::Number(number) => number.as_u64(),
        Value::String(text)
            if !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            text.parse().ok()
        }
        _ => None,
    };
    parsed.ok_or_else(|| {
        io::Error::other(format!(
            "invalid TDengine unsigned integer in {column}: {value:?}"
        ))
    })
}

fn required_i64(value: &Value, column: &str) -> io::Result<i64> {
    let parsed = match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.parse().ok(),
        _ => None,
    };
    parsed
        .ok_or_else(|| io::Error::other(format!("invalid TDengine integer in {column}: {value:?}")))
}

fn optional_i64(value: &Value, column: &str) -> io::Result<Option<i64>> {
    if value.is_null() {
        Ok(None)
    } else {
        required_i64(value, column).map(Some)
    }
}

pub(crate) fn required_bigint_u64(value: &Value, column: &str) -> io::Result<u64> {
    u64::try_from(required_i64(value, column)?)
        .map_err(|_| io::Error::other(format!("negative TDengine BIGINT in {column}: {value:?}")))
}

fn optional_bigint_u64(value: &Value, column: &str) -> io::Result<Option<u64>> {
    optional_i64(value, column)?
        .map(|value| {
            u64::try_from(value).map_err(|_| {
                io::Error::other(format!("negative TDengine BIGINT in {column}: {value:?}"))
            })
        })
        .transpose()
}

pub(crate) fn required_int_u32(value: &Value, column: &str) -> io::Result<u32> {
    let value = required_i64(value, column)?;
    u32::try_from(value)
        .ok()
        .filter(|value| *value <= i32::MAX as u32)
        .ok_or_else(|| io::Error::other(format!("TDengine INT out of range in {column}: {value}")))
}

fn optional_int_u32(value: &Value, column: &str) -> io::Result<Option<u32>> {
    optional_i64(value, column)?
        .map(|value| required_int_u32(&Value::from(value), column))
        .transpose()
}

fn required_i32(value: &Value, column: &str) -> io::Result<i32> {
    i32::try_from(required_i64(value, column)?)
        .map_err(|_| io::Error::other(format!("TDengine INT out of range in {column}: {value:?}")))
}

fn required_i8(value: &Value, column: &str) -> io::Result<i8> {
    i8::try_from(required_i64(value, column)?).map_err(|_| {
        io::Error::other(format!(
            "TDengine TINYINT out of range in {column}: {value:?}"
        ))
    })
}

pub(crate) fn required_string<'a>(value: &'a Value, column: &str) -> io::Result<&'a str> {
    value
        .as_str()
        .ok_or_else(|| io::Error::other(format!("invalid TDengine string in {column}: {value:?}")))
}

/// Parses exact numeric microseconds or a supported RFC3339/ISO-8601 form.
fn parse_timestamp_us(text: &str) -> Option<u64> {
    if !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()) {
        return text
            .parse::<u64>()
            .ok()
            .filter(|value| *value <= i64::MAX as u64);
    }
    let bytes = text.as_bytes();
    if bytes.len() < 20
        || bytes.get(4) != Some(&b'-')
        || bytes.get(7) != Some(&b'-')
        || !matches!(bytes.get(10), Some(b'T') | Some(b' '))
        || bytes.get(13) != Some(&b':')
        || bytes.get(16) != Some(&b':')
    {
        return None;
    }
    let number = |range: std::ops::Range<usize>| -> Option<u64> {
        let text = std::str::from_utf8(bytes.get(range)?).ok()?;
        if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        text.parse().ok()
    };
    let year = i64::try_from(number(0..4)?).ok()?;
    let month = u32::try_from(number(5..7)?).ok()?;
    let day = u32::try_from(number(8..10)?).ok()?;
    let hour = number(11..13)?;
    let minute = number(14..16)?;
    let second = number(17..19)?;
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    let (fraction_micros, timezone_start) = if bytes.get(19) == Some(&b'.') {
        let mut end = 20;
        while bytes.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
        let fraction = std::str::from_utf8(bytes.get(20..end)?).ok()?;
        if fraction.is_empty() || fraction.len() > 6 {
            return None;
        }
        let micros = fraction.parse::<u64>().ok()? * 10u64.pow((6 - fraction.len()) as u32);
        (micros, end)
    } else {
        (0, 19)
    };

    let offset_seconds = match bytes.get(timezone_start..) {
        Some([b'Z']) => 0_i64,
        Some([sign, hour_h, hour_l, b':', minute_h, minute_l])
            if *sign == b'+' || *sign == b'-' =>
        {
            let offset_hour = digit(*hour_h)? as i64 * 10 + digit(*hour_l)? as i64;
            let offset_minute = digit(*minute_h)? as i64 * 10 + digit(*minute_l)? as i64;
            if offset_hour > 23 || offset_minute > 59 {
                return None;
            }
            let seconds = offset_hour * 3_600 + offset_minute * 60;
            if *sign == b'-' { -seconds } else { seconds }
        }
        _ => return None,
    };

    let days = days_from_civil(year, month, day)?;
    let local_seconds = days
        .checked_mul(86_400)?
        .checked_add(hour as i64 * 3_600)?
        .checked_add(minute as i64 * 60)?
        .checked_add(second as i64)?;
    let utc_seconds = local_seconds.checked_sub(offset_seconds)?;
    let micros = u64::try_from(utc_seconds)
        .ok()?
        .checked_mul(1_000_000)?
        .checked_add(fraction_micros)?;
    (micros <= i64::MAX as u64).then_some(micros)
}

fn digit(byte: u8) -> Option<u64> {
    byte.is_ascii_digit().then(|| u64::from(byte - b'0'))
}

/// Howard Hinnant's civil-date algorithm; days since 1970-01-01.
fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    if !(1..=12).contains(&month) {
        return None;
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let month_days = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let month = usize::try_from(month).ok()?.checked_sub(1)?;
    let day = i64::from(day);
    if day < 1 || day > month_days[month] {
        return None;
    }
    let month = month as i64 + 1;
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// Maps a Binance interval to a TDengine `INTERVAL(...)` window. UTC only;
/// time-zone anchors are phase P5.
pub fn tdengine_interval(interval_ms: u64) -> Option<&'static str> {
    let min = super::MIN_MS;
    if interval_ms == 3 * min {
        Some("3m")
    } else if interval_ms == 5 * min {
        Some("5m")
    } else if interval_ms == 15 * min {
        Some("15m")
    } else if interval_ms == 30 * min {
        Some("30m")
    } else if interval_ms == 60 * min {
        Some("1h")
    } else if interval_ms == 120 * min {
        Some("2h")
    } else if interval_ms == 240 * min {
        Some("4h")
    } else if interval_ms == 360 * min {
        Some("6h")
    } else if interval_ms == 480 * min {
        Some("8h")
    } else if interval_ms == 720 * min {
        Some("12h")
    } else if interval_ms == 1_440 * min {
        Some("24h")
    } else if interval_ms == 4_320 * min {
        Some("72h")
    } else if interval_ms == 10_080 * min {
        Some("1w, 4d") // Monday 00:00 UTC
    } else if interval_ms == 43_200 * min {
        Some("1n") // natural month
    } else {
        None
    }
}

/// TDengine requires `KEEP >= 3 * DURATION`. The default 10-day duration makes
/// every configured retention shorter than 30 days impossible to create even
/// though the CLI/CRD only requires one day. Scale the duration down with the
/// requested KEEP so a short-retention lab/probe database can be created.
fn database_duration(keep_days: u32) -> String {
    let hours = (u64::from(keep_days) * 24 / 3).clamp(1, 24 * 10);
    if hours % 24 == 0 {
        format!("{}d", hours / 24)
    } else {
        format!("{hours}h")
    }
}

fn validate_range(from_us: u64, to_us: u64) -> io::Result<()> {
    if from_us > to_us {
        return Err(io::Error::other(format!(
            "invalid TDengine time range [{from_us}, {to_us})"
        )));
    }
    if to_us > i64::MAX as u64 {
        return Err(io::Error::other(format!(
            "TDengine time range endpoint {to_us} exceeds TIMESTAMP capacity"
        )));
    }
    Ok(())
}

fn is_query(statement: &str) -> bool {
    let statement = statement.trim_start();
    let keyword = statement
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    matches!(keyword.as_str(), "SELECT" | "SHOW" | "DESCRIBE")
}

/// Escapes a runtime string for a single-quoted TDengine SQL literal.
pub(crate) fn sql_literal(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// TDengine 3.3 treats `keep` as a reserved keyword, so the column has to be
/// backtick-quoted. An unquoted `CAST(keep AS VARCHAR)` is a syntax error on a
/// real server even though the wire response shape is identical.
fn retention_statement(database: &str) -> String {
    format!(
        "SELECT CAST(`keep` AS VARCHAR) FROM information_schema.ins_databases \
         WHERE name = {}",
        sql_literal(database)
    )
}

fn parse_keep_days(value: &Value) -> Option<u64> {
    let text = match value {
        Value::Number(number) => return number.as_u64().filter(|days| *days > 0),
        Value::String(text) => text,
        _ => return None,
    };
    let parts = text.split(',').collect::<Vec<_>>();
    if parts.len() != 1 && parts.len() != 3 {
        return None;
    }
    let mut days = None;
    for part in parts {
        let part = part.strip_suffix('d').unwrap_or(part);
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let parsed = part.parse::<u64>().ok().filter(|value| *value > 0)?;
        if days.is_some_and(|current| current != parsed) {
            return None;
        }
        days = Some(parsed);
    }
    days
}

/// Every table/tag identifier is derived through this one path so a symbol
/// accepted by the CLI (`btc-usdt`) always maps to the same TDengine name
/// (`bars_1s_btc_usdt`) in schema creation, upserts and queries.
fn table_name(interval_ms: u64, symbol: &str) -> io::Result<String> {
    let table_symbol = history_table_name(symbol);
    let name = valid_identifier(&table_symbol)?;
    let suffix = match interval_ms {
        super::SEC_MS => "1s",
        super::MIN_MS => "1m",
        super::FIVE_MIN_MS => "5m",
        other => {
            return Err(io::Error::other(format!("no table for interval {other}ms")));
        }
    };
    Ok(format!("bars_{suffix}_{name}"))
}

fn price_table(symbol: &str) -> io::Result<String> {
    let table_symbol = history_table_name(symbol);
    let name = valid_identifier(&table_symbol)?;
    Ok(format!("price_ticks_{name}"))
}

fn price_interval(interval_ms: u64) -> Option<&'static str> {
    if interval_ms == SEC_MS {
        Some("1s")
    } else if interval_ms == MIN_MS {
        Some("1m")
    } else {
        tdengine_interval(interval_ms)
    }
}

fn validate_price_decimal(
    value: matchengine_raft::order_book::Fixed,
    field: &str,
) -> io::Result<()> {
    let raw = value.raw();
    if raw <= -decimal::DECIMAL_MAX_RAW || raw >= decimal::DECIMAL_MAX_RAW {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{field} is outside DECIMAL(38,18): raw={raw}"),
        ));
    }
    Ok(())
}

fn parse_price_bar(values: &[Value]) -> io::Result<PriceBar> {
    if values.len() < 6 {
        return Err(io::Error::other(format!(
            "short price bar row: {} columns",
            values.len()
        )));
    }
    Ok(PriceBar {
        ts_us: timestamp_us(&values[0], "price.ts")?,
        open: decimal_at(values, 1)?,
        high: decimal_at(values, 2)?,
        low: decimal_at(values, 3)?,
        close: decimal_at(values, 4)?,
        ticks: required_u64(&values[5], "price.ticks")?,
    })
}

fn valid_identifier(name: &str) -> io::Result<&str> {
    let valid = name.len() <= crate::config::MAX_TDENGINE_IDENTIFIER_LEN
        && name
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte == b'_')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && !crate::config::is_reserved_tdengine_identifier(name);
    if valid {
        Ok(name)
    } else {
        Err(io::Error::other(format!(
            "unsafe TDengine identifier: {name}"
        )))
    }
}

#[cfg(test)]
pub(super) use tests::{respond_each, respond_once};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::FIVE_MIN_MS;
    use crate::history::MIN_MS;
    use matchengine_raft::order_book::Fixed;
    use serde_json::json;

    pub(crate) async fn respond_once(status: &str, body: &str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let status = status.to_string();
        let body = body.to_string();
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            use tokio::io::AsyncWriteExt;

            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = Vec::new();
            let mut chunk = [0_u8; 4096];
            let header_end = loop {
                let size = stream.read(&mut chunk).await.unwrap();
                if size == 0 {
                    return;
                }
                buffer.extend_from_slice(&chunk[..size]);
                if let Some(position) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                    break position + 4;
                }
            };
            let header = String::from_utf8_lossy(&buffer[..header_end]);
            let length = header.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            });
            if let Some(length) = length {
                while buffer.len() < header_end + length {
                    let size = stream.read(&mut chunk).await.unwrap();
                    if size == 0 {
                        return;
                    }
                    buffer.extend_from_slice(&chunk[..size]);
                }
            }
            let _ = stream
                .write_all(
                    format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await;
        });
        url
    }

    pub(crate) async fn respond_each(bodies: Vec<&'static str>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            use tokio::io::AsyncWriteExt;

            for body in bodies {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buffer = Vec::new();
                let mut chunk = [0_u8; 4096];
                let header_end = loop {
                    let size = stream.read(&mut chunk).await.unwrap();
                    if size == 0 {
                        break 0;
                    }
                    buffer.extend_from_slice(&chunk[..size]);
                    if let Some(position) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                        break position + 4;
                    }
                };
                if header_end == 0 {
                    continue;
                }
                let header = String::from_utf8_lossy(&buffer[..header_end]);
                let length = header.lines().find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                });
                if let Some(length) = length {
                    while buffer.len() < header_end + length {
                        let size = stream.read(&mut chunk).await.unwrap();
                        if size == 0 {
                            break;
                        }
                        buffer.extend_from_slice(&chunk[..size]);
                    }
                }
                let _ = stream
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            }
        });
        url
    }

    #[tokio::test]
    async fn repair_floor_uses_the_highest_sequence_older_than_the_slice() {
        let url = respond_each(vec![
            r#"{"code":0,"desc":"Success","data":[[null]]}"#,
            r#"{"code":0,"desc":"Success","data":[[7]]}"#,
            r#"{"code":0,"desc":"Success","data":[[9]]}"#,
        ])
        .await;
        let store = HistoryStore::new(&HistoryConfig {
            url,
            ..HistoryConfig::default()
        })
        .unwrap();
        assert_eq!(
            9,
            store
                .repair_floor_seq("btc-usdt", 1_000_000_000)
                .await
                .unwrap()
        );
    }

    #[test]
    fn rollup_pair_columns_split_into_one_row() {
        assert_eq!(
            (Some(14), Some(4)),
            pair_at(&json!("60129542148"), "last_pair").unwrap()
        );
        assert_eq!(
            (None, None),
            pair_at(&serde_json::Value::Null, "first_pair").unwrap()
        );
    }

    #[tokio::test]
    async fn rollup_query_decodes_one_pair_from_each_extreme_child() {
        let body = concat!(
            r#"{"code":0,"desc":"Success","data":[["#,
            r#"1735689600000000,"1.000000000000000001","2.000000000000000002","#,
            r#""0.500000000000000001","1.500000000000000001","3.000000000000000003","#,
            r#""3.000000000000000003","1.000000000000000001","1.000000000000000001","#,
            r#"2,1735689601000000,"38654705672","60129542148",1,0,1,9]]}"#
        );
        let url = respond_each(vec![body]).await;
        let store = HistoryStore::new(&HistoryConfig {
            url,
            ..HistoryConfig::default()
        })
        .unwrap();
        let rows = store
            .rollup(30 * MIN_MS, MIN_MS, "btc-usdt", 0, 1)
            .await
            .unwrap();
        assert_eq!(1, rows.len());
        assert_eq!((Some(9), Some(8)), (rows[0].first_log, rows[0].first_ord));
        assert_eq!((Some(14), Some(4)), (rows[0].last_log, rows[0].last_ord));
        assert_eq!(9, rows[0].seq);
    }

    #[tokio::test]
    async fn stale_writer_fence_is_rejected() {
        let state = r#"{"code":0,"desc":"Success","data":[["2025-01-02T00:00:00.000001Z","2025-01-02T00:00:00.123456Z",1735776000000000,7,99,123,4,"writer-b",5]]}"#;
        let url = respond_once("200 OK", state).await;
        let store = HistoryStore::new(&HistoryConfig {
            url,
            ..HistoryConfig::default()
        })
        .unwrap();
        let error = store.fence_check("btc-usdt", 4).await.unwrap_err();
        assert_eq!(std::io::ErrorKind::PermissionDenied, error.kind());

        // Equal fences are the same writer process; only a higher durable fence
        // fences it out.
        let url = respond_once("200 OK", state).await;
        let store = HistoryStore::new(&HistoryConfig {
            url,
            ..HistoryConfig::default()
        })
        .unwrap();
        assert!(store.fence_check("btc-usdt", 5).await.is_ok());
    }

    #[tokio::test]
    async fn stale_writer_fence_is_rejected_before_the_insert() {
        let state = r#"{"code":0,"desc":"Success","data":[["2025-01-02T00:00:00.000001Z","2025-01-02T00:00:00.123456Z",1735776000000000,7,99,123,4,"writer-b",5]]}"#;
        let url = respond_once("200 OK", state).await;
        let store = HistoryStore::new(&HistoryConfig {
            url,
            ..HistoryConfig::default()
        })
        .unwrap();
        let row = BarRow::new(1_735_776_000_000_000);
        let error = store
            .upsert_fenced(MIN_MS, "btc-usdt", std::slice::from_ref(&row), 4)
            .await
            .unwrap_err();
        assert_eq!(std::io::ErrorKind::PermissionDenied, error.kind());
    }

    #[tokio::test]
    async fn owned_upsert_uses_one_request_without_fence_selects() {
        let url = respond_once("200 OK", r#"{"code":0,"desc":"Success","data":[]}"#).await;
        let store = HistoryStore::new(&HistoryConfig {
            url,
            ..HistoryConfig::default()
        })
        .unwrap();
        let price = decimal::parse("1").unwrap();
        let mut row = BarRow::new(1_735_776_000_000_000);
        row.open = price;
        row.high = price;
        row.low = price;
        row.close = price;
        store
            .upsert_owned(MIN_MS, "btc-usdt", std::slice::from_ref(&row))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn malformed_success_responses_are_not_durable_acknowledgements() {
        for (status, body, expected) in [
            ("200 OK", "{}", "missing code"),
            ("200 OK", r#"{"desc":"no code"}"#, "missing code"),
            ("500 Internal Server Error", r#"{"code":0}"#, "HTTP error"),
            ("200 OK", r#"{"code":1,"desc":"failed"}"#, "SQL error 1"),
        ] {
            let url = respond_once(status, body).await;
            let config = HistoryConfig {
                url,
                ..HistoryConfig::default()
            };
            let store = HistoryStore::new(&config).unwrap();
            let error = store
                .sql("INSERT INTO bars_1s_eurusd VALUES (0)")
                .await
                .unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }

        let url = respond_once("200 OK", r#"{"code":0,"desc":"Success"}"#).await;
        let config = HistoryConfig {
            url,
            ..HistoryConfig::default()
        };
        let store = HistoryStore::new(&config).unwrap();
        let error = store.sql("SELECT 1").await.unwrap_err();
        assert!(error.to_string().contains("missing data"), "{error}");

        let url = respond_once("200 OK", r#"{"code":0,"desc":"Success","data":[]}"#).await;
        let config = HistoryConfig {
            url,
            ..HistoryConfig::default()
        };
        let store = HistoryStore::new(&config).unwrap();
        assert!(
            store
                .sql("SELECT SERVER_VERSION()")
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn timestamp_parser_matches_rest_format() {
        assert_eq!(
            parse_timestamp_us("2025-01-02T00:00:00.123456Z"),
            Some(1_735_776_000_123_456)
        );
        assert_eq!(parse_timestamp_us("not-a-date"), None);
    }

    #[test]
    fn identifiers_reject_leading_digits_and_reserved_words() {
        for invalid in ["123bars", "select", "keep", "interval", "table"] {
            assert!(valid_identifier(invalid).is_err(), "accepted {invalid}");
        }
        for valid in ["market_bars", "_bars", "bars", "b2"] {
            assert!(valid_identifier(valid).is_ok(), "rejected {valid}");
        }
    }

    #[test]
    fn hyphenated_symbols_use_one_sanitized_identifier_everywhere() {
        let symbol = "btc-usdt";
        let sanitized = history_table_name(symbol);
        assert_eq!("btc_usdt", sanitized);
        assert_eq!("btc_usdt", valid_identifier(&sanitized).unwrap());
        for (interval, expected) in [
            (super::super::SEC_MS, "bars_1s_btc_usdt"),
            (super::super::MIN_MS, "bars_1m_btc_usdt"),
            (super::super::FIVE_MIN_MS, "bars_5m_btc_usdt"),
        ] {
            assert_eq!(expected, table_name(interval, symbol).unwrap());
            assert_eq!(expected, table_name(interval, "btc_usdt").unwrap());
        }
        // The database identifier follows the same rule, including the REST
        // URL path segment used by `sql()` and `drop_database()`.
        let config = HistoryConfig {
            database: "market-bars".to_string(),
            ..HistoryConfig::default()
        };
        let store = HistoryStore::new(&config).unwrap();
        assert_eq!("market_bars", store.database);
        let sanitized_db = history_table_name(&store.database);
        assert_eq!("market_bars", valid_identifier(&sanitized_db).unwrap());
    }

    #[test]
    fn strict_timestamp_decoder_accepts_supported_exact_forms() {
        let expected = 1_735_776_000_123_456u64;
        for value in [
            json!(expected),
            json!("1735776000123456"),
            json!("2025-01-02T00:00:00.123456Z"),
            json!("2025-01-02 00:00:00.123456Z"),
            json!("2025-01-02T01:00:00.123456+01:00"),
            json!("2025-01-01T19:00:00.123456-05:00"),
        ] {
            assert_eq!(timestamp_us(&value, "ts").unwrap(), expected, "{value}");
        }
        assert_eq!(
            timestamp_us(&json!("2025-01-02T00:00:00Z"), "ts").unwrap(),
            1_735_776_000_000_000
        );
        assert_eq!(
            timestamp_us(&json!("2025-01-02T00:00:00.1Z"), "ts").unwrap(),
            1_735_776_000_100_000
        );
    }

    #[test]
    fn strict_timestamp_decoder_rejects_missing_null_wrong_and_ambiguous_values() {
        for value in [
            Value::Null,
            json!(true),
            json!(1.5),
            json!(-1),
            json!("-1"),
            json!("2025-01-02T00:00:00"),
            json!("2025-02-30T00:00:00Z"),
            json!("2025-01-02T00:00:60Z"),
            json!("2025-01-02T00:00:00.1234567Z"),
            json!("2025-01-02T00:00:00+24:00"),
            json!("2025-01-02T00:00:00+00:99"),
            json!("1969-12-31T23:59:59Z"),
        ] {
            assert!(timestamp_us(&value, "ts").is_err(), "{value}");
        }
        assert!(
            optional_timestamp_us(&Value::Null, "last_ts")
                .unwrap()
                .is_none()
        );
        assert!(optional_timestamp_us(&json!(true), "last_ts").is_err());
    }

    #[test]
    fn strict_bool_decoder_separates_canonical_and_rollup_forms() {
        assert!(boolean(&json!(true), "open").unwrap());
        assert!(!boolean(&json!(false), "open").unwrap());
        for value in [json!(1), json!(0), json!("true"), Value::Null] {
            assert!(boolean(&value, "open").is_err(), "{value}");
        }
        assert!(bar_sealed(&json!(true)).unwrap());
        assert!(!bar_sealed(&json!(false)).unwrap());
        assert!(bar_sealed(&json!(1)).unwrap());
        assert!(!bar_sealed(&json!(0)).unwrap());
        assert!(bar_sealed(&json!(2)).is_err());
        assert!(bar_sealed(&Value::Null).is_err());
    }

    #[test]
    fn bar_row_rejects_null_timestamp_instead_of_using_epoch() {
        let mut row = vec![
            json!(1_735_689_600_000_000u64),
            json!("1"),
            json!("1"),
            json!("1"),
            json!("1"),
            json!("0"),
            json!("0"),
            json!("0"),
            json!("0"),
            json!(1),
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            json!(0),
            json!(0),
            json!(true),
            json!(1),
        ];
        assert!(parse_row(&row).is_ok());
        row[0] = Value::Null;
        assert!(parse_row(&row).is_err());
    }

    #[tokio::test]
    async fn has_bars_distinguishes_empty_rows_from_query_errors() {
        for (body, expected) in [
            (r#"{"code":0,"desc":"Success","data":[]}"#, Some(false)),
            (r#"{"code":0,"desc":"Success","data":[[1]]}"#, Some(true)),
            (r#"{"code":0,"desc":"Success"}"#, None),
            (r#"{"code":1,"desc":"probe failed"}"#, None),
        ] {
            let url = respond_once("200 OK", body).await;
            let store = HistoryStore::new(&HistoryConfig {
                url,
                ..HistoryConfig::default()
            })
            .unwrap();
            match expected {
                Some(expected) => assert_eq!(
                    store.has_bars(FIVE_MIN_MS, "btc-usdt").await.unwrap(),
                    expected
                ),
                None => assert!(store.has_bars(FIVE_MIN_MS, "btc-usdt").await.is_err()),
            }
        }
    }

    #[tokio::test]
    async fn zero_limit_bar_page_returns_empty_and_validates_the_range() {
        let store = HistoryStore::new(&HistoryConfig::default()).unwrap();
        assert!(
            store
                .bars_limited(MIN_MS, "btc-usdt", 1_000, 2_000, 0)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .bars_limited(MIN_MS, "btc-usdt", 2_000, 1_000, 0)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn range_probe_is_half_open_and_propagates_errors() {
        let store = HistoryStore::new(&HistoryConfig::default()).unwrap();
        assert!(
            !store
                .has_bars_in_range(MIN_MS, "btc-usdt", 10, 10)
                .await
                .unwrap()
        );
        assert!(
            store
                .has_bars_in_range(MIN_MS, "btc-usdt", 11, 10)
                .await
                .is_err()
        );

        for (body, expected) in [
            (r#"{"code":0,"desc":"Success","data":[]}"#, Some(false)),
            (r#"{"code":0,"desc":"Success","data":[[1]]}"#, Some(true)),
            (r#"{"code":1,"desc":"range probe failed"}"#, None),
        ] {
            let url = respond_once("200 OK", body).await;
            let store = HistoryStore::new(&HistoryConfig {
                url,
                ..HistoryConfig::default()
            })
            .unwrap();
            match expected {
                Some(expected) => assert_eq!(
                    store
                        .has_bars_in_range(MIN_MS, "btc-usdt", 10, 20)
                        .await
                        .unwrap(),
                    expected
                ),
                None => assert!(
                    store
                        .has_bars_in_range(MIN_MS, "btc-usdt", 10, 20)
                        .await
                        .is_err()
                ),
            }
        }
    }

    #[tokio::test]
    async fn retention_is_verified_from_database_metadata() {
        for keep in ["365", "365,365,365", "365d,365d,365d"] {
            let body = format!(r#"{{"code":0,"desc":"Success","data":[["{keep}"]]}}"#);
            let url = respond_once("200 OK", &body).await;
            let store = HistoryStore::new(&HistoryConfig {
                url,
                ..HistoryConfig::default()
            })
            .unwrap();
            let retention = store.verified_retention().await.unwrap();
            assert_eq!(retention.keep_days, 365);
            assert_eq!(retention.boundary_ms(400 * 86_400_000), 35 * 86_400_000);
            assert_eq!(retention.boundary_ms(86_400_000), 0);
        }
    }

    #[tokio::test]
    async fn retention_verification_fails_closed_on_missing_or_malformed_rows() {
        for body in [
            r#"{"code":0,"desc":"Success","data":[]}"#,
            r#"{"code":0,"desc":"Success","data":[[]]}"#,
            r#"{"code":0,"desc":"Success","data":[[null]]}"#,
            r#"{"code":0,"desc":"Success","data":[[true]]}"#,
            r#"{"code":0,"desc":"Success","data":[["0"]]}"#,
            r#"{"code":0,"desc":"Success","data":[["365,366,365"]]}"#,
            r#"{"code":0,"desc":"Success","data":[["365","365"]]}"#,
            r#"{"code":0,"desc":"Success","data":[["365"],["365"]]}"#,
        ] {
            let url = respond_once("200 OK", body).await;
            let store = HistoryStore::new(&HistoryConfig {
                url,
                ..HistoryConfig::default()
            })
            .unwrap();
            assert!(store.verified_retention().await.is_err(), "{body}");
        }
    }

    #[test]
    fn retention_parser_and_boundary_arithmetic_are_strict() {
        assert_eq!(parse_keep_days(&json!(365)), Some(365));
        assert_eq!(parse_keep_days(&json!("365")), Some(365));
        assert_eq!(parse_keep_days(&json!("365,365,365")), Some(365));
        for value in [
            json!(0),
            json!(1.5),
            json!(" 365"),
            json!("365h"),
            json!("365,365"),
            json!("365,366,367"),
            json!("forever"),
        ] {
            assert_eq!(parse_keep_days(&value), None, "{value}");
        }
        let retention = VerifiedRetention { keep_days: 2 };
        assert_eq!(retention.boundary_ms(3 * 86_400_000), 86_400_000);
        assert_eq!(retention.boundary_ms(86_400_000), 0);
        assert_eq!(retention.boundary_ms(0), 0);
        assert_eq!(
            VerifiedRetention {
                keep_days: u64::MAX
            }
            .boundary_ms(u64::MAX),
            0
        );
    }

    #[test]
    fn retention_statement_quotes_the_reserved_keep_column() {
        let statement = retention_statement("market_bars");
        assert!(
            statement.contains("CAST(`keep` AS VARCHAR)"),
            "unquoted KEEP is a syntax error on TDengine 3.3: {statement}"
        );
        assert!(statement.contains("WHERE name = 'market_bars'"));
    }

    #[test]
    fn database_duration_scales_down_for_short_keep() {
        // TDengine rejects KEEP < 3 * DURATION. The default 10d duration
        // would make a one-day KEEP impossible.
        assert_eq!("8h", database_duration(1));
        assert_eq!("16h", database_duration(2));
        assert_eq!("1d", database_duration(3));
        assert_eq!("32h", database_duration(4));
        assert_eq!("10d", database_duration(30));
        assert_eq!("10d", database_duration(3_650));
    }

    #[tokio::test]
    async fn decimal_validation_is_typed_and_poison_rows_are_isolated() {
        let store = HistoryStore::new(&HistoryConfig::default()).unwrap();
        let mut poison = BarRow::new(42);
        let price = decimal::parse("1").unwrap();
        poison.open = price;
        poison.high = price;
        poison.low = price;
        poison.close = price;
        poison.volume = Fixed::from_raw(decimal::DECIMAL_MAX_RAW);
        let error = store
            .upsert(MIN_MS, "btc-usdt", std::slice::from_ref(&poison))
            .await
            .unwrap_err();
        let validation = error
            .get_ref()
            .and_then(|error| error.downcast_ref::<BarRowValidationError>())
            .expect("typed row validation error");
        assert_eq!(validation.window_us, 42);
        assert_eq!(validation.field, "volume");
        assert!(validation.is_decimal_out_of_range());

        let url = respond_once("200 OK", r#"{"code":0,"desc":"Success","data":[]}"#).await;
        let store = HistoryStore::new(&HistoryConfig {
            url,
            ..HistoryConfig::default()
        })
        .unwrap();
        let mut valid = BarRow::new(43);
        valid.open = price;
        valid.high = price;
        valid.low = price;
        valid.close = price;
        let rejected = store
            .upsert_valid_rows(MIN_MS, "btc-usdt", &[valid, poison])
            .await
            .unwrap();
        assert_eq!(rejected.len(), 1);
        assert_eq!(rejected[0].window_us, 42);
    }

    #[test]
    fn sql_literals_remain_escaped() {
        assert_eq!(sql_literal("market_bars"), "'market_bars'");
        assert_eq!(sql_literal("a'b\\c"), "'a\\'b\\\\c'");
    }

    #[test]
    fn rollup_windows_cover_the_binance_set() {
        assert_eq!(tdengine_interval(3 * super::super::MIN_MS), Some("3m"));
        assert_eq!(tdengine_interval(1_440 * super::super::MIN_MS), Some("24h"));
        assert_eq!(tdengine_interval(4_320 * super::super::MIN_MS), Some("72h"));
        assert_eq!(
            tdengine_interval(10_080 * super::super::MIN_MS),
            Some("1w, 4d")
        );
        assert_eq!(tdengine_interval(43_200 * super::super::MIN_MS), Some("1n"));
        assert_eq!(tdengine_interval(super::super::SEC_MS), None);
    }
}
