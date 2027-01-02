//! TDengine-backed historical bars (`docs/HISTORICAL_BARS.md`).
//!
//! The existing feed still owns depth/BBO/live fan-out. This tier taps its
//! `Trade` bodies, builds sparse traded `1s` rows plus a materialized `1m`
//! rollup, upserts them into TDengine as exact `DECIMAL(38,18)` text, and
//! serves `GET /klines` plus WebSocket subscribe-time replay from those rows.
//! Nothing here touches the engine's replicated state.

pub mod builder;
pub mod catalog;
pub mod decimal;
pub mod lease;
pub mod mark;
pub mod query;
pub mod repair;
pub mod rest;
pub mod runtime;
pub mod spool;
pub mod state;
pub mod tdengine;

pub use catalog::HistoryCatalog;
pub use decimal::BarRowValidationError;
pub use runtime::HistoryControl;
pub use runtime::HistoryRuntime;
pub use runtime::HistoryStatus;
pub use runtime::HistorySymbolStatus;

use matchengine_raft::order_book::Fixed;

/// Which public perp price series a history query reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PriceKind {
    Index,
    Mark,
}

impl PriceKind {
    /// TDengine column in the `price_ticks` super table.
    pub fn column(self) -> &'static str {
        match self {
            Self::Index => "idx",
            Self::Mark => "mark",
        }
    }

    /// Public series label used in diagnostics.
    pub fn label(self) -> &'static str {
        match self {
            Self::Index => "index",
            Self::Mark => "mark",
        }
    }
}

/// One aggregated mark/index window (the tick table is the system of record).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PriceBar {
    pub ts_us: u64,
    pub open: Fixed,
    pub high: Fixed,
    pub low: Fixed,
    pub close: Fixed,
    pub ticks: u64,
}

/// One healthy public mark/index observation for durable price history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkObservation {
    pub symbol: String,
    pub mark: Fixed,
    pub index: Fixed,
    pub ts_ms: u64,
}

/// Runs one TDengine read query under the process-wide history-query bound.
///
/// The read handlers pipeline independent probes; holding one slot per SQL
/// call keeps the configured admission limit on queries, not just on requests.
pub(crate) async fn with_query_slot<T>(
    slots: &std::sync::Arc<tokio::sync::Semaphore>,
    future: impl std::future::Future<Output = std::io::Result<T>>,
) -> std::io::Result<T> {
    let _permit = slots
        .acquire()
        .await
        .map_err(|_| std::io::Error::other("history query admission closed"))?;
    future.await
}

/// Per-symbol serialization for the live writer and the REST tail.
///
/// Both paths read "which windows already exist" and then upsert missing rows.
/// Holding this lock across that read/modify/write sequence prevents REST from
/// overwriting a live row that arrived between its existence check and its
/// insert. Keys are local symbols; the map is shared by one process only.
#[derive(Clone, Default)]
pub struct MergeLocks {
    inner: std::sync::Arc<
        std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>,
    >,
}

impl MergeLocks {
    pub fn lock(&self, symbol: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
        self.inner
            .lock()
            .expect("merge lock map")
            .entry(symbol.to_string())
            .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Drops a retired symbol's serialization entry. A concurrent holder keeps
    /// its `Arc` until the in-flight query finishes; subsequent readers create
    /// a fresh lock only if the symbol is ever queried again.
    pub fn release(&self, symbol: &str) {
        self.inner.lock().expect("merge lock map").remove(symbol);
    }
}

/// Interval labels are in milliseconds, matching the Binance wire contract.
pub const SEC_MS: u64 = 1_000;
pub const MIN_MS: u64 = 60 * SEC_MS;
pub const FIVE_MIN_MS: u64 = 5 * MIN_MS;
/// Window math and TDengine timestamps are in microseconds.
pub const SEC_US: u64 = 1_000_000;
pub const MIN_US: u64 = 60 * SEC_US;

/// Materialized interval label used by `bar_gaps` and `bar_revisions`.
pub fn interval_label(interval_ms: u64) -> Option<&'static str> {
    match interval_ms {
        SEC_MS => Some("1s"),
        MIN_MS => Some("1m"),
        FIVE_MIN_MS => Some("5m"),
        _ => None,
    }
}

/// Parses a materialized interval label; unknown labels are rejected.
pub fn interval_from_label(label: &str) -> Option<u64> {
    match label {
        "1s" => Some(SEC_MS),
        "1m" => Some(MIN_MS),
        "5m" => Some(FIVE_MIN_MS),
        _ => None,
    }
}

/// One stored bar row. Timestamps are microseconds of the window open; the
/// engine's taker stamp supplies every event time.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BarRow {
    pub ts_us: u64,
    pub open: Fixed,
    pub high: Fixed,
    pub low: Fixed,
    pub close: Fixed,
    pub volume: Fixed,
    pub quote_volume: Fixed,
    pub taker_base: Fixed,
    pub taker_quote: Fixed,
    pub trades: u64,
    pub last_ts_us: Option<u64>,
    pub first_log: Option<u64>,
    pub first_ord: Option<u32>,
    pub last_log: Option<u64>,
    pub last_ord: Option<u32>,
    pub rev: i32,
    pub source: i8,
    pub sealed: bool,
    /// Engine `market_seq` of the last message that changed the bar.
    pub seq: u64,
}

