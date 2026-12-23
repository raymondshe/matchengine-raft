//! Fixed-bucket latency histograms shared by the engine and service edges.
//!
//! The histograms are lock-free and allocation-free on the record path. Each
//! hop uses fixed buckets: an exact zero bucket, exact 1..7 ns buckets and
//! eight sub-buckets per power of two from 8 ns through `u64::MAX` (496
//! buckets total), so recording one observation costs a handful of relaxed
//! atomic operations and never blocks the caller. Snapshots are computed only
//! for diagnostics and benchmark polling. Quantiles are reported as the
//! inclusive upper bound of the containing bucket.
//!
//! Clocks are callers' monotonic `std::time::Instant` values. These histograms
//! measure server-internal hop durations; they do not compare clocks across
//! processes or hosts.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde::Deserialize;
use serde::Serialize;

/// Number of occupied buckets: zero, exact 1..7 ns, and eight sub-buckets for
/// each binary magnitude from 8 ns (`1 << 3`) through 64-bit durations.
pub const BUCKET_COUNT: usize = 1 + 7 + (64 - 3) * 8;

/// Server-internal hops recorded by the latency study.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Hop {
    /// HTTP `/write`/`/write_batch` handler entry until the Raft proposal starts.
    HttpEdge,
    /// HTTP response construction/serialization after the Raft write returns.
    HttpEgress,
    /// Full HTTP `/write`/`/write_batch` handler time (excludes request JSON extractor).
    HttpTotal,
    /// gRPC application `Write` decode through admission/stamp before Raft.
    GrpcEdge,
    /// gRPC application `Write` response postcard encoding.
    GrpcEgress,
    /// Full gRPC application `Write` handler time (excludes HTTP/2 framing and proto envelope).
    GrpcTotal,
    /// OpenRaft `client_write` wait, including replication, WAL, apply and response wait.
    RaftClientWrite,
    /// Raft unary `AppendEntries` gRPC handler (decode, OpenRaft append, encode).
    RaftAppendRpc,
    /// Durable WAL append batch (encode, write and optional fsync).
    WalAppend,
    /// Time spent inside a WAL `sync_data` call.
    WalFsync,
    /// State-machine apply for one Raft entry (lock, matching, response and event/tap enqueue).
    SmApply,
    /// `MarketDataTap::publish` enqueue attempt.
    MarketDataTap,
    /// Market-data processor ingest of one tapped frame.
    MarketDataProcess,
    /// Market-data sink publish/encode (for example JSONL, NATS or Aeron).
    MarketDataPublish,
    /// BFF order placement (`DemoApp::place`/`place_batch`) through backend submission.
    BffTotal,
    /// BFF client-side engine gRPC `Write` call attempt.
    BffEngineWrite,
    /// BFF spot-ledger command RPC (reserve, bind, amend, cancel, reject).
    BffLedger,
    /// BFF ledger-only wait for the dispatcher/outbox to resolve a mutation.
    BffOutboxWait,
}

impl Hop {
    /// All hops in stable output order.
    pub const ALL: [Self; 18] = [
        Self::HttpEdge,
        Self::HttpEgress,
        Self::HttpTotal,
        Self::GrpcEdge,
        Self::GrpcEgress,
        Self::GrpcTotal,
        Self::RaftClientWrite,
        Self::RaftAppendRpc,
        Self::WalAppend,
        Self::WalFsync,
        Self::SmApply,
        Self::MarketDataTap,
        Self::MarketDataProcess,
        Self::MarketDataPublish,
        Self::BffTotal,
        Self::BffEngineWrite,
        Self::BffLedger,
        Self::BffOutboxWait,
    ];

    /// Stable JSON/Prometheus-friendly name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HttpEdge => "http_edge",
            Self::HttpEgress => "http_egress",
            Self::HttpTotal => "http_total",
            Self::GrpcEdge => "grpc_edge",
            Self::GrpcEgress => "grpc_egress",
            Self::GrpcTotal => "grpc_total",
            Self::RaftClientWrite => "raft_client_write",
            Self::RaftAppendRpc => "raft_append_rpc",
            Self::WalAppend => "wal_append",
            Self::WalFsync => "wal_fsync",
            Self::SmApply => "sm_apply",
            Self::MarketDataTap => "market_data_tap",
            Self::MarketDataProcess => "market_data_process",
            Self::MarketDataPublish => "market_data_publish",
            Self::BffTotal => "bff_total",
            Self::BffEngineWrite => "bff_engine_write",
            Self::BffLedger => "bff_ledger",
            Self::BffOutboxWait => "bff_outbox_wait",
        }
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// Compact summary for one hop, included in `/metrics`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct HopSummary {
    pub count: u64,
    pub sum_ns: u64,
    pub max_ns: u64,
    pub mean_ns: u64,
    pub p50_ns: u64,
    pub p90_ns: u64,
    pub p99_ns: u64,
    pub p999_ns: u64,
}

