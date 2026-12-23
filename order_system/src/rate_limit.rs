//! Unified Binance-style request-weight and order-count counters (#63l).
//!
//! All compatibility surfaces (`/api/v3`, `/fapi/v1`, `/eapi/v1` and public
//! market-data REST) charge one process-wide per-identity counter registry
//! unless a caller explicitly creates an isolated limiter (tests use isolated
//! limiters to exercise 429/418 without cross-test interference). Counters are
//! fixed one-minute weight and 10-second/one-minute order windows.
//!
//! Every response gets `X-MBX-USED-WEIGHT-1M`, `X-MBX-ORDER-COUNT-10S` and
//! `X-MBX-ORDER-COUNT-1M` headers. The first over-limit request in a window
//! returns `429`; repeated violations while still over limit escalate to `418`
//! (`I'm a teapot`) with `Retry-After: 1`. Weight exhaustion uses `-1003`;
//! order-count exhaustion uses `-1015`.
//!
//! In multi-replica deployments the counters live in a shared NATS JetStream
//! KV bucket so one user's combined traffic hits one limit and the response
//! headers agree across pods. Concurrent charges for the same key on one pod
//! are coalesced into one KV read + CAS update while keeping per-request
//! results and global ordering. A shared-store failure falls back to the
//! process-local safety cap (same limits, per replica), increments
//! `order_rate_limit_degraded_total` and never fails open.

use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::Weak;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;

use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::oneshot;

use actix_web::HttpResponse;
use actix_web::http::StatusCode;
use bytes::Bytes;
use serde::Deserialize;
use serde::Serialize;

use crate::error::ErrorEnvelope;
use crate::error::RETRY_AFTER_SECS;
use crate::error::apply_retry_headers;
use crate::shared_kv::KvError;
use crate::shared_kv::SharedKv;

pub(crate) const DEFAULT_WEIGHT_LIMIT: u64 = 2_400;
pub(crate) const DEFAULT_ORDER_LIMIT_10S: u64 = 300;
pub(crate) const DEFAULT_ORDER_LIMIT_1M: u64 = 1_200;
const WEIGHT_WINDOW_MS: u64 = 60_000;
const ORDER_WINDOW_10S_MS: u64 = 10_000;
const ORDER_WINDOW_1M_MS: u64 = 60_000;
const TEAPOT_AFTER_VIOLATIONS: u32 = 2;
const MAX_KEYS: usize = 4_096;
const MAX_CAS_ATTEMPTS: usize = 32;
const SHARED_OP_TIMEOUT: Duration = Duration::from_millis(500);
/// Shared rate-limit entries expire after this idle period; active windows are
/// refreshed by every charged request.
pub(crate) const SHARED_RATE_BUCKET_MAX_AGE: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RateUsage {
    pub weight_used: u64,
    pub orders_10s: u64,
    pub orders_10s_limit: u64,
    pub orders_1m: u64,
    pub orders_1m_limit: u64,
}

impl From<u64> for RateUsage {
    fn from(weight_used: u64) -> Self {
        Self {
            weight_used,
            orders_10s: 0,
            orders_10s_limit: DEFAULT_ORDER_LIMIT_10S,
            orders_1m: 0,
            orders_1m_limit: DEFAULT_ORDER_LIMIT_1M,
        }
    }
}

impl RateUsage {
    pub(crate) fn apply_headers(&self, response: &mut HttpResponse) {
        for (name, value) in [
            ("x-mbx-used-weight-1m", self.weight_used),
            ("x-mbx-order-count-10s", self.orders_10s),
            ("x-mbx-order-count-1m", self.orders_1m),
        ] {
            if let Ok(header_value) =
                actix_web::http::header::HeaderValue::from_str(&value.to_string())
            {
                response.headers_mut().insert(
                    actix_web::http::header::HeaderName::from_static(name),
                    header_value,
                );
            }
        }
    }