impl BarRow {
    pub fn new(ts_us: u64) -> Self {
        Self {
            ts_us,
            open: Fixed::ZERO,
            high: Fixed::ZERO,
            low: Fixed::ZERO,
            close: Fixed::ZERO,
            volume: Fixed::ZERO,
            quote_volume: Fixed::ZERO,
            taker_base: Fixed::ZERO,
            taker_quote: Fixed::ZERO,
            trades: 0,
            last_ts_us: None,
            first_log: None,
            first_ord: None,
            last_log: None,
            last_ord: None,
            rev: 0,
            source: 0,
            sealed: false,
            seq: 0,
        }
    }

    /// Folds one fill into this window. `taker_buy` selects the taker-side volumes.
    pub fn apply_trade(&mut self, trade: &HistoryTrade) {
        if self.trades == 0 {
            self.open = trade.price;
            self.high = trade.price;
            self.low = trade.price;
        } else {
            self.high = self.high.max(trade.price);
            self.low = self.low.min(trade.price);
        }
        self.close = trade.price;
        self.volume = self.volume.saturating_add(trade.volume);
        self.quote_volume = self.quote_volume.saturating_add(trade.quote_volume);
        if trade.taker_buy {
            self.taker_base = self.taker_base.saturating_add(trade.volume);
            self.taker_quote = self.taker_quote.saturating_add(trade.quote_volume);
        }
        self.trades += 1;
        let ts_us = trade.ts_ms.saturating_mul(1_000);
        self.last_ts_us = Some(ts_us);
        if self.first_log.is_none() {
            self.first_log = Some(trade.log_index);
            self.first_ord = Some(trade.ordinal);
        }
        self.last_log = Some(trade.log_index);
        self.last_ord = Some(trade.ordinal);
        self.seq = trade.market_seq;
    }
}

/// A typed tap from `Feed::apply` — no JSON round-trip and no wall clock.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct HistoryTrade {
    pub symbol: String,
    pub symbol_id: u64,
    pub ts_ms: u64,
    pub price: Fixed,
    pub volume: Fixed,
    pub quote_volume: Fixed,
    pub taker_buy: bool,
    pub log_index: u64,
    pub ordinal: u32,
    /// Envelope `market_seq`: `TradeRecord` itself does not carry it.
    pub market_seq: u64,
}

#[derive(Clone, Debug)]
pub enum HistoryEvent {
    Trade(HistoryTrade),
    /// Already present in the durable spool; ingest without appending it again.
    Replay(HistoryTrade),
    /// Replicated event time from a deterministic feed frame. Idle heartbeats
    /// and reset snapshots are deliberately never sent as watermarks.
    Watermark {
        symbol: String,
        ts_ms: u64,
    },
    /// A source loss/gap means later event timestamps cannot prove that every
    /// prior fill reached the writer. Finality stays held until restart replay.
    Incomplete {
        symbol: String,
    },
}

/// Intervals materialized by the writer. `5m` is the optional intermediate
/// series that lets `30m` (and larger multiples) roll up from 5-minute rows
/// instead of scanning every minute.
pub fn is_materialized(interval_ms: u64) -> bool {
    interval_ms == SEC_MS || interval_ms == MIN_MS || interval_ms == FIVE_MIN_MS
}

/// Preferred source interval for a read-time rollup.
///
/// A target that is a whole number of 5-minute windows uses `bars_5m` when
/// that table has data; otherwise it falls back to `bars_1m`. This keeps old
/// deployments (1s/1m only) working while new ones get the cheaper rollup.
pub fn rollup_source_interval(interval_ms: u64) -> u64 {
    if interval_ms >= FIVE_MIN_MS && interval_ms.is_multiple_of(FIVE_MIN_MS) {
        FIVE_MIN_MS
    } else {
        MIN_MS
    }
}

#[cfg(test)]
mod tests {
    use super::MergeLocks;
    use super::with_query_slot;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    use tokio::sync::Semaphore;

    #[test]
    fn merge_locks_are_shared_per_symbol() {
        let locks = MergeLocks::default();
        let first = locks.lock("btc-usdt");
        let same = locks.lock("btc-usdt");
        let other = locks.lock("eur-usd");
        assert!(std::sync::Arc::ptr_eq(&first, &same));
        assert!(!std::sync::Arc::ptr_eq(&first, &other));
        locks.release("eur-usd");
        let reacquired = locks.lock("eur-usd");
        assert!(!std::sync::Arc::ptr_eq(&other, &reacquired));
    }

    #[tokio::test]
    async fn query_slots_bound_pipelined_queries() {
        let slots = Arc::new(Semaphore::new(1));
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::new();
        for _ in 0..4 {
            let slots = slots.clone();
            let active = active.clone();
            let peak = peak.clone();
            tasks.push(async move {
                with_query_slot(&slots, async {
                    let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    active.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                })
                .await
            });
        }
        let results = futures_util::future::join_all(tasks).await;
        assert!(results.into_iter().all(|result| result.is_ok()));
        assert_eq!(1, peak.load(Ordering::SeqCst));
    }
}
