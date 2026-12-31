//! Adaptive backoff for BFF status waits.
//!
//! The dispatcher and ingestor commit a write outcome in a few Raft applies.
//! Waiting handlers retry the ledger quickly at first so a write that settles
//! within a millisecond is observed immediately, then back off to the old
//! coarse cadence so long waits do not hammer the ledger.

use std::time::Duration;

use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use tokio::sync::Mutex;
use tokio::sync::watch;

use crate::state::ApiError;

const RETRY_DELAYS: [Duration; 6] = [
    Duration::from_micros(250),
    Duration::from_micros(500),
    Duration::from_millis(1),
    Duration::from_millis(2),
    Duration::from_millis(5),
    Duration::from_millis(10),
];

/// Returns the delay before retry `attempt` (zero-based).
pub(crate) fn retry_delay(attempt: usize) -> Duration {
    RETRY_DELAYS[attempt.min(RETRY_DELAYS.len() - 1)]
}

/// Order-outcome polling delays: keep the 1–2 ms cadence through the first
/// ~20 ms where a dispatcher bind normally lands, then back off to the same
/// 5/10 ms long-wait cadence. The plain [`retry_delay`] jumps from 5 ms to
/// 10 ms after ~9 ms, so a bind finishing just after that round is observed
/// up to 10 ms late.
const WAIT_DELAYS: [Duration; 15] = [
    Duration::from_micros(250),
    Duration::from_micros(500),
    Duration::from_millis(1),
    Duration::from_millis(1),
    Duration::from_millis(1),
    Duration::from_millis(1),
    Duration::from_millis(1),
    Duration::from_millis(1),
    Duration::from_millis(1),
    Duration::from_millis(1),
    Duration::from_millis(1),
    Duration::from_millis(1),
    Duration::from_millis(2),
    Duration::from_millis(5),
    Duration::from_millis(10),
];

/// Returns the delay before order-outcome retry `attempt` (zero-based).
pub(crate) fn wait_delay(attempt: usize) -> Duration {
    WAIT_DELAYS[attempt.min(WAIT_DELAYS.len() - 1)]
}

/// Rounds a remaining wait up to whole milliseconds for the ledger
/// `WaitOrders` per-item `wait_ms` field. Zero stays zero (an immediate probe).
pub(crate) fn wait_millis(duration: Duration) -> u64 {
    let nanos = duration.as_nanos();
    if nanos == 0 {
        return 0;
    }
    nanos.div_ceil(1_000_000).min(u128::from(u64::MAX)) as u64
}

static NEXT_USER_STATE_FLIGHT: AtomicU64 = AtomicU64::new(1);

/// One in-flight authoritative user-state read shared by concurrent pollers.
pub(crate) struct UserStateFlight<T> {
    rx: watch::Receiver<Option<Result<T, ApiError>>>,
    /// Highest `min_seq` barrier the in-flight read was launched at. A caller
    /// whose own barrier is newer must not reuse this result.
    started_seq: u64,
    id: u64,
}

pub(crate) type UserStateFlights<T> = Arc<Mutex<HashMap<(u64, u32), UserStateFlight<T>>>>;

pub(crate) fn new_user_state_flights<T>() -> UserStateFlights<T> {
    Arc::new(Mutex::new(HashMap::new()))
}

/// Coalesces concurrent uncached user-state reads for the same `(user, asset)`
/// without weakening the read-your-writes barrier. The fetch runs in its own
/// task so a cancelled HTTP caller does not fail the peers sharing it.
pub(crate) async fn coalesce_user_state<T, F, Fut>(
    flights: &UserStateFlights<T>,
    key: (u64, u32),
    required_seq: u64,
    fetch: F,
) -> Result<T, ApiError>
where
    T: Clone + Send + Sync + 'static,
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, ApiError>> + Send + 'static,
{
    let mut guard = flights.lock().await;
    if let Some(entry) = guard.get(&key)
        && entry.started_seq >= required_seq
    {
        let mut rx = entry.rx.clone();
        drop(guard);
        return wait_user_state_flight(&mut rx).await;
    }
    let id = NEXT_USER_STATE_FLIGHT.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = watch::channel(None::<Result<T, ApiError>>);
    guard.insert(
        key,
        UserStateFlight {
            rx: rx.clone(),
            started_seq: required_seq,
            id,
        },
    );
    drop(guard);
    let flights = flights.clone();
    tokio::spawn(async move {
        let result = fetch().await;
        let _ = tx.send(Some(result));
        let mut guard = flights.lock().await;
        if guard.get(&key).is_some_and(|entry| entry.id == id) {
            guard.remove(&key);
        }
    });
    let mut rx = rx;
    wait_user_state_flight(&mut rx).await
}

