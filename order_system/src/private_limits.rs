//! Connection admission and slow-consumer signaling for private WebSockets.
//!
//! The options private stream already had a per-replica connection cap. Desk
//! private sockets now share one limiter across every private route so a
//! single user cannot multiply fan-out with an unbounded number of tabs, while
//! the global per-replica ceiling remains in place. Slow consumers are closed
//! with `1013` instead of silently accumulating queued frames.
//!
//! In multi-replica deployments the per-user cap is enforced across replicas
//! through a NATS JetStream KV entry keyed by user. Each pod records its own
//! socket count with a short lease that is renewed while sockets stay open and
//! released on disconnect, so a killed pod's stale count expires. If the
//! shared store is unavailable the per-replica cap remains as a safety valve
//! and `order_private_socket_shared_cap_degraded_total` counts the fallback.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bytes::Bytes;
use serde::Deserialize;
use serde::Serialize;
use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::mpsc;
use tokio::sync::watch;

use crate::shared_kv::KvError;
use crate::shared_kv::SharedKv;

pub const DEFAULT_PRIVATE_MAX_CONNECTIONS: usize = 8_192;
pub const DEFAULT_PRIVATE_MAX_CONNECTIONS_PER_USER: usize = 16;
pub const OVERFLOW_CLOSE_CODE: u16 = 1013;
pub const OVERFLOW_REASON: &str = "slow consumer";

