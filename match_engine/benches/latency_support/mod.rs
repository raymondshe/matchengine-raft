#![allow(dead_code)]

//! Shared tail-statistics and per-hop histogram helpers for the latency study.
//!
//! All request timings use `std::time::Instant` in-process. The engine
//! histograms live behind `/latency/status` as cumulative fixed-bucket counts;
//! subtracting two snapshots recovers per-window bucket counts without
//! resetting the node. Quantiles and interval maxima are reported as the
//! inclusive upper bound of the containing bucket, which is a conservative
//! estimate (see `shared/service/src/latency.rs`).

use std::collections::BTreeMap;
use std::time::Duration;

use matchengine_service::HopSnapshot;
use matchengine_service::LatencySnapshot;
use matchengine_service::bucket_upper_ns;

#[derive(Clone, Copy, Debug, Default)]
pub struct Quantiles {
    pub count: usize,
    pub p50: Duration,
    pub p90: Duration,
    pub p99: Duration,
    pub p999: Duration,
    pub max: Duration,
}

pub fn percentile(sorted: &[Duration], percentile: f64) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    let index = ((sorted.len() - 1) as f64 * percentile).round() as usize;
    sorted[index]
}

/// Sorts `samples` in place and returns P50/P90/P99/P99.9/max.
pub fn quantiles(samples: &mut [Duration]) -> Quantiles {
    if samples.is_empty() {
        return Quantiles::default();
    }
    samples.sort_unstable();
    Quantiles {
        count: samples.len(),
        p50: percentile(samples, 0.50),
        p90: percentile(samples, 0.90),
        p99: percentile(samples, 0.99),
        p999: percentile(samples, 0.999),
        max: *samples.last().expect("non-empty checked above"),
    }
}

#[derive(Clone, Copy, Debug)]
pub enum LoadOutcome {
    Accepted(Duration),
    Rejected,
    Failed,
}

#[derive(Clone, Copy, Debug)]
pub struct LoadSample {
    /// Completion-second index relative to the load start.
    pub bucket: u64,
    pub outcome: LoadOutcome,
}

#[derive(Clone, Debug)]
pub struct BucketStat {
    pub second: u64,
    pub accepted: usize,
    pub rejected: usize,
    pub failed: usize,
    pub latency: Quantiles,
}

pub fn format_duration(duration: Duration) -> String {
    let ns = duration.as_nanos();
    if ns < 10_000 {
        format!("{ns}ns")
    } else if ns < 10_000_000 {
        format!("{:.1}us", duration.as_secs_f64() * 1e6)
    } else {
        format!("{:.2}ms", duration.as_secs_f64() * 1e3)
    }
}

pub fn format_ns(ns: u64) -> String {
    format_duration(Duration::from_nanos(ns))
}

fn print_quantiles(q: &Quantiles) -> String {
    format!(
        "p50/p90/p99/p99.9/max {} / {} / {} / {} / {}",
        format_duration(q.p50),
        format_duration(q.p90),
        format_duration(q.p99),
        format_duration(q.p999),
        format_duration(q.max)
    )
}

/// Groups completion-second samples into 1-second load buckets.
pub fn bucket_table(samples: &[LoadSample]) -> Vec<BucketStat> {
    let mut by_second: BTreeMap<u64, (Vec<Duration>, usize, usize)> = BTreeMap::new();
    for sample in samples {
        let entry = by_second.entry(sample.bucket).or_default();
        match sample.outcome {
            LoadOutcome::Accepted(latency) => entry.0.push(latency),
            LoadOutcome::Rejected => entry.1 += 1,
            LoadOutcome::Failed => entry.2 += 1,
        }
    }
    by_second
        .into_iter()
        .map(|(second, (mut latencies, rejected, failed))| BucketStat {
            second,
            accepted: latencies.len(),
            rejected,
            failed,
            latency: quantiles(&mut latencies),
        })
        .collect()
}

pub fn print_bucket_table(table: &[BucketStat]) {
    println!("  1-second load buckets (completion second; latency p50 / p90 / p99 / p99.9 / max):");
    println!(
        "  {:>6}  {:>8}  {:>8}  {:>6}  {:>10}  {:>10}  {:>10}  {:>10}  {:>10}",
        "second", "accepted", "rejected", "failed", "p50", "p90", "p99", "p99.9", "max"
    );
    for bucket in table {
        println!(
            "  {:>6}  {:>8}  {:>8}  {:>6}  {:>10}  {:>10}  {:>10}  {:>10}  {:>10}",
            bucket.second,
            bucket.accepted,
            bucket.rejected,
            bucket.failed,
            format_duration(bucket.latency.p50),
            format_duration(bucket.latency.p90),
            format_duration(bucket.latency.p99),
            format_duration(bucket.latency.p999),
            format_duration(bucket.latency.max)
        );
    }
}