async fn wait_user_state_flight<T: Clone>(
    rx: &mut watch::Receiver<Option<Result<T, ApiError>>>,
) -> Result<T, ApiError> {
    loop {
        if let Some(result) = rx.borrow().clone() {
            return result;
        }
        if rx.changed().await.is_err() {
            return Err(ApiError::unavailable("coalesced ledger read cancelled"));
        }
    }
}

static NEXT_SINGLE_FLIGHT: AtomicU64 = AtomicU64::new(1);

static NEXT_KEYED_FLIGHT: AtomicU64 = AtomicU64::new(1);

pub(crate) struct KeyedFlight<T> {
    rx: watch::Receiver<Option<Result<T, ApiError>>>,
    id: u64,
}

/// In-flight reads keyed by a caller-supplied identity. Entries are removed as
/// soon as the shared fetch completes, so this coalesces a burst without
/// serving a result from an earlier call.
pub(crate) type KeyedFlights<K, T> = Arc<Mutex<HashMap<K, KeyedFlight<T>>>>;

pub(crate) fn new_keyed_flights<K, T>() -> KeyedFlights<K, T> {
    Arc::new(Mutex::new(HashMap::new()))
}

/// Runs at most one fetch per key at a time and shares its result with every
/// concurrent caller for that key. The fetch runs in its own task so a
/// cancelled HTTP caller does not fail the peers sharing it.
pub(crate) async fn coalesce_keyed<K, T, F, Fut>(
    flights: &KeyedFlights<K, T>,
    key: K,
    fetch: F,
) -> Result<T, ApiError>
where
    K: Eq + Hash + Clone + Send + Sync + 'static,
    T: Clone + Send + Sync + 'static,
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, ApiError>> + Send + 'static,
{
    let mut guard = flights.lock().await;
    if let Some(entry) = guard.get(&key) {
        let mut rx = entry.rx.clone();
        drop(guard);
        return wait_keyed_flight(&mut rx).await;
    }
    let id = NEXT_KEYED_FLIGHT.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = watch::channel(None::<Result<T, ApiError>>);
    guard.insert(key.clone(), KeyedFlight { rx: rx.clone(), id });
    drop(guard);
    let flights = flights.clone();
    tokio::spawn(async move {
        let result = fetch().await;
        let mut guard = flights.lock().await;
        if guard.get(&key).is_some_and(|entry| entry.id == id) {
            guard.remove(&key);
        }
        drop(guard);
        let _ = tx.send(Some(result));
    });
    let mut rx = rx;
    wait_keyed_flight(&mut rx).await
}

async fn wait_keyed_flight<T: Clone>(
    rx: &mut watch::Receiver<Option<Result<T, ApiError>>>,
) -> Result<T, ApiError> {
    loop {
        if let Some(result) = rx.borrow_and_update().clone() {
            return result;
        }
        if rx.changed().await.is_err() {
            return Err(ApiError::unavailable("coalesced read cancelled"));
        }
    }
}

struct SingleFlightEntry<T> {
    id: u64,
    tx: watch::Sender<Option<Result<T, ApiError>>>,
    rx: watch::Receiver<Option<Result<T, ApiError>>>,
}

/// One-at-a-time shared call slot. Concurrent callers wait for the active call
/// instead of issuing duplicate RPCs; a caller arriving after it completes
/// starts a fresh call rather than reusing a cached result.
pub(crate) struct SingleFlight<T> {
    slot: StdMutex<Option<SingleFlightEntry<T>>>,
}

impl<T> Default for SingleFlight<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> SingleFlight<T> {
    pub(crate) fn new() -> Self {
        Self {
            slot: StdMutex::new(None),
        }
    }
}

