//! REST tail and gap recovery for the historical writer.
//!
//! REST is only a backfill source for the window between the last sealed live
//! bar and the feed. It never overwrites a live row: a window that already has
//! a row is skipped, a filled window is marked `source=rest`, and the range is
//! bracketed by `bar_gaps` rows so a reconciler can find work that still needs
//! a live-derived confirmation. All values come from source strings, parsed
//! into 18-scale `Fixed` without any float step.

use std::collections::HashMap;
use std::collections::HashSet;
use std::io;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_raft::order_book::Fixed;
use reqwest::Client;
use reqwest::StatusCode;
use serde_json::Value;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use crate::config::HistoryConfig;
use crate::config::SymbolSpec;
use crate::feed::Stats;

use super::BarRow;
use super::FIVE_MIN_MS;
use super::MIN_MS;
use super::MergeLocks;
use super::SEC_MS;
use super::decimal;
use super::state;
use super::tdengine::HistoryStore;

/// `source` value written to rows recovered from a REST source. Live rows use
/// the writer's own values (0/1 in deployed images); the archive importer owns
/// 1 as well, so REST rows are kept distinct at 2.
pub const SOURCE_REST: i8 = 2;
/// Published `GET /api/v3/klines` request weight.
const KLINE_WEIGHT: u32 = 2;
/// Default upper bound on pages fetched in one poll, per symbol and interval.
const MAX_PAGES_PER_POLL: usize = 64;

#[derive(Debug, Default)]
struct KlinePage {
    rows: Vec<BarRow>,
    /// Number of klines returned by the upstream before zero-trade windows are
    /// filtered. Binance pagination is based on this, not `rows.len()`.
    raw_count: usize,
    last_ts_ms: Option<u64>,
    throttled: bool,
}

/// Result of one REST backfill poll.
///
/// `complete` is false when the page cap, a budget denial or a short read
/// stopped the cursor before `to_us`; the caller must advance only to
/// `resume_from_us` and retry the remainder on the next poll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackfillOutcome {
    pub written: usize,
    pub complete: bool,
    /// First unprocessed window start in microseconds.
    pub resume_from_us: u64,
}

#[derive(Clone, Debug)]
pub struct RestTailConfig {
    pub enabled: bool,
    pub base_url: String,
    /// Upstream symbol. Empty derives an uppercase Binance-style symbol from
    /// the local one (`btc-usdt` -> `BTCUSDT`).
    pub symbol: String,
    pub intervals: Vec<u64>,
    pub poll_secs: u64,
    /// Share of the published 6000 weight/min ceiling assigned to this tail.
    pub weight_per_min: u32,
    pub page_limit: usize,
    /// Maximum Binance kline pages fetched per interval in one poll.
    pub max_pages_per_poll: usize,
}

impl RestTailConfig {
    pub fn from_config(config: &HistoryConfig) -> Self {
        Self {
            enabled: config.rest_tail_enabled,
            base_url: config.rest_tail_url.clone(),
            symbol: config.rest_tail_symbol.clone(),
            intervals: vec![SEC_MS, MIN_MS, FIVE_MIN_MS],
            poll_secs: config.rest_tail_poll_secs.max(5),
            weight_per_min: config.rest_tail_weight_per_min.max(KLINE_WEIGHT),
            page_limit: config.rest_tail_page_limit.clamp(1, 1_000),
            max_pages_per_poll: MAX_PAGES_PER_POLL,
        }
    }

    pub fn symbol_for(&self, local_symbol: &str) -> String {
        if self.symbol.is_empty() {
            local_symbol.to_ascii_uppercase().replace(['-', '_'], "")
        } else {
            self.symbol.clone()
        }
    }
}

#[derive(Debug)]
struct Budget {
    tokens: f64,
    capacity: f64,
    last: Instant,
    banned_until: Option<Instant>,
    last_denied: bool,
}

impl Budget {
    fn new(capacity: u32) -> Self {
        let capacity = capacity.max(KLINE_WEIGHT) as f64;
        Self {
            tokens: capacity,
            capacity,
            last: Instant::now(),
            banned_until: None,
            last_denied: false,
        }
    }

