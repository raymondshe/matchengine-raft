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

/// Mirrors the engine's periodic snapshot task. `interval == 0` disables the
/// timer; the log-count policy still applies.
pub fn spawn_snapshot_timer<C, SM>(
    raft: Raft<C, SM>,
    interval: Duration,
    label: &'static str,
) -> Option<tokio::task::JoinHandle<()>>
where
    C: RaftTypeConfig<Node = BasicNode>,
    SM: RaftStateMachine<C>,
{
    if interval.is_zero() {
        return None;
    }
    Some(tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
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
}