impl<T: Clone> SingleFlight<T> {
    pub(crate) async fn run<F, Fut>(&self, fetch: F) -> Result<T, ApiError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, ApiError>>,
    {
        enum Start<T> {
            Wait(watch::Receiver<Option<Result<T, ApiError>>>),
            Lead(u64),
        }
        let start = {
            let mut slot = self
                .slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(entry) = slot.as_ref() {
                Start::Wait(entry.rx.clone())
            } else {
                let id = NEXT_SINGLE_FLIGHT.fetch_add(1, Ordering::Relaxed);
                let (tx, rx) = watch::channel(None);
                *slot = Some(SingleFlightEntry {
                    id,
                    tx,
                    rx: rx.clone(),
                });
                Start::Lead(id)
            }
        };
        match start {
            Start::Wait(mut rx) => wait_single_flight(&mut rx).await,
            Start::Lead(id) => {
                let guard = SingleFlightGuard {
                    flight: self,
                    id,
                    finished: false,
                };
                let result = fetch().await;
                guard.finish(result.clone());
                result
            }
        }
    }
}

struct SingleFlightGuard<'a, T> {
    flight: &'a SingleFlight<T>,
    id: u64,
    finished: bool,
}

impl<T> SingleFlightGuard<'_, T> {
    fn finish(mut self, result: Result<T, ApiError>) {
        self.finished = true;
        self.publish(Some(result));
    }

    fn publish(&self, result: Option<Result<T, ApiError>>) {
        let mut slot = self
            .flight
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if slot.as_ref().is_some_and(|entry| entry.id == self.id)
            && let Some(entry) = slot.take()
        {
            let _ =
                entry.tx.send(Some(result.unwrap_or_else(|| {
                    Err(ApiError::unavailable("coalesced read cancelled"))
                })));
        }
    }
}

impl<T> Drop for SingleFlightGuard<'_, T> {
    fn drop(&mut self) {
        if !self.finished {
            self.publish(None);
        }
    }
}