    fn allow(&mut self, weight: u32) -> bool {
        let now = Instant::now();
        let refill = now.duration_since(self.last).as_secs_f64() * (self.capacity / 60.0);
        self.tokens = (self.tokens + refill).min(self.capacity);
        self.last = now;
        if self.banned_until.is_some_and(|until| now < until) {
            self.last_denied = true;
            return false;
        }
        self.banned_until = None;
        if self.tokens >= weight as f64 {
            self.tokens -= weight as f64;
            self.last_denied = false;
            true
        } else {
            self.last_denied = true;
            false
        }
    }

    fn ban(&mut self, secs: u64) {
        self.banned_until = Some(Instant::now() + Duration::from_secs(secs.max(1)));
        self.tokens = 0.0;
        self.last_denied = true;
    }
}

pub struct RestTail {
    http: Client,
    config: RestTailConfig,
    budget: Mutex<Budget>,
    /// Shared with the live writer so a REST existence check and its upsert
    /// cannot race a live row for the same symbol.
    merge_locks: MergeLocks,
    /// Durable writer fence used for every REST upsert.
    fence: u64,
    /// Ranges whose rows were upserted but whose closing `bar_gaps` row could
    /// not be written. The rows are durable, so the poll may still advance its
    /// high-water mark; the close is retried on the next poll so a transient
    /// failure cannot leave the gap open forever. A process restart drops this
    /// list and fails closed: the durable gap stays open until an exact repair.
    pending_closes: Mutex<Vec<(String, u64, u64, u64)>>,
}

impl RestTail {
    pub fn new(config: RestTailConfig) -> io::Result<Self> {
        Self::with_context(config, MergeLocks::default(), 0)
    }