    pub(crate) fn attach(mut response: HttpResponse, usage: impl Into<RateUsage>) -> HttpResponse {
        let usage = usage.into();
        usage.apply_headers(&mut response);
        response
    }
}

#[derive(Debug)]
pub(crate) struct RateLimitError {
    pub status: StatusCode,
    pub code: i64,
    pub msg: String,
    pub usage: RateUsage,
}

impl RateLimitError {
    pub(crate) fn into_response(self) -> HttpResponse {
        let kind = if self.code == -1015 {
            "order_limit"
        } else {
            "admission"
        };
        let envelope = ErrorEnvelope::new(self.status, self.code, self.msg, kind);
        let mut response = envelope.response();
        apply_retry_headers(&mut response, self.status);
        response.headers_mut().insert(
            actix_web::http::header::RETRY_AFTER,
            actix_web::http::header::HeaderValue::from_static(RETRY_AFTER_SECS),
        );
        self.usage.apply_headers(&mut response);
        response
    }
}

/// Fixed-window counters for one identity. Stored as wall-clock milliseconds
/// so the same state can be serialized into the shared KV bucket; local
/// limiters use the same representation so both stores share one contract.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct KeyWindow {
    #[serde(default)]
    weight_started_ms: u64,
    #[serde(default)]
    weight_used: u64,
    #[serde(default)]
    order_10s_started_ms: u64,
    #[serde(default)]
    orders_10s: u64,
    #[serde(default)]
    order_1m_started_ms: u64,
    #[serde(default)]
    orders_1m: u64,
    #[serde(default)]
    violations: u32,
}

impl KeyWindow {
    fn new(now_ms: u64) -> Self {
        Self {
            weight_started_ms: now_ms,
            weight_used: 0,
            order_10s_started_ms: now_ms,
            orders_10s: 0,
            order_1m_started_ms: now_ms,
            orders_1m: 0,
            violations: 0,
        }
    }

    fn refresh(&mut self, now_ms: u64) {
        if self.weight_started_ms == 0
            || now_ms.saturating_sub(self.weight_started_ms) >= WEIGHT_WINDOW_MS
        {
            self.weight_started_ms = now_ms;
            self.weight_used = 0;
            self.violations = 0;
        }
        if self.order_10s_started_ms == 0
            || now_ms.saturating_sub(self.order_10s_started_ms) >= ORDER_WINDOW_10S_MS
        {
            self.order_10s_started_ms = now_ms;
            self.orders_10s = 0;
        }
        if self.order_1m_started_ms == 0
            || now_ms.saturating_sub(self.order_1m_started_ms) >= ORDER_WINDOW_1M_MS
        {
            self.order_1m_started_ms = now_ms;
            self.orders_1m = 0;
        }
    }
}

type LocalStore = Arc<Mutex<HashMap<String, KeyWindow>>>;

fn global_store() -> LocalStore {
    static GLOBAL: OnceLock<LocalStore> = OnceLock::new();
    GLOBAL
        .get_or_init(|| Arc::new(Mutex::new(HashMap::new())))
        .clone()
}

/// One shared-store charge waiting for its key's batch leader.
struct PendingCharge {
    weight: u64,
    orders: u64,
    now_ms: u64,
    reply: oneshot::Sender<Result<Result<RateUsage, RateLimitError>, KvError>>,
}

#[derive(Default)]
struct ChargeQueue {
    pending: Mutex<VecDeque<PendingCharge>>,
    flush: AsyncMutex<()>,
}

/// Shared NATS-backed counter store with a process-local fallback safety cap.
pub(crate) struct SharedRateStore {
    kv: SharedKv,
    fallback: LocalStore,
    degraded: AtomicU64,
    charge_queues: Mutex<HashMap<String, Weak<ChargeQueue>>>,
}

impl SharedRateStore {
    pub(crate) fn new(kv: SharedKv) -> Self {
        Self {
            kv,
            fallback: Arc::new(Mutex::new(HashMap::new())),
            degraded: AtomicU64::new(0),
            charge_queues: Mutex::new(HashMap::new()),
        }
    }