async fn wait_single_flight<T: Clone>(
    rx: &mut watch::Receiver<Option<Result<T, ApiError>>>,
) -> Result<T, ApiError> {
    loop {
        if let Some(result) = rx.borrow_and_update().clone() {
            return result;
        }
        if rx.changed().await.is_err() {
            return Err(ApiError::unavailable("coalesced read cancelled"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::Notify;

    #[test]
    fn wait_millis_rounds_up_and_preserves_zero() {
        assert_eq!(wait_millis(Duration::ZERO), 0);
        assert_eq!(wait_millis(Duration::from_nanos(1)), 1);
        assert_eq!(wait_millis(Duration::from_micros(250)), 1);
        assert_eq!(wait_millis(Duration::from_millis(1)), 1);
        assert_eq!(wait_millis(Duration::from_micros(1_001)), 2);
        assert_eq!(wait_millis(Duration::from_millis(2_000)), 2_000);
    }

    #[test]
    fn retry_delay_starts_sub_millisecond_and_caps_at_ten_ms() {
        assert_eq!(retry_delay(0), Duration::from_micros(250));
        assert_eq!(retry_delay(1), Duration::from_micros(500));
        assert_eq!(retry_delay(2), Duration::from_millis(1));
        assert_eq!(retry_delay(5), Duration::from_millis(10));
        assert_eq!(retry_delay(usize::MAX), Duration::from_millis(10));
    }

    #[test]
    fn wait_delay_keeps_bind_window_gaps_at_one_ms_then_caps_at_ten_ms() {
        assert_eq!(wait_delay(0), Duration::from_micros(250));
        assert_eq!(wait_delay(1), Duration::from_micros(500));
        for attempt in 2..=11 {
            assert_eq!(wait_delay(attempt), Duration::from_millis(1));
        }
        assert_eq!(wait_delay(12), Duration::from_millis(2));
        assert_eq!(wait_delay(13), Duration::from_millis(5));
        assert_eq!(wait_delay(14), Duration::from_millis(10));
        assert_eq!(wait_delay(usize::MAX), Duration::from_millis(10));
    }

    #[tokio::test]
    async fn concurrent_user_state_reads_share_one_fetch() {
        let flights: UserStateFlights<u64> = new_user_state_flights();
        let calls = Arc::new(AtomicU64::new(0));
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let tasks = (0..8)
            .map(|_| {
                let flights = flights.clone();
                let calls = calls.clone();
                let started = started.clone();
                let release = release.clone();
                async move {
                    coalesce_user_state(&flights, (7, 1), 0, move || async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        started.notify_one();
                        release.notified().await;
                        Ok(42u64)
                    })
                    .await
                }
            })
            .collect::<Vec<_>>();
        let releaser = async {
            started.notified().await;
            release.notify_one();
        };
        let (results, ()) = tokio::join!(futures::future::join_all(tasks), releaser);
        assert!(
            results
                .iter()
                .all(|result| result.as_ref().ok() == Some(&42))
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn newer_read_barrier_starts_a_fresh_fetch() {
        let flights: UserStateFlights<u64> = new_user_state_flights();
        let calls = Arc::new(AtomicU64::new(0));
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let first = {
            let flights = flights.clone();
            let calls = calls.clone();
            let started = started.clone();
            let release = release.clone();
            async move {
                coalesce_user_state(&flights, (7, 1), 0, move || async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    started.notify_one();
                    release.notified().await;
                    Ok(1u64)
                })
                .await
            }
        };
        let second = {
            let flights = flights.clone();
            let calls = calls.clone();
            async move {
                coalesce_user_state(&flights, (7, 1), 5, move || async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(2u64)
                })
                .await
            }
        };
        let releaser = async {
            started.notified().await;
            release.notify_one();
        };
        let (first, second, ()) = tokio::join!(first, second, releaser);
        assert_eq!(first.unwrap(), 1);
        assert_eq!(second.unwrap(), 2);
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        let third = coalesce_user_state(&flights, (7, 1), 0, {
            let calls = calls.clone();
            move || async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(3u64)
            }
        })
        .await;
        assert_eq!(third.unwrap(), 3);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn single_flight_coalesces_concurrent_calls_without_caching() {
        let flight: SingleFlight<u64> = SingleFlight::new();
        let calls = Arc::new(AtomicU64::new(0));
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let flight_ref = &flight;
        let tasks = (0..8)
            .map(|_| {
                let calls = calls.clone();
                let started = started.clone();
                let release = release.clone();
                async move {
                    flight_ref
                        .run(move || async move {
                            calls.fetch_add(1, Ordering::SeqCst);
                            started.notify_one();
                            release.notified().await;
                            Ok(42u64)
                        })
                        .await
                }
            })
            .collect::<Vec<_>>();
        let releaser = async {
            started.notified().await;
            release.notify_one();
        };
        let (results, ()) = tokio::join!(futures::future::join_all(tasks), releaser);
        assert!(
            results
                .iter()
                .all(|result| result.as_ref().ok() == Some(&42))
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let next = flight
            .run({
                let calls = calls.clone();
                move || async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(43u64)
                }
            })
            .await;
        assert_eq!(next.unwrap(), 43);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn cancelled_single_flight_leader_releases_the_slot() {
        let flight: SingleFlight<u64> = SingleFlight::new();
        let started = Arc::new(Notify::new());
        let started_inner = started.clone();
        let mut leader = Box::pin(flight.run(move || async move {
            started_inner.notify_one();
            std::future::pending::<Result<u64, ApiError>>().await
        }));
        tokio::select! {
            _ = &mut leader => panic!("pending leader unexpectedly finished"),
            _ = started.notified() => {}
        }
        drop(leader);
        let next = flight.run(|| async { Ok(99u64) }).await;
        assert_eq!(next.unwrap(), 99);
    }

    #[tokio::test]
    async fn keyed_coalescing_shares_only_the_same_key_and_does_not_cache() {
        let flights: KeyedFlights<(u64, u64), u64> = new_keyed_flights();
        let calls = Arc::new(AtomicU64::new(0));
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let same_key = (7u64, 1u64);
        let tasks = (0..6)
            .map(|_| {
                let flights = flights.clone();
                let calls = calls.clone();
                let started = started.clone();
                let release = release.clone();
                async move {
                    coalesce_keyed(&flights, same_key, move || async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        started.notify_one();
                        release.notified().await;
                        Ok(42u64)
                    })
                    .await
                }
            })
            .collect::<Vec<_>>();
        let other_key = {
            let flights = flights.clone();
            let calls = calls.clone();
            async move {
                coalesce_keyed(&flights, (7u64, 2u64), move || async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(43u64)
                })
                .await
            }
        };
        let releaser = async {
            started.notified().await;
            release.notify_one();
        };
        let (results, other, ()) =
            tokio::join!(futures::future::join_all(tasks), other_key, releaser);
        assert!(
            results
                .iter()
                .all(|result| result.as_ref().ok() == Some(&42))
        );
        assert_eq!(other.unwrap(), 43);
        // One shared fetch for the six same-key callers plus one for the
        // distinct key; the distinct key must not join the first flight.
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        let next = coalesce_keyed(&flights, same_key, {
            let calls = calls.clone();
            move || async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(44u64)
            }
        })
        .await;
        assert_eq!(next.unwrap(), 44);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }
}