    pub fn with_context(
        config: RestTailConfig,
        merge_locks: MergeLocks,
        fence: u64,
    ) -> io::Result<Self> {
        let http = Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|error| io::Error::other(format!("REST tail HTTP client: {error}")))?;
        let budget = Budget::new(config.weight_per_min);
        Ok(Self {
            http,
            config,
            budget: Mutex::new(budget),
            merge_locks,
            fence,
            pending_closes: Mutex::new(Vec::new()),
        })
    }

    /// Retries closing ranges whose rows are already durable. Called at the
    /// start of every backfill poll, including an empty range, so the retry is
    /// not coupled to the high-water mark that has already advanced past them.
    async fn retry_pending_closes(&self, store: &HistoryStore, symbol: &str) {
        let pending: Vec<(u64, u64, u64)> = {
            let mut queued = self.pending_closes.lock().expect("pending close lock");
            let mut mine = Vec::new();
            queued.retain(|(queued_symbol, interval_ms, start, end)| {
                if queued_symbol == symbol {
                    mine.push((*interval_ms, *start, *end));
                    false
                } else {
                    true
                }
            });
            mine
        };
        for (interval_ms, start, end) in pending {
            match state::append_gap(
                store,
                symbol,
                start,
                end,
                false,
                Some(interval_ms),
                state::GAP_REASON_IMPORT,
                "rest tail",
            )
            .await
            {
                Ok(()) => tracing::info!(
                    %symbol,
                    interval_ms,
                    start_us = start,
                    end_us = end,
                    "REST tail closed a previously unclosed gap"
                ),
                Err(error) => {
                    tracing::warn!(
                        %error,
                        %symbol,
                        interval_ms,
                        start_us = start,
                        end_us = end,
                        "REST tail gap close retry failed; will retry"
                    );
                    self.queue_close(symbol, interval_ms, start, end);
                }
            }
        }
    }

    fn queue_close(&self, symbol: &str, interval_ms: u64, start_us: u64, end_us: u64) {
        let mut queued = self.pending_closes.lock().expect("pending close lock");
        if !queued
            .iter()
            .any(|(queued_symbol, queued_interval, start, end)| {
                queued_symbol == symbol
                    && *queued_interval == interval_ms
                    && *start == start_us
                    && *end == end_us
            })
        {
            queued.push((symbol.to_string(), interval_ms, start_us, end_us));
        }
    }

    /// Converts one Binance kline array to a stored row. Empty candles are
    /// dropped: the store is sparse and densification regenerates them.
    pub fn parse_kline(value: &Value) -> Option<BarRow> {
        let array = value.as_array()?;
        if array.len() < 11 {
            return None;
        }
        let trades = array[8].as_u64().unwrap_or(0);
        if trades == 0 {
            return None;
        }
        let decimal_at =
            |index: usize| -> Option<Fixed> { array[index].as_str().and_then(decimal::parse) };
        let open_ms = array[0].as_u64()?;
        let mut row = BarRow::new(open_ms.saturating_mul(1_000));
        row.open = decimal_at(1)?;
        row.high = decimal_at(2)?;
        row.low = decimal_at(3)?;
        row.close = decimal_at(4)?;
        row.volume = decimal_at(5)?;
        row.quote_volume = decimal_at(7)?;
        row.taker_base = decimal_at(9)?;
        row.taker_quote = decimal_at(10)?;
        row.trades = trades;
        row.source = SOURCE_REST;
        // A REST window is closed, but REST carries no trade ids and no
        // engine sequence. It stays unattributed until a reconciler confirms
        // it against live trades.
        row.sealed = true;
        Some(row)
    }

    async fn fetch(
        &self,
        symbol: &str,
        interval_ms: u64,
        from_ms: u64,
        to_ms: u64,
    ) -> io::Result<KlinePage> {
        if !self.budget.lock().expect("budget lock").allow(KLINE_WEIGHT) {
            return Ok(KlinePage {
                throttled: true,
                ..KlinePage::default()
            });
        }
        let interval = match interval_ms {
            SEC_MS => "1s",
            MIN_MS => "1m",
            FIVE_MIN_MS => "5m",
            _ => return Ok(KlinePage::default()),
        };
        // reqwest is built without the URL-encoding helper here; every value
        // in this query is an ASCII number or an upstream symbol identifier.
        let url = format!(
            "{}/api/v3/klines?symbol={symbol}&interval={interval}&startTime={from_ms}&endTime={to_ms}&limit={}",
            self.config.base_url.trim_end_matches('/'),
            self.config.page_limit
        );
        let response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|error| io::Error::other(format!("REST klines request: {error}")))?;
        let status = response.status();
        if status == StatusCode::TOO_MANY_REQUESTS {
            let secs = response
                .headers()
                .get("retry-after")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(60);
            self.budget.lock().expect("budget lock").ban(secs);
            tracing::warn!(secs, "REST tail rate limited");
            return Ok(KlinePage {
                throttled: true,
                ..KlinePage::default()
            });
        }
        if status == StatusCode::IM_A_TEAPOT {
            self.budget.lock().expect("budget lock").ban(60);
            tracing::warn!("REST tail banned by upstream");
            return Ok(KlinePage {
                throttled: true,
                ..KlinePage::default()
            });
        }
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(io::Error::other(format!(
                "REST klines {status}: {}",
                body.chars().take(200).collect::<String>()
            )));
        }
        let values: Vec<Value> = response
            .json()
            .await
            .map_err(|error| io::Error::other(format!("REST klines decode: {error}")))?;
        let raw_count = values.len();
        // Binance returns the open time in the first kline element. Use the
        // raw list for pagination even when zero-trade windows are filtered.
        let last_ts_ms = values
            .last()
            .and_then(|value| value.get(0))
            .and_then(Value::as_u64);
        let rows = values.iter().filter_map(Self::parse_kline).collect();
        Ok(KlinePage {
            rows,
            raw_count,
            last_ts_ms,
            throttled: false,
        })
    }

    /// Fills windows with no stored row in `[from_us, to_us)`, recording the
    /// repaired range in `bar_gaps` before and after the upsert. Live rows are
    /// never replaced. Returns the number of rows written and whether the
    /// requested range was fully processed.
    ///
    /// The loop follows Binance `/api/v3/klines` pagination: `endTime` is
    /// inclusive, a full page continues at the next window, and a short page
    /// means the upstream has no more rows in the requested range. When the
    /// local page cap is reached the outcome resumes at the first unprocessed
    /// window instead of pretending the whole range completed.
    pub async fn backfill(
        &self,
        store: &HistoryStore,
        symbol: &str,
        interval_ms: u64,
        from_us: u64,
        to_us: u64,
    ) -> io::Result<BackfillOutcome> {
        // Retry a close that failed after a successful upsert on an earlier
        // poll. This runs even for an empty range: the rows are already
        // durable and the high-water mark may have moved past them.
        self.retry_pending_closes(store, symbol).await;
        if to_us <= from_us {
            return Ok(BackfillOutcome {
                written: 0,
                complete: true,
                resume_from_us: to_us,
            });
        }
        let upstream = self.config.symbol_for(symbol);
        let width_us = interval_ms.saturating_mul(1_000);
        let mut cursor_ms = from_us / 1_000;
        let end_ms = to_us / 1_000;
        let mut written = 0;
        let mut complete = false;
        let max_pages = self.config.max_pages_per_poll.max(1);
        for _ in 0..max_pages {
            if cursor_ms > end_ms {
                complete = true;
                break;
            }
            let page = self
                .fetch(&upstream, interval_ms, cursor_ms, end_ms)
                .await?;
            if page.throttled {
                return Ok(BackfillOutcome {
                    written,
                    complete: false,
                    resume_from_us: cursor_ms.saturating_mul(1_000),
                });
            }
            if page.raw_count == 0 {
                complete = true;
                break;
            }
            let Some(last_ts_ms) = page.last_ts_ms else {
                return Err(io::Error::other(
                    "REST klines page has rows but no open time",
                ));
            };
            let lock = self.merge_locks.lock(symbol);
            let _merge = lock.lock().await;
            if !page.rows.is_empty() {
                let first_ts = page.rows.first().map(|row| row.ts_us).unwrap_or(0);
                let last_ts = page.rows.last().map(|row| row.ts_us).unwrap_or(first_ts);
                let existing = store
                    .bars(
                        interval_ms,
                        symbol,
                        first_ts,
                        last_ts.saturating_add(width_us),
                    )
                    .await?;
                let known: HashSet<u64> = existing.iter().map(|row| row.ts_us).collect();
                let missing: Vec<BarRow> = page
                    .rows
                    .into_iter()
                    .filter(|row| !known.contains(&row.ts_us))
                    .collect();
                let mut group: Vec<BarRow> = Vec::new();
                for row in missing {
                    let contiguous = group.last().is_some_and(|previous| {
                        row.ts_us == previous.ts_us.saturating_add(width_us)
                    });
                    if !contiguous && !group.is_empty() {
                        written += self
                            .persist_group(store, symbol, interval_ms, width_us, &group)
                            .await?;
                        group.clear();
                    }
                    group.push(row);
                }
                if !group.is_empty() {
                    written += self
                        .persist_group(store, symbol, interval_ms, width_us, &group)
                        .await?;
                }
            }
            let next_ms = last_ts_ms.saturating_add(interval_ms);
            if next_ms <= cursor_ms {
                return Err(io::Error::other(format!(
                    "REST klines pagination did not advance: last={last_ts_ms} cursor={cursor_ms}"
                )));
            }
            cursor_ms = next_ms;
            if cursor_ms > end_ms {
                complete = true;
                break;
            }
            if page.raw_count < self.config.page_limit {
                // Binance returned fewer rows than requested: the range is
                // exhausted even though the wall-clock end is still ahead.
                complete = true;
                break;
            }
        }
        Ok(BackfillOutcome {
            written,
            complete,
            resume_from_us: if complete {
                to_us
            } else {
                cursor_ms.saturating_mul(1_000)
            },
        })
    }

    async fn persist_group(
        &self,
        store: &HistoryStore,
        symbol: &str,
        interval_ms: u64,
        width_us: u64,
        group: &[BarRow],
    ) -> io::Result<usize> {
        let Some(first) = group.first() else {
            return Ok(0);
        };
        let start = first.ts_us;
        let end = group
            .last()
            .map(|row| row.ts_us.saturating_add(width_us))
            .unwrap_or(start);
        state::append_gap(
            store,
            symbol,
            start,
            end,
            true,
            Some(interval_ms),
            state::GAP_REASON_IMPORT,
            "rest tail",
        )
        .await?;
        if let Err(error) = store
            .upsert_fenced(interval_ms, symbol, group, self.fence)
            .await
        {
            tracing::warn!(%error, %symbol, "REST tail upsert failed; gap left open");
            return Err(error);
        }
        if let Err(error) = state::append_gap(
            store,
            symbol,
            start,
            end,
            false,
            Some(interval_ms),
            state::GAP_REASON_IMPORT,
            "rest tail",
        )
        .await
        {
            // The rows are durable, so this poll is complete; the gap stays
            // open (fail-closed) until the retry succeeds.
            tracing::warn!(
                %error,
                %symbol,
                start_us = start,
                end_us = end,
                "REST tail gap close failed; queued for retry"
            );
            self.queue_close(symbol, interval_ms, start, end);
        }
        Ok(group.len())
    }
}