    fn charge_queue(&self, key: &str) -> Arc<ChargeQueue> {
        let mut queues = self
            .charge_queues
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(queue) = queues.get(key).and_then(Weak::upgrade) {
            return queue;
        }
        if queues.len() >= MAX_KEYS {
            queues.retain(|_, queue| queue.strong_count() > 0);
        }
        let queue = Arc::new(ChargeQueue::default());
        queues.insert(key.to_string(), Arc::downgrade(&queue));
        queue
    }

    pub(crate) fn degraded_count(&self) -> u64 {
        self.degraded.load(Ordering::Relaxed)
    }

    fn record_degraded(&self, error: &KvError) {
        let total = self.degraded.fetch_add(1, Ordering::Relaxed) + 1;
        if total == 1 || total.is_multiple_of(100) {
            eprintln!(
                "order system: shared rate-limit store degraded ({error}); \
                 enforcing per-replica safety cap (failures: {total})"
            );
        }
    }
}

fn failed_shared_batch(
    len: usize,
    error: KvError,
) -> Vec<Result<Result<RateUsage, RateLimitError>, KvError>> {
    std::iter::repeat_with(|| Err(error.clone()))
        .take(len)
        .collect()
}

/// Process-wide shared store configured by `main` from `--nats-url`. Tests
/// construct isolated limiters instead so they never touch this global.
static CONFIGURED_SHARED_STORE: OnceLock<Arc<SharedRateStore>> = OnceLock::new();

/// Installs the process-wide shared rate-limit store. Returns false when a
/// shared store was already configured (the first configuration wins).
pub(crate) fn configure_shared_store(store: Arc<SharedRateStore>) -> bool {
    CONFIGURED_SHARED_STORE.set(store).is_ok()
}

#[derive(Clone)]
enum RateBackend {
    Local(LocalStore),
    Shared(Arc<SharedRateStore>),
}

/// Cloneable limiter handle. Default handles share the process-wide counter
/// registry (per identity key) so a user's spot, perpetual and options traffic
/// accumulates into one bucket. `isolated_*` constructors create a private
/// registry for tests/config overrides.
#[derive(Clone)]
pub(crate) struct RateLimiter {
    backend: RateBackend,
    weight_limit: u64,
    order_limit_10s: u64,
    order_limit_1m: u64,
}

impl std::fmt::Debug for RateLimiter {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RateLimiter")
            .field("backend", &self.backend_name())
            .field("weight_limit", &self.weight_limit)
            .field("order_limit_10s", &self.order_limit_10s)
            .field("order_limit_1m", &self.order_limit_1m)
            .finish()
    }
}

impl RateLimiter {
    pub(crate) fn shared_default() -> Self {
        let backend = match CONFIGURED_SHARED_STORE.get() {
            Some(shared) => RateBackend::Shared(shared.clone()),
            None => RateBackend::Local(global_store()),
        };
        Self {
            backend,
            weight_limit: DEFAULT_WEIGHT_LIMIT,
            order_limit_10s: DEFAULT_ORDER_LIMIT_10S,
            order_limit_1m: DEFAULT_ORDER_LIMIT_1M,
        }
    }

    pub(crate) fn isolated_with_max_weight(max_weight: u64) -> Self {
        Self {
            backend: RateBackend::Local(Arc::new(Mutex::new(HashMap::new()))),
            weight_limit: max_weight.max(1),
            order_limit_10s: DEFAULT_ORDER_LIMIT_10S,
            order_limit_1m: DEFAULT_ORDER_LIMIT_1M,
        }
    }

    #[cfg(test)]
    pub(crate) fn isolated(max_weight: u64, order_limit_10s: u64, order_limit_1m: u64) -> Self {
        Self {
            backend: RateBackend::Local(Arc::new(Mutex::new(HashMap::new()))),
            weight_limit: max_weight.max(1),
            order_limit_10s: order_limit_10s.max(1),
            order_limit_1m: order_limit_1m.max(1),
        }
    }