const SHARED_SOCKET_LEASE_TTL_MS: u64 = 30_000;
const SHARED_SOCKET_RENEW_INTERVAL: Duration = Duration::from_secs(10);
const SHARED_OP_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_CAS_ATTEMPTS: usize = 32;
/// Shared per-user socket entries expire after this idle period; active entries
/// are refreshed by lease renewal and every acquire/release.
pub(crate) const SHARED_SOCKET_BUCKET_MAX_AGE: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitReject {
    Global,
    PerUser,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PrivateSocketStats {
    pub active: usize,
    pub users: usize,
    pub max_connections: usize,
    pub max_per_user: usize,
    pub rejected_global: u64,
    pub rejected_per_user: u64,
    pub shared_enabled: bool,
    pub shared_degraded: u64,
}

#[derive(Default)]
struct LimitInner {
    active: usize,
    per_user: HashMap<u64, usize>,
    rejected_global: u64,
    rejected_per_user: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct SharedPodSockets {
    #[serde(default)]
    count: u32,
    #[serde(default)]
    expires_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct SharedUserSockets {
    #[serde(default)]
    pods: HashMap<String, SharedPodSockets>,
}

impl SharedUserSockets {
    fn prune(&mut self, now_ms: u64) {
        self.pods.retain(|_, pod| pod.expires_ms > now_ms);
    }

    fn total_excluding(&self, pod_id: &str) -> u32 {
        self.pods
            .iter()
            .filter(|(id, _)| id.as_str() != pod_id)
            .map(|(_, pod)| pod.count)
            .sum()
    }
}

fn shared_socket_key(user: u64) -> String {
    format!("u-{user}")
}

fn generate_pod_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("p{}-{:x}-{}", std::process::id(), nanos, seq)
}

/// Shared per-replica admission limiter for private WebSocket connections.
pub struct PrivateSocketLimiter {
    max_connections: usize,
    max_per_user: usize,
    inner: Mutex<LimitInner>,
    /// Broadcasts graceful drain to every desk socket task so they close with
    /// `1012` instead of being cut by the server shutdown timeout.
    drain: watch::Sender<bool>,
    shared: Option<SharedKv>,
    pod_id: String,
    lease_ttl_ms: u64,
    renew_interval: Duration,
    /// Serializes this pod's shared KV updates so renewal/release cannot
    /// overwrite a concurrent local acquire with a stale count.
    shared_ops: AsyncMutex<()>,
    degraded: AtomicU64,
    workers_started: AtomicBool,
    release_tx: mpsc::UnboundedSender<u64>,
    release_rx: Mutex<Option<mpsc::UnboundedReceiver<u64>>>,
    pending_releases: AtomicU64,
}

impl PrivateSocketLimiter {
    pub fn new(max_connections: usize, max_per_user: usize) -> Arc<Self> {
        Self::build(max_connections, max_per_user, None, generate_pod_id())
    }

    /// Builds a limiter whose per-user cap is enforced across replicas via
    /// the shared KV store. The per-replica global ceiling stays local.
    pub fn new_with_shared(
        max_connections: usize,
        max_per_user: usize,
        shared: SharedKv,
    ) -> Arc<Self> {
        Self::build(
            max_connections,
            max_per_user,
            Some(shared),
            generate_pod_id(),
        )
    }

    fn build(
        max_connections: usize,
        max_per_user: usize,
        shared: Option<SharedKv>,
        pod_id: String,
    ) -> Arc<Self> {
        let (drain, _) = watch::channel(false);
        let (release_tx, release_rx) = mpsc::unbounded_channel();
        Arc::new(Self {
            max_connections: max_connections.max(1),
            max_per_user: max_per_user.max(1),
            inner: Mutex::new(LimitInner::default()),
            drain,
            shared,
            pod_id,
            lease_ttl_ms: SHARED_SOCKET_LEASE_TTL_MS,
            renew_interval: SHARED_SOCKET_RENEW_INTERVAL,
            shared_ops: AsyncMutex::new(()),
            degraded: AtomicU64::new(0),
            workers_started: AtomicBool::new(false),
            release_tx,
            release_rx: Mutex::new(Some(release_rx)),
            pending_releases: AtomicU64::new(0),
        })
    }

    #[cfg(test)]
    pub(crate) fn with_shared_for_test(
        max_connections: usize,
        max_per_user: usize,
        shared: SharedKv,
        pod_id: &str,
        lease_ttl_ms: u64,
        renew_interval: Duration,
    ) -> Arc<Self> {
        let mut limiter = Self::build(
            max_connections,
            max_per_user,
            Some(shared),
            pod_id.to_string(),
        );
        let inner = Arc::get_mut(&mut limiter).expect("fresh limiter");
        inner.lease_ttl_ms = lease_ttl_ms;
        inner.renew_interval = renew_interval;
        limiter
    }

    pub fn backend_name(&self) -> &'static str {
        match self.shared {
            Some(_) => "nats",
            None => "local",
        }
    }

    #[cfg(test)]
    pub fn degraded_count(&self) -> u64 {
        self.degraded.load(Ordering::Relaxed)
    }

    fn record_degraded(&self, error: &KvError) {
        let total = self.degraded.fetch_add(1, Ordering::Relaxed) + 1;
        if total == 1 || total.is_multiple_of(100) {
            eprintln!(
                "order system: shared private-socket cap degraded ({error}); \
                 enforcing per-replica per-user safety cap (failures: {total})"
            );
        }
    }

    /// Signals every connected desk socket task to close with `1012`. The
    /// drain state is latched so a socket that subscribes concurrently still
    /// observes it.
    pub fn drain(&self) {
        let _ = self.drain.send_replace(true);
    }

    pub fn drain_receiver(&self) -> watch::Receiver<bool> {
        self.drain.subscribe()
    }

    pub async fn acquire(self: &Arc<Self>, user: u64) -> Result<PrivateSocketLease, LimitReject> {
        let Some(kv) = self.shared.clone() else {
            self.reserve_local(user)?;
            return Ok(PrivateSocketLease {
                limiter: self.clone(),
                user,
                shared: false,
                release_on_drop: true,
            });
        };
        self.ensure_workers();
        // Serialize this replica's local admission with its shared update so
        // two concurrent handshakes cannot both observe an intermediate local
        // count and over-reject each other.
        let guard = self.shared_ops.lock().await;
        self.reserve_local(user)?;
        let desired = self.local_user_count(user) as u32;
        match self.sync_shared_count(&kv, user, desired, true).await {
            Ok(true) => {
                drop(guard);
                Ok(PrivateSocketLease {
                    limiter: self.clone(),
                    user,
                    shared: true,
                    release_on_drop: true,
                })
            }
            Ok(false) => {
                drop(guard);
                self.release_local(user);
                self.record_rejected_per_user();
                Err(LimitReject::PerUser)
            }
            Err(error) => {
                drop(guard);
                self.record_degraded(&error);
                Ok(PrivateSocketLease {
                    limiter: self.clone(),
                    user,
                    shared: true,
                    release_on_drop: true,
                })
            }
        }
    }

    fn reserve_local(&self, user: u64) -> Result<(), LimitReject> {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if inner.active >= self.max_connections {
            inner.rejected_global = inner.rejected_global.saturating_add(1);
            return Err(LimitReject::Global);
        }
        let user_count = inner.per_user.get(&user).copied().unwrap_or(0);
        if user_count >= self.max_per_user {
            inner.rejected_per_user = inner.rejected_per_user.saturating_add(1);
            return Err(LimitReject::PerUser);
        }
        inner.active += 1;
        inner.per_user.insert(user, user_count + 1);
        Ok(())
    }

    fn record_rejected_per_user(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.rejected_per_user = inner.rejected_per_user.saturating_add(1);
    }

    fn ensure_workers(self: &Arc<Self>) {
        if self.workers_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let renew_interval = self.renew_interval;
        if let Some(mut receiver) = self
            .release_rx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            let weak = Arc::downgrade(self);
            tokio::spawn(async move {
                while let Some(user) = receiver.recv().await {
                    let Some(limiter) = weak.upgrade() else {
                        break;
                    };
                    if let Some(kv) = limiter.shared.clone() {
                        let _guard = limiter.shared_ops.lock().await;
                        let desired = limiter.local_user_count(user) as u32;
                        if let Err(error) =
                            limiter.sync_shared_count(&kv, user, desired, false).await
                        {
                            limiter.record_degraded(&error);
                        }
                    }
                    limiter.pending_releases.fetch_sub(1, Ordering::AcqRel);
                }
            });
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(renew_interval).await;
                let Some(limiter) = weak.upgrade() else {
                    break;
                };
                if limiter.shared.is_none() {
                    continue;
                }
                let users = limiter.active_users();
                for user in users {
                    let Some(kv) = limiter.shared.clone() else {
                        break;
                    };
                    let _guard = limiter.shared_ops.lock().await;
                    let desired = limiter.local_user_count(user) as u32;
                    if desired == 0 {
                        continue;
                    }
                    if let Err(error) = limiter.sync_shared_count(&kv, user, desired, false).await {
                        limiter.record_degraded(&error);
                    }
                }
            }
        });
    }

    async fn sync_shared_count(
        &self,
        kv: &SharedKv,
        user: u64,
        desired: u32,
        enforce_cap: bool,
    ) -> Result<bool, KvError> {
        let key = shared_socket_key(user);
        let operation = async {
            for _ in 0..MAX_CAS_ATTEMPTS {
                let entry = kv.entry(&key).await?;
                let now_ms = matchengine_service::now_ms();
                let (mut state, revision) = match entry {
                    Some(entry) => {
                        let state = entry
                            .value
                            .as_deref()
                            .and_then(|value| {
                                serde_json::from_slice::<SharedUserSockets>(value).ok()
                            })
                            .unwrap_or_default();
                        (state, Some(entry.revision))
                    }
                    None => (SharedUserSockets::default(), None),
                };
                state.prune(now_ms);
                if enforce_cap
                    && desired > 0
                    && state.total_excluding(&self.pod_id) + desired > self.max_per_user as u32
                {
                    return Ok(false);
                }
                let remove_self = desired == 0;
                if remove_self {
                    if state.pods.remove(&self.pod_id).is_none() && !state.pods.is_empty() {
                        return Ok(true);
                    }
                    if state.pods.is_empty() && revision.is_none() {
                        return Ok(true);
                    }
                } else {
                    state.pods.insert(
                        self.pod_id.clone(),
                        SharedPodSockets {
                            count: desired,
                            expires_ms: now_ms.saturating_add(self.lease_ttl_ms),
                        },
                    );
                }
                let encoded = serde_json::to_vec(&state)
                    .map(Bytes::from)
                    .map_err(|error| KvError::Other(error.to_string()))?;
                let written = match revision {
                    Some(revision) => kv.update(&key, encoded, revision).await,
                    None => kv.create(&key, encoded).await,
                };
                match written {
                    Ok(_) => return Ok(true),
                    Err(KvError::Conflict) => continue,
                    Err(error) => return Err(error),
                }
            }
            Err(KvError::Other(
                "socket-cap CAS retries exhausted".to_string(),
            ))
        };
        match tokio::time::timeout(SHARED_OP_TIMEOUT, operation).await {
            Ok(result) => result,
            Err(_) => Err(KvError::Other("socket-cap operation timeout".to_string())),
        }
    }

    fn active_users(&self) -> Vec<u64> {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner
            .per_user
            .iter()
            .filter(|(_, count)| **count > 0)
            .map(|(user, _)| *user)
            .collect()
    }

    fn local_user_count(&self, user: u64) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .per_user
            .get(&user)
            .copied()
            .unwrap_or(0)
    }

    pub fn stats(&self) -> PrivateSocketStats {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        PrivateSocketStats {
            active: inner.active,
            users: inner.per_user.len(),
            max_connections: self.max_connections,
            max_per_user: self.max_per_user,
            rejected_global: inner.rejected_global,
            rejected_per_user: inner.rejected_per_user,
            shared_enabled: self.shared.is_some(),
            shared_degraded: self.degraded.load(Ordering::Relaxed),
        }
    }

    #[cfg(test)]
    pub fn user_connections(&self, user: u64) -> usize {
        self.local_user_count(user)
    }

    #[cfg(test)]
    pub(crate) async fn wait_releases_idle(&self) {
        for _ in 0..500 {
            if self.pending_releases.load(Ordering::Acquire) == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    fn release_local(&self, user: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.active = inner.active.saturating_sub(1);
        let remove = if let Some(count) = inner.per_user.get_mut(&user) {
            *count = count.saturating_sub(1);
            *count == 0
        } else {
            false
        };
        if remove {
            inner.per_user.remove(&user);
        }
    }
}

pub struct PrivateSocketLease {
    limiter: Arc<PrivateSocketLimiter>,
    user: u64,
    shared: bool,
    release_on_drop: bool,
}

impl PrivateSocketLease {
    /// Test helper: drop the local socket without releasing its shared KV
    /// count, modeling a pod that died while sockets were open.
    #[cfg(test)]
    pub(crate) fn simulate_crash(mut self) {
        self.release_on_drop = false;
    }
}

impl std::fmt::Debug for PrivateSocketLease {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PrivateSocketLease")
            .field("user", &self.user)
            .finish()
    }
}