/// Picks the worst second by P99 among buckets with at least `min_accepted`
/// completed requests; falls back to the largest accepted bucket.
pub fn worst_bucket(table: &[BucketStat], min_accepted: usize) -> Option<&BucketStat> {
    let mut candidates: Vec<&BucketStat> = table
        .iter()
        .filter(|bucket| bucket.accepted >= min_accepted)
        .collect();
    if candidates.is_empty() {
        candidates = table.iter().filter(|bucket| bucket.accepted > 0).collect();
    }
    candidates
        .into_iter()
        .max_by(|left, right| left.latency.p99.cmp(&right.latency.p99))
}

pub fn print_worst_bucket(label: &str, table: &[BucketStat], min_accepted: usize) {
    if let Some(bucket) = worst_bucket(table, min_accepted) {
        println!(
            "  {label}: second {} accepted={} rejected={} failed={} {}",
            bucket.second,
            bucket.accepted,
            bucket.rejected,
            bucket.failed,
            print_quantiles(&bucket.latency)
        );
    }
}

/// Bucket-diff summary for one hop between two cumulative snapshots.
#[derive(Clone, Copy, Debug, Default)]
pub struct HopDiff {
    pub count: u64,
    pub sum_ns: u64,
    pub p50_ns: u64,
    pub p90_ns: u64,
    pub p99_ns: u64,
    pub p999_ns: u64,
    /// Inclusive upper bound of the highest populated bucket. This is a
    /// conservative estimate, not the exact interval maximum.
    pub max_upper_ns: u64,
}

fn diff_quantile(buckets: &[u64], count: u64, percentile: f64) -> u64 {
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

pub fn diff_hop(after: &HopSnapshot, before: &HopSnapshot) -> HopDiff {
    let count = after.count.saturating_sub(before.count);
    let sum_ns = after.sum_ns.saturating_sub(before.sum_ns);
    let buckets: Vec<u64> = after
        .buckets
        .iter()
        .zip(before.buckets.iter())
        .map(|(after, before)| after.saturating_sub(*before))
        .collect();
    let max_upper_ns = buckets
        .iter()
        .enumerate()
        .rev()
        .find(|(_, count)| **count > 0)
        .map_or(0, |(index, _)| bucket_upper_ns(index));
    HopDiff {
        count,
        sum_ns,
        p50_ns: diff_quantile(&buckets, count, 0.50),
        p90_ns: diff_quantile(&buckets, count, 0.90),
        p99_ns: diff_quantile(&buckets, count, 0.99),
        p999_ns: diff_quantile(&buckets, count, 0.999),
        max_upper_ns,
    }
}

pub fn snapshot_diff(
    after: &LatencySnapshot,
    before: &LatencySnapshot,
    hop: &str,
) -> Option<HopDiff> {
    let after_hop = after.hops.get(hop)?;
    let before_hop = before.hops.get(hop)?;
    Some(diff_hop(after_hop, before_hop))
}

pub fn print_hop_row(label: &str, diff: &HopDiff) {
    let mean_ns = diff.sum_ns.checked_div(diff.count).unwrap_or(0);
    println!(
        "  {label:<24} n={:<8} p50={:<9} p90={:<9} p99={:<9} p99.9={:<9} max<={:<9} mean={:<9}",
        diff.count,
        format_ns(diff.p50_ns),
        format_ns(diff.p90_ns),
        format_ns(diff.p99_ns),
        format_ns(diff.p999_ns),
        format_ns(diff.max_upper_ns),
        format_ns(mean_ns),
    );
}

pub fn print_snapshot_diff(
    label: &str,
    after: &LatencySnapshot,
    before: &LatencySnapshot,
    hops: &[&str],
) {
    println!("  {label}:");
    for hop in hops {
        if let Some(diff) = snapshot_diff(after, before, hop)
            && diff.count > 0
        {
            print_hop_row(hop, &diff);
        }
    }
}