/// Periodic backfill loop. It starts with one `repair_window` look-back and
/// then advances a per-symbol high-water mark, so a quiet service does not
/// re-fetch an unchanged window on every tick.
#[allow(clippy::too_many_arguments)]
pub fn spawn(
    tail: Arc<RestTail>,
    store: Arc<HistoryStore>,
    config: &HistoryConfig,
    symbols: Vec<SymbolSpec>,
    owns: HashMap<String, Arc<AtomicBool>>,
    stats: Arc<Stats>,
    mut stop: watch::Receiver<bool>,
    task_health: Arc<crate::task::TaskHealth>,
) -> JoinHandle<()> {
    let poll_secs = config.rest_tail_poll_secs.max(5);
    let repair_us = config.repair_window_secs.saturating_mul(1_000_000);
    let seal_lag_us = config.seal_lag_ms.saturating_mul(1_000);
    tokio::spawn(async move {
        let _guard = task_health.guard("history-rest");
        let mut tick = tokio::time::interval(Duration::from_secs(poll_secs));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        tick.tick().await;
        let mut last_end: std::collections::HashMap<(String, u64), u64> =
            std::collections::HashMap::new();
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                result = stop.changed() => {
                    if result.is_err() || *stop.borrow_and_update() {
                        break;
                    }
                    continue;
                }
            }
            for spec in &symbols {
                if !owns
                    .get(&spec.symbol)
                    .is_some_and(|flag| flag.load(Ordering::Acquire))
                {
                    continue;
                }
                let durable = match state::read_state(&store, &spec.symbol).await {
                    Ok(value) => value.unwrap_or_default(),
                    Err(error) => {
                        tracing::warn!(%error, symbol = %spec.symbol, "REST tail state read failed");
                        continue;
                    }
                };
                let to_us = now_ms().saturating_mul(1_000).saturating_sub(seal_lag_us);
                for interval_ms in &tail.config.intervals {
                    let key = (spec.symbol.clone(), *interval_ms);
                    let from_us = last_end
                        .get(&key)
                        .copied()
                        .unwrap_or_else(|| durable.sealed_through_us.saturating_sub(repair_us))
                        .min(to_us);
                    match tail
                        .backfill(&store, &spec.symbol, *interval_ms, from_us, to_us)
                        .await
                    {
                        Ok(outcome) => {
                            if outcome.written > 0 {
                                stats
                                    .history_rest_rows
                                    .fetch_add(outcome.written as u64, Ordering::Relaxed);
                                tracing::info!(
                                    symbol = %spec.symbol,
                                    rows = outcome.written,
                                    interval_ms,
                                    "REST tail filled bars"
                                );
                            }
                            // Advance only over the contiguous processed
                            // prefix. A page-cap stop leaves the next poll at
                            // the first unprocessed Binance window.
                            last_end.insert(key, outcome.resume_from_us);
                        }
                        Err(error) => {
                            tracing::warn!(%error, symbol = %spec.symbol, interval_ms, "REST tail backfill failed");
                        }
                    }
                }
            }
        }
    })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kline(ts_ms: u64, trades: u64) -> Value {
        serde_json::json!([
            ts_ms,
            "1.000000000000000001",
            "1.200000000000000003",
            "0.999999999999999999",
            "1.100000000000000005",
            "0.400000000000000006",
            ts_ms + 999,
            "0.440000000000000008",
            trades,
            "0.200000000000000003",
            "0.220000000000000004",
            "0"
        ])
    }

    #[test]
    fn parse_kline_is_exact_and_skips_empty_windows() {
        let row = RestTail::parse_kline(&kline(1_700_000_000_000, 2)).unwrap();
        assert_eq!(row.ts_us, 1_700_000_000_000_000);
        assert_eq!(decimal::to_sql(row.open), "1.000000000000000001");
        assert_eq!(decimal::to_sql(row.quote_volume), "0.440000000000000008");
        assert_eq!(row.trades, 2);
        assert_eq!(row.source, SOURCE_REST);
        assert!(row.sealed);
        assert!(row.last_log.is_none());
        assert!(RestTail::parse_kline(&kline(1_700_000_000_000, 0)).is_none());
    }

    #[test]
    fn budget_refills_and_bans() {
        let mut budget = Budget::new(4);
        assert!(budget.allow(2));
        assert!(budget.allow(2));
        assert!(!budget.allow(2));
        budget.ban(1);
        assert!(!budget.allow(2));
    }

    #[tokio::test]
    async fn fetch_parses_pages_and_honours_the_query() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let body = serde_json::json!([kline(1_700_000_000_000, 3)]).to_string();
        let handle = tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            use tokio::io::AsyncWriteExt;
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut buffer = [0u8; 8_192];
            let _ = stream.read(&mut buffer).await;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        });
        let tail = RestTail::new(RestTailConfig {
            enabled: true,
            base_url: format!("http://{addr}"),
            symbol: "BTCUSDT".to_string(),
            intervals: vec![SEC_MS],
            poll_secs: 5,
            weight_per_min: 60,
            page_limit: 100,
            max_pages_per_poll: 64,
        })
        .unwrap();
        let page = tail
            .fetch("BTCUSDT", SEC_MS, 1_700_000_000_000, 1_700_000_010_000)
            .await
            .unwrap();
        assert_eq!(page.rows.len(), 1);
        assert_eq!(page.rows[0].trades, 3);
        assert_eq!(page.raw_count, 1);
        assert_eq!(page.last_ts_ms, Some(1_700_000_000_000));
        handle.await.unwrap();
    }

    /// Mock Binance `/api/v3/klines` over a fixed series. It honours
    /// `startTime`, the inclusive `endTime` and the requested `limit`, so page
    /// boundaries exercise the real cursor rule.
    async fn mock_klines_pages(
        first_ms: u64,
        total: usize,
        step_ms: u64,
    ) -> (String, JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    use tokio::io::AsyncReadExt;
                    use tokio::io::AsyncWriteExt;
                    let mut buffer = Vec::new();
                    let mut chunk = [0u8; 8_192];
                    let header_end = loop {
                        let Ok(size) = stream.read(&mut chunk).await else {
                            return;
                        };
                        if size == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..size]);
                        if let Some(position) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                            break position + 4;
                        }
                    };
                    let request = String::from_utf8_lossy(&buffer[..header_end]).to_string();
                    let path = request
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("");
                    let query = path.split_once('?').map(|(_, query)| query).unwrap_or("");
                    let mut start = first_ms;
                    let mut end = first_ms.saturating_add(total as u64 * step_ms);
                    let mut limit = 100usize;
                    for pair in query.split('&') {
                        let Some((name, value)) = pair.split_once('=') else {
                            continue;
                        };
                        match name {
                            "startTime" => start = value.parse().unwrap_or(first_ms),
                            "endTime" => end = value.parse().unwrap_or(end),
                            "limit" => limit = value.parse().unwrap_or(limit),
                            _ => {}
                        }
                    }
                    let from = start.saturating_sub(first_ms) / step_ms;
                    let last = end.saturating_sub(first_ms) / step_ms;
                    let available = (last.saturating_add(1) as usize).min(total);
                    let from = (from as usize).min(available);
                    let to = from.saturating_add(limit).min(available);
                    let rows: Vec<Value> = (from..to)
                        .map(|index| kline(first_ms + index as u64 * step_ms, 1))
                        .collect();
                    let body = serde_json::json!(rows).to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}"), handle)
    }

    async fn mock_http(
        body: String,
        record: Option<Arc<Mutex<Vec<String>>>>,
        fail_first_close: bool,
    ) -> (String, JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let close_failed = Arc::new(AtomicBool::new(false));
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let body = body.clone();
                let record = record.clone();
                let close_failed = close_failed.clone();
                tokio::spawn(async move {
                    use tokio::io::AsyncReadExt;
                    use tokio::io::AsyncWriteExt;
                    let mut buffer = Vec::new();
                    let mut chunk = [0u8; 8_192];
                    let header_end = loop {
                        let Ok(size) = stream.read(&mut chunk).await else {
                            return;
                        };
                        if size == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..size]);
                        if let Some(position) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                            break position + 4;
                        }
                    };
                    let header = String::from_utf8_lossy(&buffer[..header_end]).to_string();
                    let length = header
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            if name.eq_ignore_ascii_case("content-length") {
                                value.trim().parse::<usize>().ok()
                            } else {
                                None
                            }
                        })
                        .unwrap_or(0);
                    while buffer.len() < header_end + length {
                        let Ok(size) = stream.read(&mut chunk).await else {
                            return;
                        };
                        if size == 0 {
                            break;
                        }
                        buffer.extend_from_slice(&chunk[..size]);
                    }
                    let statement = String::from_utf8_lossy(&buffer[header_end..]).to_string();
                    if let Some(record) = record {
                        record.lock().unwrap().push(statement.clone());
                    }
                    let fail_this_close = fail_first_close
                        && statement.contains("bar_gaps")
                        && statement.contains("false")
                        && !close_failed.swap(true, Ordering::SeqCst);
                    let body = if fail_this_close {
                        r#"{"code":9751,"desc":"mock close failure"}"#
                    } else {
                        body.as_str()
                    };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn backfill_fills_missing_rows_and_brackets_gaps() {
        let ts_ms = 1_700_000_000_000;
        let (rest_url, rest_handle) = mock_http(
            serde_json::json!([kline(ts_ms, 1)]).to_string(),
            None,
            false,
        )
        .await;
        let statements = Arc::new(Mutex::new(Vec::new()));
        let (td_url, td_handle) = mock_http(
            r#"{"code":0,"data":[]}"#.to_string(),
            Some(statements.clone()),
            false,
        )
        .await;
        let config = HistoryConfig {
            url: td_url,
            ..HistoryConfig::default()
        };
        let store = HistoryStore::new(&config).unwrap();
        let tail = RestTail::new(RestTailConfig {
            enabled: true,
            base_url: rest_url,
            symbol: "BTCUSDT".to_string(),
            intervals: vec![SEC_MS],
            poll_secs: 5,
            weight_per_min: 60,
            page_limit: 100,
            max_pages_per_poll: 64,
        })
        .unwrap();
        let filled = tail
            .backfill(
                &store,
                "btcusdt",
                SEC_MS,
                ts_ms.saturating_mul(1_000),
                ts_ms.saturating_mul(1_000).saturating_add(1_000_000),
            )
            .await
            .unwrap();
        assert_eq!(filled.written, 1);
        assert!(filled.complete);
        let sql = statements.lock().unwrap().clone();
        assert_eq!(
            sql.iter()
                .filter(|statement| statement.contains("INSERT INTO bar_gaps_btcusdt"))
                .count(),
            2,
            "one open and one closed gap bracket: {sql:?}"
        );
        assert!(
            sql.iter()
                .any(|statement| statement.contains("INSERT INTO bars_1s_btcusdt"))
        );
        rest_handle.abort();
        td_handle.abort();
    }

    #[tokio::test]
    async fn rest_waits_for_the_symbol_merge_lock_before_touching_the_store() {
        let ts_ms = 1_700_000_000_000u64;
        let (rest_url, rest_handle) = mock_http(
            serde_json::json!([kline(ts_ms, 1)]).to_string(),
            None,
            false,
        )
        .await;
        let statements = Arc::new(Mutex::new(Vec::new()));
        let (td_url, td_handle) = mock_http(
            r#"{"code":0,"data":[]}"#.to_string(),
            Some(statements.clone()),
            false,
        )
        .await;
        let store = HistoryStore::new(&HistoryConfig {
            url: td_url,
            ..HistoryConfig::default()
        })
        .unwrap();
        let locks = MergeLocks::default();
        let tail = RestTail::with_context(
            RestTailConfig {
                enabled: true,
                base_url: rest_url,
                symbol: "BTCUSDT".to_string(),
                intervals: vec![SEC_MS],
                poll_secs: 5,
                weight_per_min: 60,
                page_limit: 100,
                max_pages_per_poll: 64,
            },
            locks.clone(),
            0,
        )
        .unwrap();
        let guard = locks.lock("btcusdt").lock_owned().await;
        let from_us = ts_ms.saturating_mul(1_000);
        let to_us = from_us.saturating_add(1_000_000);
        let task_store = store.clone();
        let task = tokio::spawn(async move {
            tail.backfill(&task_store, "btcusdt", SEC_MS, from_us, to_us)
                .await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            statements.lock().unwrap().is_empty(),
            "REST must not read or write the store while the merge lock is held"
        );
        drop(guard);
        let outcome = task.await.unwrap().unwrap();
        assert_eq!(outcome.written, 1);
        assert!(!statements.lock().unwrap().is_empty());
        rest_handle.abort();
        td_handle.abort();
    }

    #[tokio::test]
    async fn page_cap_reports_the_first_unprocessed_window() {
        let first_ms = 1_700_000_000_000u64;
        let total = 6usize;
        let page_limit = 2usize;
        let (rest_url, rest_handle) = mock_klines_pages(first_ms, total, 1_000).await;
        let (td_url, td_handle) =
            mock_http(r#"{"code":0,"data":[]}"#.to_string(), None, false).await;
        let config = HistoryConfig {
            url: td_url,
            ..HistoryConfig::default()
        };
        let store = HistoryStore::new(&config).unwrap();
        let tail = RestTail::new(RestTailConfig {
            enabled: true,
            base_url: rest_url,
            symbol: "BTCUSDT".to_string(),
            intervals: vec![SEC_MS],
            poll_secs: 5,
            weight_per_min: 60,
            page_limit,
            max_pages_per_poll: 2,
        })
        .unwrap();
        let from_us = first_ms.saturating_mul(1_000);
        let to_us = (first_ms + total as u64 * 1_000).saturating_mul(1_000);

        let first = tail
            .backfill(&store, "btcusdt", SEC_MS, from_us, to_us)
            .await
            .unwrap();
        assert_eq!(4, first.written);
        assert!(!first.complete, "page cap must not claim completion");
        assert_eq!(
            (first_ms + 4_000).saturating_mul(1_000),
            first.resume_from_us
        );

        let second = tail
            .backfill(&store, "btcusdt", SEC_MS, first.resume_from_us, to_us)
            .await
            .unwrap();
        assert_eq!(2, second.written);
        assert!(second.complete);
        assert_eq!(to_us, second.resume_from_us);
        rest_handle.abort();
        td_handle.abort();
    }

    #[tokio::test]
    async fn failed_gap_close_is_retried_on_the_next_poll() {
        let ts_ms = 1_700_000_000_000;
        let (rest_url, rest_handle) = mock_http(
            serde_json::json!([kline(ts_ms, 1)]).to_string(),
            None,
            false,
        )
        .await;
        let statements = Arc::new(Mutex::new(Vec::new()));
        let (td_url, td_handle) = mock_http(
            r#"{"code":0,"data":[]}"#.to_string(),
            Some(statements.clone()),
            true,
        )
        .await;
        let config = HistoryConfig {
            url: td_url,
            ..HistoryConfig::default()
        };
        let store = HistoryStore::new(&config).unwrap();
        let tail = RestTail::new(RestTailConfig {
            enabled: true,
            base_url: rest_url,
            symbol: "BTCUSDT".to_string(),
            intervals: vec![SEC_MS],
            poll_secs: 5,
            weight_per_min: 60,
            page_limit: 100,
            max_pages_per_poll: 64,
        })
        .unwrap();
        let from_us = ts_ms.saturating_mul(1_000);
        let to_us = from_us.saturating_add(1_000_000);
        // The rows are durable, so the poll reports the write even though the
        // closing bracket failed; the range is queued instead of failing the
        // whole poll.
        let filled = tail
            .backfill(&store, "btcusdt", SEC_MS, from_us, to_us)
            .await
            .unwrap();
        assert_eq!(filled.written, 1);
        assert!(filled.complete);
        assert_eq!(tail.pending_closes.lock().unwrap().len(), 1);
        let sql = statements.lock().unwrap().clone();
        assert_eq!(
            sql.iter()
                .filter(|statement| statement.contains("INSERT INTO bar_gaps_btcusdt"))
                .count(),
            2,
            "open bracket plus one failed close: {sql:?}"
        );

        // An empty poll still retries the close, because the high-water mark
        // has already advanced past the repaired range.
        tail.backfill(&store, "btcusdt", SEC_MS, from_us, from_us)
            .await
            .unwrap();
        assert!(tail.pending_closes.lock().unwrap().is_empty());
        let sql = statements.lock().unwrap().clone();
        let gaps: Vec<&String> = sql
            .iter()
            .filter(|statement| statement.contains("INSERT INTO bar_gaps_btcusdt"))
            .collect();
        assert_eq!(gaps.len(), 3, "retried close: {sql:?}");
        assert!(
            gaps.last()
                .is_some_and(|statement| statement.contains("false")),
            "retry must close the range: {sql:?}"
        );
        rest_handle.abort();
        td_handle.abort();
    }
}