    #[cfg(test)]
    pub(crate) fn shared_with_kv(
        kv: SharedKv,
        max_weight: u64,
        order_limit_10s: u64,
        order_limit_1m: u64,
    ) -> Self {
        Self {
            backend: RateBackend::Shared(Arc::new(SharedRateStore::new(kv))),
            weight_limit: max_weight.max(1),
            order_limit_10s: order_limit_10s.max(1),
            order_limit_1m: order_limit_1m.max(1),
        }
    }

    /// Applies an explicit weight override while preserving a configured
    /// shared backend. Without a shared backend the override creates an
    /// isolated process-local limiter (matching the pre-shared behavior for
    /// `--options-api-max-weight` and tests).
    pub(crate) fn with_max_weight(mut self, max_weight: u64) -> Self {
        let max_weight = max_weight.max(1);
        if max_weight == self.weight_limit {
            return self;
        }
        match self.backend {
            RateBackend::Shared(_) => {
                self.weight_limit = max_weight;
                self
            }
            RateBackend::Local(_) => Self::isolated_with_max_weight(max_weight),
        }
    }

    pub(crate) fn backend_name(&self) -> &'static str {
        match self.backend {
            RateBackend::Shared(_) => "nats",
            RateBackend::Local(_) => "local",
        }
    }

    pub(crate) fn degraded_count(&self) -> u64 {
        match &self.backend {
            RateBackend::Shared(shared) => shared.degraded_count(),
            RateBackend::Local(_) => 0,
        }
    }

    fn usage_for(&self, window: &KeyWindow) -> RateUsage {
        RateUsage {
            weight_used: window.weight_used,
            orders_10s: window.orders_10s,
            orders_10s_limit: self.order_limit_10s,
            orders_1m: window.orders_1m,
            orders_1m_limit: self.order_limit_1m,
        }
    }

    fn apply_window(
        &self,
        window: &mut KeyWindow,
        weight: u64,
        orders: u64,
    ) -> Result<RateUsage, RateLimitError> {
        window.weight_used = window.weight_used.saturating_add(weight);
        window.orders_10s = window.orders_10s.saturating_add(orders);
        window.orders_1m = window.orders_1m.saturating_add(orders);
        let usage = self.usage_for(window);
        let weight_exceeded = usage.weight_used > self.weight_limit;
        let orders_exceeded =
            usage.orders_10s > self.order_limit_10s || usage.orders_1m > self.order_limit_1m;
        if weight_exceeded || orders_exceeded {
            window.violations = window.violations.saturating_add(1);
            let status = if window.violations >= TEAPOT_AFTER_VIOLATIONS {
                StatusCode::IM_A_TEAPOT
            } else {
                StatusCode::TOO_MANY_REQUESTS
            };
            let (code, msg) = if weight_exceeded {
                (-1003, "Too many requests.")
            } else {
                (-1015, "Too many new orders.")
            };
            return Err(RateLimitError {
                status,
                code,
                msg: msg.to_string(),
                usage,
            });
        }
        window.violations = 0;
        Ok(usage)
    }

    fn charge_local(
        &self,
        store: &LocalStore,
        key: &str,
        weight: u64,
        orders: u64,
        now_ms: u64,
    ) -> Result<RateUsage, RateLimitError> {
        let mut store = store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if store.len() >= MAX_KEYS && !store.contains_key(key) {
            store.retain(|_, window| {
                now_ms.saturating_sub(window.weight_started_ms) < WEIGHT_WINDOW_MS
                    || now_ms.saturating_sub(window.order_1m_started_ms) < ORDER_WINDOW_1M_MS
            });
            if store.len() >= MAX_KEYS {
                store.clear();
            }
        }
        let window = store
            .entry(key.to_string())
            .or_insert_with(|| KeyWindow::new(now_ms));
        window.refresh(now_ms);
        self.apply_window(window, weight, orders)
    }

    /// Charges `weight` and `orders` observed requests for `key`.
    pub(crate) async fn charge(
        &self,
        key: &str,
        weight: u64,
        orders: u64,
    ) -> Result<RateUsage, RateLimitError> {
        self.charge_at(key, weight, orders, matchengine_service::now_ms())
            .await
    }

    async fn charge_at(
        &self,
        key: &str,
        weight: u64,
        orders: u64,
        now_ms: u64,
    ) -> Result<RateUsage, RateLimitError> {
        match &self.backend {
            RateBackend::Local(store) => self.charge_local(store, key, weight, orders, now_ms),
            RateBackend::Shared(shared) => {
                match self
                    .charge_shared(shared, key, weight, orders, now_ms)
                    .await
                {
                    Ok(outcome) => outcome,
                    Err(error) => {
                        shared.record_degraded(&error);
                        self.charge_local(&shared.fallback, key, weight, orders, now_ms)
                    }
                }
            }
        }
    }

    async fn charge_shared(
        &self,
        shared: &SharedRateStore,
        key: &str,
        weight: u64,
        orders: u64,
        now_ms: u64,
    ) -> Result<Result<RateUsage, RateLimitError>, KvError> {
        let kv_key = shared_rate_key(key);
        let queue = shared.charge_queue(&kv_key);
        let (reply, mut result) = oneshot::channel();
        {
            let mut pending = queue
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            pending.push_back(PendingCharge {
                weight,
                orders,
                now_ms,
                reply,
            });
        }
        // Give same-worker tasks that are already runnable one turn to enqueue
        // before the leader reads the KV entry. This adds one scheduler yield,
        // not a timer or batching delay, and keeps a lone request uncoalesced
        // but immediate.
        tokio::task::yield_now().await;
        loop {
            {
                let _flush = queue.flush.lock().await;
                let batch: Vec<PendingCharge> = {
                    let mut pending = queue
                        .pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    pending.drain(..).collect()
                };
                if !batch.is_empty() {
                    let items: Vec<(u64, u64, u64)> = batch
                        .iter()
                        .map(|charge| (charge.weight, charge.orders, charge.now_ms))
                        .collect();
                    let outcomes = self.flush_shared_batch(shared, &kv_key, &items).await;
                    for (charge, outcome) in batch.into_iter().zip(outcomes) {
                        let _ = charge.reply.send(outcome);
                    }
                }
            }
            match result.try_recv() {
                Ok(outcome) => return outcome,
                Err(oneshot::error::TryRecvError::Empty) => continue,
                Err(oneshot::error::TryRecvError::Closed) => {
                    return Err(KvError::Other(
                        "shared rate-limit batch dropped".to_string(),
                    ));
                }
            }
        }
    }

    async fn flush_shared_batch(
        &self,
        shared: &SharedRateStore,
        kv_key: &str,
        items: &[(u64, u64, u64)],
    ) -> Vec<Result<Result<RateUsage, RateLimitError>, KvError>> {
        let operation = async {
            for _ in 0..MAX_CAS_ATTEMPTS {
                let entry = match shared.kv.entry(kv_key).await {
                    Ok(entry) => entry,
                    Err(error) => return failed_shared_batch(items.len(), error),
                };
                let (mut window, revision) = match entry {
                    Some(entry) => {
                        let window = entry
                            .value
                            .as_deref()
                            .and_then(|value| serde_json::from_slice::<KeyWindow>(value).ok())
                            .unwrap_or_else(|| KeyWindow::new(items[0].2));
                        (window, Some(entry.revision))
                    }
                    None => (KeyWindow::new(items[0].2), None),
                };
                let mut outcomes = Vec::with_capacity(items.len());
                for &(weight, orders, now_ms) in items {
                    window.refresh(now_ms);
                    outcomes.push(self.apply_window(&mut window, weight, orders));
                }
                let encoded = match serde_json::to_vec(&window) {
                    Ok(encoded) => Bytes::from(encoded),
                    Err(error) => {
                        return failed_shared_batch(items.len(), KvError::Other(error.to_string()));
                    }
                };
                let written = match revision {
                    Some(revision) => shared.kv.update(kv_key, encoded, revision).await,
                    None => shared.kv.create(kv_key, encoded).await,
                };
                match written {
                    Ok(_) => return outcomes.into_iter().map(Ok).collect(),
                    Err(KvError::Conflict) => continue,
                    Err(error) => return failed_shared_batch(items.len(), error),
                }
            }
            failed_shared_batch(
                items.len(),
                KvError::Other("rate-limit CAS retries exhausted".to_string()),
            )
        };
        match tokio::time::timeout(SHARED_OP_TIMEOUT, operation).await {
            Ok(outcomes) => outcomes,
            Err(_) => failed_shared_batch(
                items.len(),
                KvError::Other("shared rate-limit timeout".to_string()),
            ),
        }
    }

    #[cfg(test)]
    async fn snapshot_at(&self, key: &str, now_ms: u64) -> RateUsage {
        match &self.backend {
            RateBackend::Local(store) => {
                let mut store = store.lock().unwrap_or_else(|p| p.into_inner());
                let window = store
                    .entry(key.to_string())
                    .or_insert_with(|| KeyWindow::new(now_ms));
                window.refresh(now_ms);
                self.usage_for(window)
            }
            RateBackend::Shared(shared) => {
                let kv_key = shared_rate_key(key);
                match shared.kv.entry(&kv_key).await {
                    Ok(entry) => {
                        let mut window = entry
                            .and_then(|entry| entry.value)
                            .and_then(|value| serde_json::from_slice::<KeyWindow>(&value).ok())
                            .unwrap_or_else(|| KeyWindow::new(now_ms));
                        window.refresh(now_ms);
                        self.usage_for(&window)
                    }
                    Err(_) => {
                        let mut store = shared
                            .fallback
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        let window = store
                            .entry(key.to_string())
                            .or_insert_with(|| KeyWindow::new(now_ms));
                        window.refresh(now_ms);
                        self.usage_for(window)
                    }
                }
            }
        }
    }
}

