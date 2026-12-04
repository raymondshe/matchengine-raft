//! Short-lived catalog snapshots shared by the history read handlers.
//!
//! `/klines` and `/bars` repeatedly ask the same metadata questions: the
//! database retention window and the newest bar per `(symbol, interval)` for
//! rollup-source selection. TDengine remains the system of record, but these
//! source/retention probes change slowly and can be reused briefly. Default
//! range `last_ts` is intentionally *not* cached: it anchors the returned page
//! and must see a bar written after the probe. A per-key lock coalesces
//! concurrent newest-bar misses so a burst of readers issues one query instead
//! of one per request; the retention cache lock is held across a cold probe for
//! the same reason.

use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

use super::BarRow;
use super::tdengine::HistoryStore;
use super::tdengine::VerifiedRetention;

/// Newest-bar probes drive live source selection, so keep the reuse window
/// short. This cache is not used for default-range `last_ts`; that path must
/// see a bar written after the snapshot.
const LATEST_TTL: Duration = Duration::from_millis(500);
/// Empty results are reused only long enough to coalesce a burst. Caching a
/// miss for the full newest-bar TTL would hide a symbol's first bar.
const EMPTY_LATEST_TTL: Duration = Duration::from_millis(50);
/// The database KEEP setting only changes on an operator migration.
const RETENTION_TTL: Duration = Duration::from_secs(60);

type LatestKey = (String, u64);
type LatestCache = Mutex<HashMap<LatestKey, (Instant, Option<BarRow>)>>;
type LatestLocks = Mutex<HashMap<LatestKey, Arc<tokio::sync::Mutex<()>>>>;

pub struct HistoryCatalog {
    store: Arc<HistoryStore>,
    /// Process-wide admission shared with the direct read queries. Every
    /// catalog SQL call holds one slot, so pipelining cannot exceed the
    /// configured history query bound.
    slots: Arc<tokio::sync::Semaphore>,
    latest_ttl: Duration,
    empty_latest_ttl: Duration,
    retention_ttl: Duration,
    latest: LatestCache,
    latest_locks: LatestLocks,
    retention: tokio::sync::Mutex<Option<(Instant, VerifiedRetention)>>,
}

impl HistoryCatalog {
    pub fn new(store: Arc<HistoryStore>, slots: Arc<tokio::sync::Semaphore>) -> Self {
        Self::with_ttl(store, slots, LATEST_TTL, RETENTION_TTL)
    }

    pub fn with_ttl(
        store: Arc<HistoryStore>,
        slots: Arc<tokio::sync::Semaphore>,
        latest_ttl: Duration,
        retention_ttl: Duration,
    ) -> Self {
        Self {
            store,
            slots,
            latest_ttl,
            empty_latest_ttl: if latest_ttl.is_zero() {
                Duration::ZERO
            } else {
                EMPTY_LATEST_TTL.min(latest_ttl)
            },
            retention_ttl,
            latest: Mutex::new(HashMap::new()),
            latest_locks: Mutex::new(HashMap::new()),
            retention: tokio::sync::Mutex::new(None),
        }
    }

    /// Newest stored row for one materialized interval, reused for a short
    /// window. This is the rollup-source probe; default-range `last_ts` uses a
    /// fresh point lookup instead.
    pub async fn latest_bar(&self, interval_ms: u64, symbol: &str) -> io::Result<Option<BarRow>> {
        if self.latest_ttl.is_zero() {
            return self.store.latest_bar(interval_ms, symbol).await;
        }
        let key = (symbol.to_string(), interval_ms);
        if let Some(value) = self.cached_latest(&key) {
            return Ok(value);
        }
        // Coalesce concurrent misses for the same key. Different symbols or
        // intervals keep independent queries.
        let lock = {
            let mut locks = self.latest_locks.lock().expect("catalog lock map");
            locks
                .entry(key.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let _guard = lock.lock().await;
        if let Some(value) = self.cached_latest(&key) {
            return Ok(value);
        }
        let value =
            super::with_query_slot(&self.slots, self.store.latest_bar(interval_ms, symbol)).await?;
        self.latest
            .lock()
            .expect("catalog latest")
            .insert(key, (Instant::now(), value.clone()));
        Ok(value)
    }

    fn cached_latest(&self, key: &(String, u64)) -> Option<Option<BarRow>> {
        let cache = self.latest.lock().expect("catalog latest");
        let (at, value) = cache.get(key)?;
        let ttl = if value.is_some() {
            self.latest_ttl
        } else {
            self.empty_latest_ttl
        };
        (at.elapsed() < ttl).then(|| value.clone())
    }

    /// Open time of the newest stored bar.
    ///
    /// This is deliberately a fresh point lookup, not a read of the cached
    /// newest row: default-range requests anchor on it, and a bar written after
    /// the source-probe snapshot must not disappear from the next page.
    pub async fn last_ts(&self, interval_ms: u64, symbol: &str) -> io::Result<Option<u64>> {
        super::with_query_slot(&self.slots, self.store.last_ts(interval_ms, symbol)).await
    }

    /// Verified database retention (`KEEP`). Errors are propagated, never
    /// cached: an unverifiable retention window must fail closed. The cache
    /// lock is held across a cold probe so concurrent readers share one
    /// metadata query instead of issuing one each.
    pub async fn retention(&self) -> io::Result<VerifiedRetention> {
        if self.retention_ttl.is_zero() {
            return self.store.verified_retention().await;
        }
        let mut cache = self.retention.lock().await;
        if let Some((at, value)) = cache.as_ref()
            && at.elapsed() < self.retention_ttl
        {
            return Ok(*value);
        }
        let value = super::with_query_slot(&self.slots, self.store.verified_retention()).await?;
        *cache = Some((Instant::now(), value));
        Ok(value)
    }
}
