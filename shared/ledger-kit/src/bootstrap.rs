//! Shared ledger process bootstrap helpers.

use std::time::Duration;

use openraft::BasicNode;
use openraft::Raft;
use openraft::RaftTypeConfig;
use openraft::async_runtime::WatchReceiver;
use openraft::storage::RaftStateMachine;
use tracing::info;
use tracing::warn;

/// True when a new entry has been applied since the last snapshot. The timer
/// uses this so an idle node does not rebuild the same snapshot every tick;
/// this matters now that an idle dispatcher no longer writes claim entries.
pub fn snapshot_is_due(last_applied: Option<u64>, snapshot: Option<u64>) -> bool {
    last_applied.is_some_and(|applied| applied > snapshot.unwrap_or(0))
}

/// Stable per-cell/phase offset within one snapshot interval.
///
/// Ledger cells in the quickstart deploy share a 30-minute interval and start
/// together, so an unjittered timer makes every cell encode and fsync a large
/// snapshot at the same instant. That synchronized CPU/memory/disk spike causes
/// Raft heartbeat misses, readiness-probe timeouts and adjacent-service stalls
/// (for example TDengine rejecting queries under host memory pressure). FNV-1a
/// keeps the phase stable across restarts and processes, unlike `DefaultHasher`.
pub fn snapshot_jitter(interval: Duration, seed: &str, node_id: u64) -> Duration {
    if interval.is_zero() {
        return Duration::ZERO;
    }
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET;
    for byte in seed.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(PRIME);
    }
    for byte in node_id.to_le_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    let span = interval.as_nanos().max(1);
    Duration::from_nanos((u128::from(hash) % span).min(u128::from(u64::MAX)) as u64)
}

/// Mirrors the engine's periodic snapshot task. `interval == 0` disables the
/// timer; the log-count policy still applies. Each cell starts with a stable
/// jitter offset so cells that share an interval do not snapshot in lockstep.
pub fn spawn_snapshot_timer<C, SM>(
    raft: Raft<C, SM>,
    interval: Duration,
    label: &'static str,
    seed: &str,
    node_id: u64,
) -> Option<tokio::task::JoinHandle<()>>
where
    C: RaftTypeConfig<Node = BasicNode>,
    SM: RaftStateMachine<C>,
{
    if interval.is_zero() {
        return None;
    }
    let jitter = snapshot_jitter(interval, seed, node_id);
    Some(tokio::spawn(async move {
        let start = tokio::time::Instant::now() + interval + jitter;
        let mut ticker = tokio::time::interval_at(start, interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            let metrics = raft.metrics().borrow_watched().clone();
            let last_applied = metrics.last_applied.map(|id| id.index);
            let snapshot = metrics.snapshot.map(|id| id.index);
            if !snapshot_is_due(last_applied, snapshot) {
                continue;
            }
            match raft.trigger().snapshot().await {
                Ok(()) => info!(
                    last_applied = ?last_applied,
                    snapshot = ?snapshot,
                    jitter_ms = jitter.as_millis(),
                    "periodic {label} snapshot requested"
                ),
                Err(error) => {
                    warn!(%error, "periodic {label} snapshot request failed");
                    return;
                }
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periodic_snapshot_skips_idle_and_fires_after_a_new_apply() {
        assert!(!snapshot_is_due(None, None));
        assert!(snapshot_is_due(Some(10), None));
        assert!(snapshot_is_due(Some(10), Some(9)));
        assert!(!snapshot_is_due(Some(10), Some(10)));
        assert!(!snapshot_is_due(Some(10), Some(11)));
    }

    #[test]
    fn snapshot_jitter_is_stable_bounded_and_spreads_cells() {
        let interval = Duration::from_secs(30 * 60);
        assert_eq!(snapshot_jitter(Duration::ZERO, "perp", 0), Duration::ZERO);
        let seeds = ["perp", "perp1", "options", "delivery-btc", "delivery-eth"];
        let mut phases = std::collections::BTreeSet::new();
        for seed in seeds {
            let first = snapshot_jitter(interval, seed, 0);
            let second = snapshot_jitter(interval, seed, 0);
            assert_eq!(first, second, "jitter must be stable across restarts");
            assert!(first < interval, "{seed}: jitter must stay inside interval");
            assert!(
                phases.insert(first.as_nanos()),
                "phases collided for {seed}"
            );
        }
        assert_ne!(
            snapshot_jitter(interval, "perp", 0),
            snapshot_jitter(interval, "perp", 1),
            "voter ids must also change the phase"
        );
    }
}