/// Shared KV key for one identity. JetStream KV keys cannot contain `:`, so
/// hash the identity key (which already contains no bearer secret).
fn shared_rate_key(key: &str) -> String {
    format!(
        "k-{}",
        &blake3::hash(key.as_bytes()).to_hex().to_string()[..32]
    )
}

/// Shared identity key for demo/API-key callers. The key never contains a
/// bearer secret: API-key callers resolve to their mapped user id when known,
/// otherwise a hash; unsigned demo callers use their `userId`.
pub(crate) fn user_key(user: u64) -> String {
    format!("user:{user}")
}

pub(crate) fn key_header(input: Option<&str>) -> Option<String> {
    input
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|raw| {
            format!(
                "key:{}",
                &blake3::hash(raw.as_bytes()).to_hex().to_string()[..16]
            )
        })
}

pub(crate) fn request_key(
    api_key: Option<&str>,
    mapped_user: Option<u64>,
    query_user: Option<u64>,
) -> String {
    if let Some(user) = mapped_user.or(query_user) {
        return user_key(user);
    }
    if let Some(key) = key_header(api_key) {
        return key;
    }
    "public".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[tokio::test]
    async fn counters_share_weight_and_order_windows_and_escalate_to_teapot() {
        let limiter = RateLimiter::isolated(5, 2, 4);
        let first = limiter.charge("user:7", 3, 1).await.unwrap();
        assert_eq!(3, first.weight_used);
        assert_eq!(1, first.orders_10s);
        let second = limiter.charge("user:7", 2, 1).await.unwrap();
        assert_eq!(5, second.weight_used);
        assert_eq!(2, second.orders_10s);
        // A different identity has its own bucket.
        let other = limiter.charge("user:8", 5, 2).await.unwrap();
        assert_eq!(5, other.weight_used);
        // Weight exhaustion: first 429, repeated violation 418.
        let rate = limiter.charge("user:7", 1, 0).await.unwrap_err();
        assert_eq!(StatusCode::TOO_MANY_REQUESTS, rate.status);
        assert_eq!(-1003, rate.code);
        let teapot = limiter.charge("user:7", 1, 0).await.unwrap_err();
        assert_eq!(StatusCode::IM_A_TEAPOT, teapot.status);
        assert_eq!(-1003, teapot.code);
        // Order limit: 10s count was already 2 at the limit.
        let orders = limiter.charge("user:8", 0, 1).await.unwrap_err();
        assert_eq!(-1015, orders.code);
        assert_eq!(StatusCode::TOO_MANY_REQUESTS, orders.status);
        let response = orders.into_response();
        assert_eq!(StatusCode::TOO_MANY_REQUESTS, response.status());
        assert!(response.headers().contains_key("x-mbx-used-weight-1m"));
        assert!(response.headers().contains_key("x-mbx-order-count-10s"));
        assert!(response.headers().contains_key("x-mbx-order-count-1m"));
        assert_eq!(
            "1",
            response
                .headers()
                .get("Retry-After")
                .unwrap()
                .to_str()
                .unwrap()
        );
    }

    #[tokio::test]
    async fn snapshot_reads_without_charging() {
        let limiter = RateLimiter::isolated(10, 5, 5);
        let usage = limiter.snapshot_at("user:9", 1_000_000).await;
        assert_eq!(0, usage.weight_used);
        assert_eq!(0, usage.orders_10s);
        limiter.charge("user:9", 2, 1).await.unwrap();
        let usage = limiter.snapshot_at("user:9", 1_000_000).await;
        assert_eq!(2, usage.weight_used);
        assert_eq!(1, usage.orders_10s);
        assert_eq!(1, usage.orders_1m);
    }

    #[tokio::test]
    async fn fixed_windows_roll_over_independently() {
        let limiter = RateLimiter::isolated(10, 2, 5);
        let start = 1_000_000;
        limiter.charge_at("user:9", 4, 1, start).await.unwrap();
        limiter
            .charge_at("user:9", 3, 1, start + 1_000)
            .await
            .unwrap();
        // After 10s the 10s order window rolls, the 1m weight/order windows stay.
        let usage = limiter
            .charge_at("user:9", 1, 1, start + 10_001)
            .await
            .unwrap();
        assert_eq!(8, usage.weight_used);
        assert_eq!(1, usage.orders_10s);
        assert_eq!(3, usage.orders_1m);
        // After 60s every window resets.
        let usage = limiter
            .charge_at("user:9", 1, 1, start + 60_001)
            .await
            .unwrap();
        assert_eq!(1, usage.weight_used);
        assert_eq!(1, usage.orders_10s);
        assert_eq!(1, usage.orders_1m);
    }

    #[tokio::test]
    async fn shared_store_aggregates_two_limiters_and_matches_local_contract() {
        let kv = crate::shared_kv::MemoryKv::shared(None);
        let pod_a = RateLimiter::shared_with_kv(kv.clone(), 5, 2, 4);
        let pod_b = RateLimiter::shared_with_kv(kv, 5, 2, 4);
        assert_eq!("nats", pod_a.backend_name());
        let first = pod_a.charge("user:7", 3, 1).await.unwrap();
        assert_eq!(3, first.weight_used);
        // Pod B sees pod A's counters and shares the same headers.
        let second = pod_b.charge("user:7", 2, 1).await.unwrap();
        assert_eq!(5, second.weight_used);
        assert_eq!(2, second.orders_10s);
        // Weight exhaustion across pods: first 429, repeated violation 418.
        let rate = pod_a.charge("user:7", 1, 0).await.unwrap_err();
        assert_eq!(StatusCode::TOO_MANY_REQUESTS, rate.status);
        assert_eq!(-1003, rate.code);
        let teapot = pod_b.charge("user:7", 1, 0).await.unwrap_err();
        assert_eq!(StatusCode::IM_A_TEAPOT, teapot.status);
        assert_eq!(-1003, teapot.code);
        // The persisted window matches what a local limiter would hold.
        let local = RateLimiter::isolated(5, 2, 4);
        local.charge("user:8", 5, 2).await.unwrap();
        let shared_other = pod_a.charge("user:8", 5, 2).await.unwrap();
        assert_eq!(5, shared_other.weight_used);
        let orders = pod_b.charge("user:8", 0, 1).await.unwrap_err();
        assert_eq!(-1015, orders.code);
        assert_eq!(StatusCode::TOO_MANY_REQUESTS, orders.status);
        assert_eq!(0, pod_a.degraded_count());
    }

    #[tokio::test]
    async fn shared_store_serializes_concurrent_cas_charges() {
        let kv = crate::shared_kv::MemoryKv::shared(None);
        let limiter = RateLimiter::shared_with_kv(kv, 1_000, 1_000, 1_000);
        let mut tasks = Vec::new();
        for _ in 0..64 {
            let limiter = limiter.clone();
            tasks.push(tokio::spawn(async move {
                limiter.charge("user:7", 1, 0).await.unwrap();
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        let usage = limiter
            .snapshot_at("user:7", matchengine_service::now_ms())
            .await;
        assert_eq!(64, usage.weight_used);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn shared_store_coalesces_concurrent_charges_into_one_cas_batch() {
        let (kv, ops) = crate::shared_kv::MemoryKv::shared_counted(None);
        let limiter = RateLimiter::shared_with_kv(kv, 1_000, 1_000, 1_000);
        let mut tasks = Vec::new();
        for _ in 0..32 {
            let limiter = limiter.clone();
            tasks.push(tokio::spawn(async move {
                limiter.charge("user:7", 1, 0).await.unwrap().weight_used
            }));
        }
        let mut usages = Vec::with_capacity(tasks.len());
        for task in tasks {
            usages.push(task.await.unwrap());
        }
        usages.sort_unstable();
        assert_eq!((1..=32).collect::<Vec<_>>(), usages);
        assert_eq!(
            2,
            ops.load(Ordering::Relaxed),
            "32 concurrent same-key charges must use one entry+create KV round"
        );
    }

    #[tokio::test]
    async fn unavailable_shared_store_falls_back_to_local_safety_cap_and_counts_degraded() {
        let limiter = RateLimiter::shared_with_kv(SharedKv::Unavailable, 3, 10, 10);
        assert_eq!("nats", limiter.backend_name());
        let first = limiter.charge("user:7", 2, 0).await.unwrap();
        assert_eq!(2, first.weight_used);
        let second = limiter.charge("user:7", 2, 0).await.unwrap_err();
        assert_eq!(StatusCode::TOO_MANY_REQUESTS, second.status);
        assert_eq!(2, limiter.degraded_count());
        // Still a real limit: an isolated local limiter resets after the window.
        let usage = limiter
            .snapshot_at("user:7", matchengine_service::now_ms())
            .await;
        assert_eq!(4, usage.weight_used);
    }

    #[test]
    fn keys_are_scoped_and_hashed() {
        assert_eq!("user:7", request_key(None, Some(7), None));
        assert_eq!("user:7", request_key(Some("k"), None, Some(7)));
        let hashed = request_key(Some("secret"), None, None);
        assert!(hashed.starts_with("key:"));
        assert!(!hashed.contains("secret"));
        assert_eq!("public", request_key(None, None, None));
        let _: Value = serde_json::json!({});
    }
}