/// Compact summaries for all hops.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct LatencySummary {
    pub hops: BTreeMap<String, HopSummary>,
}

/// Full snapshot for one hop, including bucket counts for interval deltas.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct HopSnapshot {
    pub count: u64,
    pub sum_ns: u64,
    pub max_ns: u64,
    pub buckets: Vec<u64>,
}

/// Full latency histogram snapshot served by `GET /latency/status`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct LatencySnapshot {
    pub bucket_count: usize,
    pub hops: BTreeMap<String, HopSnapshot>,
}

#[derive(Debug)]
struct HopHistogram {
    count: AtomicU64,
    sum_ns: AtomicU64,
    max_ns: AtomicU64,
    buckets: Box<[AtomicU64]>,
}

impl Default for HopHistogram {
    fn default() -> Self {
        let buckets: Vec<AtomicU64> = (0..BUCKET_COUNT).map(|_| AtomicU64::new(0)).collect();
        Self {
            count: AtomicU64::new(0),
            sum_ns: AtomicU64::new(0),
            max_ns: AtomicU64::new(0),
            buckets: buckets.into_boxed_slice(),
        }
    }
}

impl HopHistogram {
    fn record_ns(&self, ns: u64) {
        self.count.fetch_add(1, Ordering::Relaxed);
        self.sum_ns.fetch_add(ns, Ordering::Relaxed);
        self.max_ns.fetch_max(ns, Ordering::Relaxed);
        let bucket = bucket_index(ns);
        self.buckets[bucket].fetch_add(1, Ordering::Relaxed);
    }

    fn snapshot(&self) -> HopSnapshot {
        HopSnapshot {
            count: self.count.load(Ordering::Relaxed),
            sum_ns: self.sum_ns.load(Ordering::Relaxed),
            max_ns: self.max_ns.load(Ordering::Relaxed),
            buckets: self
                .buckets
                .iter()
                .map(|bucket| bucket.load(Ordering::Relaxed))
                .collect(),
        }
    }

    fn summary(&self) -> HopSummary {
        let count = self.count.load(Ordering::Relaxed);
        let sum_ns = self.sum_ns.load(Ordering::Relaxed);
        let buckets: Vec<u64> = self
            .buckets
            .iter()
            .map(|bucket| bucket.load(Ordering::Relaxed))
            .collect();
        let quantile = |p: f64| quantile_from_buckets(&buckets, count, p);
        HopSummary {
            count,
            sum_ns,
            max_ns: self.max_ns.load(Ordering::Relaxed),
            mean_ns: sum_ns.checked_div(count).unwrap_or(0),
            p50_ns: quantile(0.50),
            p90_ns: quantile(0.90),
            p99_ns: quantile(0.99),
            p999_ns: quantile(0.999),
        }
    }
}

/// Per-node latency histogram set.
pub struct LatencyMetrics {
    hops: Box<[HopHistogram]>,
}

impl Default for LatencyMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for LatencyMetrics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LatencyMetrics").finish_non_exhaustive()
    }
}

impl LatencyMetrics {
    /// Creates a new zeroed histogram set.
    pub fn new() -> Self {
        let hops: Vec<HopHistogram> = (0..Hop::ALL.len())
            .map(|_| HopHistogram::default())
            .collect();
        Self {
            hops: hops.into_boxed_slice(),
        }
    }

    /// Creates a new shared histogram set.
    pub fn shared() -> Arc<Self> {
        Arc::new(Self::new())
    }

    /// Records one observation for `hop`.
    pub fn record(&self, hop: Hop, elapsed: Duration) {
        let ns = elapsed.as_nanos().min(u128::from(u64::MAX)) as u64;
        self.hops[hop.index()].record_ns(ns);
    }