impl Drop for PrivateSocketLease {
    fn drop(&mut self) {
        self.limiter.release_local(self.user);
        if self.shared && self.release_on_drop {
            self.limiter.pending_releases.fetch_add(1, Ordering::AcqRel);
            if self.limiter.release_tx.send(self.user).is_err() {
                self.limiter.pending_releases.fetch_sub(1, Ordering::AcqRel);
            }
        }
    }
}

/// Bounded outbound queue plus an out-of-band close signal for one private
/// desk socket. The close signal is separate from the frame queue so a full
/// queue can still trigger an immediate `1013` close.
#[derive(Clone)]
pub struct DeskSocketTx {
    tx: mpsc::Sender<String>,
    close: watch::Sender<Option<(u16, String)>>,
}

pub struct DeskSocketInbox {
    pub frames: mpsc::Receiver<String>,
    pub close: watch::Receiver<Option<(u16, String)>>,
}

impl DeskSocketTx {
    pub fn channel(capacity: usize) -> (Self, DeskSocketInbox) {
        let (tx, frames) = mpsc::channel(capacity.max(1));
        let (close_tx, close_rx) = watch::channel(None);
        (
            Self {
                tx,
                close: close_tx,
            },
            DeskSocketInbox {
                frames,
                close: close_rx,
            },
        )
    }