    /// Records a raw nanosecond duration.
    pub fn record_ns(&self, hop: Hop, ns: u64) {
        self.hops[hop.index()].record_ns(ns);
    }

    /// Compact quantile summaries for `/metrics`.
    pub fn summary(&self) -> LatencySummary {
        let mut hops = BTreeMap::new();
        for hop in Hop::ALL {
            hops.insert(hop.as_str().to_string(), self.hops[hop.index()].summary());
        }
        LatencySummary { hops }
    }

    /// Full bucket snapshot for `/latency/status` and interval diffs.
    pub fn snapshot(&self) -> LatencySnapshot {
        let mut hops = BTreeMap::new();
        for hop in Hop::ALL {
            hops.insert(hop.as_str().to_string(), self.hops[hop.index()].snapshot());
        }
        LatencySnapshot {
            bucket_count: BUCKET_COUNT,
            hops,
        }
    }
}

/// Bucket index for a nanosecond duration. Bucket 0 is zero, buckets 1..=7
/// are exact nanoseconds 1..=7, and later buckets split each binary magnitude
/// into eight equal-width steps monotonically.
pub fn bucket_index(ns: u64) -> usize {
    if ns < 8 {
        return ns as usize;
    }
    let bit = 63 - ns.leading_zeros();
    let shift = bit - 3;
    let sub = ((ns >> shift) & 7) as usize;
    8 + ((bit - 3) as usize) * 8 + sub
}

/// Inclusive upper bound in nanoseconds represented by one bucket.
pub fn bucket_upper_ns(index: usize) -> u64 {
    if index < 8 {
        return index as u64;
    }
    let raw = (index - 8).min(BUCKET_COUNT - 9);
    let bit = 3 + (raw / 8) as u32;
    let sub = (raw % 8) as u64;
    if bit >= 63 {
        return u64::MAX;
    }
    let base = 1u64 << bit;
    base + ((sub + 1) << (bit - 3)) - 1
}

fn quantile_from_buckets(buckets: &[u64], count: u64, percentile: f64) -> u64 {
    if count == 0 {
        return 0;
    }
    let threshold = ((count as f64) * percentile).ceil().max(1.0) as u64;
    let mut cumulative = 0u64;
    for (index, &bucket) in buckets.iter().enumerate() {
        cumulative = cumulative.saturating_add(bucket);
        if cumulative >= threshold {
            return bucket_upper_ns(index);
        }
    }
    u64::MAX
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_are_monotonic_and_cover_durations() {
        assert_eq!(0, bucket_index(0));
        let mut last = 0;
        for ns in [
            1u64,
            2,
            7,
            8,
            9,
            15,
            16,
            100,
            1_000,
            10_000,
            1_000_000,
            1_000_000_000,
            10_000_000_000,
        ] {
            let bucket = bucket_index(ns);
            assert!(bucket >= last, "ns={ns} bucket={bucket} last={last}");
            assert!(bucket_upper_ns(bucket) >= ns, "upper({bucket}) < {ns}");
            last = bucket;
        }
        assert!(bucket_index(u64::MAX) < BUCKET_COUNT);
    }

    #[test]
    fn records_count_sum_max_and_quantiles() {
        let metrics = LatencyMetrics::new();
        for ns in 1_000u64..=10_000 {
            metrics.record(Hop::SmApply, Duration::from_nanos(ns));
        }
        let summary = metrics.summary();
        let apply = summary.hops.get("sm_apply").expect("sm_apply summary");
        assert_eq!(9_001, apply.count);
        assert_eq!((1_000..=10_000).sum::<u64>(), apply.sum_ns);
        assert_eq!(10_000, apply.max_ns);
        assert!(apply.p50_ns >= 5_000 && apply.p50_ns <= 6_000);
        assert!(apply.p99_ns >= 9_500 && apply.p99_ns <= 11_000);
        assert!(apply.p999_ns >= apply.p99_ns);
        assert!(summary.hops["wal_append"].count == 0);

        let snapshot = metrics.snapshot();
        let hop = snapshot.hops.get("sm_apply").expect("snapshot");
        assert_eq!(BUCKET_COUNT, hop.buckets.len());
        assert_eq!(9_001, hop.count);
        assert_eq!(
            9_001,
            hop.buckets.iter().sum::<u64>(),
            "every sample lands in one bucket"
        );
    }
}