    /// Enqueue one frame without blocking the fan-out task.
    pub fn send(&self, frame: String) -> bool {
        self.tx.try_send(frame).is_ok()
    }

    /// Ask the socket task to close with the supplied WebSocket close code.
    pub fn close(&self, code: u16, reason: &str) {
        let _ = self.close.send(Some((code, reason.to_string())));
    }

    pub fn overload(&self) {
        self.close(OVERFLOW_CLOSE_CODE, OVERFLOW_REASON);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn limiter_enforces_per_user_and_global_caps_and_releases_on_drop() {
        let limiter = PrivateSocketLimiter::new(3, 2);
        let first = limiter.acquire(7).await.unwrap();
        let second = limiter.acquire(7).await.unwrap();
        assert_eq!(limiter.acquire(7).await.unwrap_err(), LimitReject::PerUser);
        let third = limiter.acquire(8).await.unwrap();
        assert_eq!(limiter.acquire(9).await.unwrap_err(), LimitReject::Global);
        assert_eq!(limiter.user_connections(7), 2);
        let stats = limiter.stats();
        assert_eq!(stats.active, 3);
        assert_eq!(stats.users, 2);
        assert_eq!(stats.rejected_per_user, 1);
        assert_eq!(stats.rejected_global, 1);

        drop(second);
        assert_eq!(limiter.user_connections(7), 1);
        let fourth = limiter.acquire(7).await.unwrap();
        assert_eq!(limiter.stats().active, 3);
        drop((first, third, fourth));
        assert_eq!(limiter.stats().active, 0);
    }

    #[tokio::test]
    async fn shared_cap_aggregates_two_replicas_and_releases() {
        let kv = crate::shared_kv::MemoryKv::shared(None);
        let pod_a = PrivateSocketLimiter::with_shared_for_test(
            10,
            2,
            kv.clone(),
            "pod-a",
            5_000,
            Duration::from_secs(60),
        );
        let pod_b = PrivateSocketLimiter::with_shared_for_test(
            10,
            2,
            kv,
            "pod-b",
            5_000,
            Duration::from_secs(60),
        );
        let a1 = pod_a.acquire(7).await.unwrap();
        let b1 = pod_b.acquire(7).await.unwrap();
        // Two sockets for user 7 across both replicas hit the shared cap of 2.
        assert_eq!(pod_a.acquire(7).await.unwrap_err(), LimitReject::PerUser);
        assert_eq!(pod_b.acquire(7).await.unwrap_err(), LimitReject::PerUser);
        // A different user still has capacity.
        let other = pod_a.acquire(8).await.unwrap();
        drop(b1);
        pod_b.wait_releases_idle().await;
        let b2 = pod_b.acquire(7).await.unwrap();
        drop((a1, b2, other));
        pod_a.wait_releases_idle().await;
        pod_b.wait_releases_idle().await;
        // All shared counts were released; the key holds an empty map.
        let key = shared_socket_key(7);
        let entry = pod_a.shared.as_ref().unwrap().entry(&key).await.unwrap();
        if let Some(entry) = entry
            && let Some(value) = entry.value
        {
            let state: SharedUserSockets = serde_json::from_slice(&value).unwrap();
            assert!(state.pods.is_empty(), "{state:?}");
        }
        assert_eq!(pod_a.degraded_count(), 0);
    }

    #[tokio::test]
    async fn stale_shared_lease_expires_after_a_killed_pod() {
        let kv = crate::shared_kv::MemoryKv::shared(None);
        let pod_a = PrivateSocketLimiter::with_shared_for_test(
            10,
            1,
            kv.clone(),
            "pod-a",
            30,
            Duration::from_secs(60),
        );
        let pod_b = PrivateSocketLimiter::with_shared_for_test(
            10,
            1,
            kv,
            "pod-b",
            30,
            Duration::from_secs(60),
        );
        let crashed = pod_a.acquire(7).await.unwrap();
        crashed.simulate_crash();
        // Still within the lease TTL: pod B sees the occupied slot.
        assert_eq!(pod_b.acquire(7).await.unwrap_err(), LimitReject::PerUser);
        tokio::time::sleep(Duration::from_millis(50)).await;
        // After the lease expires pod B can admit the user again.
        let lease = pod_b.acquire(7).await.unwrap();
        drop(lease);
        pod_b.wait_releases_idle().await;
    }

    #[tokio::test]
    async fn shared_cap_falls_back_to_per_replica_safety_cap_when_unavailable() {
        let limiter = PrivateSocketLimiter::new_with_shared(10, 2, SharedKv::Unavailable);
        assert_eq!(limiter.backend_name(), "nats");
        let first = limiter.acquire(7).await.unwrap();
        let second = limiter.acquire(7).await.unwrap();
        assert_eq!(limiter.acquire(7).await.unwrap_err(), LimitReject::PerUser);
        assert!(limiter.degraded_count() >= 1);
        drop((first, second));
        limiter.wait_releases_idle().await;
        assert!(limiter.stats().shared_degraded >= 1);
    }

    #[tokio::test]
    async fn drain_latches_and_wakes_existing_and_new_receivers() {
        let limiter = PrivateSocketLimiter::new(4, 2);
        let mut existing = limiter.drain_receiver();
        assert!(!*existing.borrow());
        limiter.drain();
        existing.wait_for(|draining| *draining).await.unwrap();
        let fresh = limiter.drain_receiver();
        assert!(*fresh.borrow());
    }

    #[tokio::test]
    async fn close_reason_survives_watch_sender_drop() {
        let (tx, mut inbox) = DeskSocketTx::channel(1);
        tx.overload();
        drop(tx);
        // Closing the frame channel must not discard the watch close reason.
        assert!(inbox.frames.recv().await.is_none());
        assert_eq!(
            *inbox.close.borrow(),
            Some((OVERFLOW_CLOSE_CODE, OVERFLOW_REASON.to_string()))
        );
    }

    #[test]
    fn desk_socket_channel_signals_overflow_separately_from_a_full_queue() {
        let (tx, mut inbox) = DeskSocketTx::channel(1);
        assert!(tx.send("one".to_string()));
        assert!(!tx.send("two".to_string()));
        tx.overload();
        assert!(inbox.close.has_changed().unwrap());
        assert_eq!(
            *inbox.close.borrow(),
            Some((OVERFLOW_CLOSE_CODE, OVERFLOW_REASON.to_string()))
        );
        assert_eq!(inbox.frames.try_recv().unwrap(), "one");
    }
}
