//! Options private user-data WebSocket and the shared listen-key store.
//!
//! The BFF subscribes once to the options ledger's `StreamUserEvents` feed and
//! fans commits out to the sockets of this replica. A reconnect (or a ledger
//! `resync` marker) closes the local sockets; the client then re-reads the
//! REST snapshot, exactly like the Binance user-data stream. Listen keys are
//! process-local for single-replica/dev runs or shared in a NATS JetStream KV
//! bucket; a configured shared backend never falls back to local keys.

use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use actix_web::HttpRequest;
use actix_web::HttpResponse;
use actix_web::delete;
use actix_web::post;
use actix_web::put;
use actix_web::web;
use actix_ws::CloseCode;
use actix_ws::CloseReason;
use actix_ws::Message;
use futures::StreamExt;
use matchengine_options_ledger::client::OptionLedgerClient;
use matchengine_options_ledger::types::BridgeTransferView;
use matchengine_options_ledger::types::OptionContractSpec;
use matchengine_options_ledger::types::OptionPositionView;
use matchengine_options_ledger::types::OptionSettlement;
use matchengine_options_ledger::types::OptionUserEvent;
use matchengine_options_ledger::types::OptionUserEventKind;
use matchengine_options_ledger::types::OrderState;
use matchengine_options_ledger::types::OrderView;
use matchengine_options_ledger::types::UserOverviewView;
use matchengine_options_ledger::types::UserStateView;
use matchengine_options_ledger::wire::decode_value;
use matchengine_raft::order_book::Fixed;
use matchengine_service::Backoff;
use matchengine_service::FailureLog;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use tokio::sync::mpsc;
use tokio::sync::watch;

use crate::eapi::order_projection;
use crate::options_api::project_position;
use crate::options_flow::PricerClient;
use crate::options_flow::PricerMark;
use crate::options_flow::option_api_symbol;
use crate::options_flow::underlying_base;
use crate::private_limits::LimitReject;
use crate::private_limits::PrivateSocketLimiter;
use crate::state::DemoApp;
use crate::state::EngineBackend;

/// Binance keeps a listen key alive for 60 minutes; `PUT` resets the age.
pub const LISTEN_KEY_TTL: Duration = Duration::from_secs(60 * 60);
const PRIVATE_MAX_QUEUE: usize = 256;
/// Bounded recent-order window carried by the private `SNAPSHOT` and diffs.
/// Full history stays behind the REST `/options/v1/orders` read.
const PRIVATE_OVERVIEW_ORDER_LIMIT: usize = 50;
const PRIVATE_OVERVIEW_TRANSFER_LIMIT: usize = 64;
const REPLAY_FRAME_LIMIT: usize = 512;
const REPLAY_USER_LIMIT: usize = 1_024;

#[derive(Default)]
struct ReplayRing {
    /// A reconnect cursor below this sequence cannot be replayed completely.
    floor_seq: u64,
    latest_seq: u64,
    frames: VecDeque<(u64, String)>,
}

struct ListenEntry {
    user: u64,
    expires: Instant,
}

/// Process-local listen-key map. Key strings are bearer tokens and are never
/// logged. The lock is synchronous: every operation is a small map update.
type RevokeHook = Arc<dyn Fn(&str) + Send + Sync>;
type RevokeHooks = Vec<RevokeHook>;

/// Typed listen-key store failure. A configured shared NATS backend never
/// falls back to process-local keys; callers map this to a retryable `503`.
#[derive(Debug, Clone)]
pub struct ListenKeyError {
    pub message: String,
}

impl std::fmt::Display for ListenKeyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

enum ListenBackend {
    /// Single-replica/dev process-local map.
    Local,
    /// Shared NATS JetStream KV backend.
    Nats(Box<NatsKeyBackend>),
    /// Test-only configured-but-unreachable backend used to prove fail-closed
    /// behavior without a live NATS server.
    #[cfg(test)]
    Unavailable,
}

pub struct ListenKeyStore {
    inner: Mutex<ListenStoreInner>,
    backend: ListenBackend,
    /// Local revocation hooks shared by every product's private sockets.
    hooks: Mutex<RevokeHooks>,
    next: AtomicU64,
    errors: AtomicU64,
    revocation_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

#[derive(Clone)]
struct NatsKeyBackend {
    kv: async_nats::jetstream::kv::Store,
    client: async_nats::Client,
    bucket: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct KeyEntry {
    user: u64,
    expires_ms: u64,
}

#[derive(Default)]
struct ListenStoreInner {
    keys: HashMap<String, ListenEntry>,
    by_user: HashMap<u64, String>,
}

/// Per-user index key in the shared KV bucket. NATS JetStream KV keys allow
/// only `[-/_=\.a-zA-Z0-9]+`; a colon here would make every shared operation
/// fail at the server and trip the fail-closed 503 path.
fn user_index(user: u64) -> String {
    format!("user-{user}")
}

impl ListenKeyStore {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(ListenStoreInner::default()),
            backend: ListenBackend::Local,
            hooks: Mutex::new(Vec::new()),
            next: AtomicU64::new(1),
            errors: AtomicU64::new(0),
            revocation_task: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub(crate) fn unavailable() -> Self {
        Self {
            backend: ListenBackend::Unavailable,
            ..Self::new()
        }
    }

    /// Connects the shared NATS JetStream KV bucket. Callers decide whether a
    /// failure is fatal (`--require-shared-listen-keys`) or whether the
    /// single-replica process-local store is acceptable.
    pub async fn connect_nats(url: &str, bucket: &str) -> Result<Self, String> {
        let client = async_nats::connect(url)
            .await
            .map_err(|error| format!("connect {url}: {error}"))?;
        let jetstream = async_nats::jetstream::new(client.clone());
        let config = async_nats::jetstream::kv::Config {
            bucket: bucket.to_string(),
            max_age: LISTEN_KEY_TTL,
            history: 1,
            ..Default::default()
        };
        let kv = jetstream
            .create_key_value(config)
            .await
            .map_err(|error| format!("create bucket {bucket}: {error}"))?;
        Ok(Self {
            inner: Mutex::new(ListenStoreInner::default()),
            backend: ListenBackend::Nats(Box::new(NatsKeyBackend {
                kv,
                client,
                bucket: bucket.to_string(),
            })),
            hooks: Mutex::new(Vec::new()),
            next: AtomicU64::new(1),
            errors: AtomicU64::new(0),
            revocation_task: Mutex::new(None),
        })
    }

    pub fn backend_name(&self) -> &'static str {
        match self.backend {
            ListenBackend::Local => "local",
            _ => "nats",
        }
    }

    pub fn error_count(&self) -> u64 {
        self.errors.load(Ordering::Relaxed)
    }

    /// Starts the single process-wide `<bucket>.revoked` subscriber that fans
    /// key revocations out to every registered product hook (options and desk
    /// sockets). Safe to call once after wrapping the store in an `Arc`.
    pub fn spawn_revocation_watch(self: &Arc<Self>) {
        let ListenBackend::Nats(backend) = &self.backend else {
            return;
        };
        let client = backend.client.clone();
        let subject = format!("{}.revoked", backend.bucket);
        let weak = Arc::downgrade(self);
        let handle = tokio::spawn(async move {
            loop {
                match client.subscribe(subject.clone()).await {
                    Ok(mut subscriber) => {
                        while let Some(message) = subscriber.next().await {
                            if let Some(store) = weak.upgrade()
                                && let Ok(key) = String::from_utf8(message.payload.to_vec())
                            {
                                store.notify_revoked(&key);
                            }
                        }
                    }
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        });
        *self
            .revocation_task
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(handle);
    }

    /// Stops the background revocation subscriber on graceful shutdown.
    pub fn shutdown(&self) {
        if let Some(handle) = self
            .revocation_task
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            handle.abort();
        }
    }

    fn backend_failure(&self, context: &str, error: impl std::fmt::Display) -> ListenKeyError {
        self.errors.fetch_add(1, Ordering::Relaxed);
        ListenKeyError {
            message: format!("shared listen-key store unavailable ({context}): {error}"),
        }
    }

    /// Registers a revocation callback invoked for every key deleted through
    /// this store (local delete or replicated KV revocation).
    pub fn on_revoke(&self, hook: RevokeHook) {
        self.hooks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(hook);
    }

    fn notify_revoked(&self, key: &str) {
        let hooks = self
            .hooks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        for hook in hooks {
            hook(key);
        }
    }

    /// Returns the live key for a user or creates a new one. The existing REST
    /// behavior keeps the key stable across repeated `POST`s.
    pub async fn create(&self, user: u64) -> Result<String, ListenKeyError> {
        let backend = match &self.backend {
            ListenBackend::Local => return Ok(self.local_create(user)),
            #[cfg(test)]
            ListenBackend::Unavailable => {
                return Err(self.backend_failure("create key", "backend unavailable"));
            }
            ListenBackend::Nats(backend) => backend,
        };
        let now = now_ms();
        let index = backend
            .kv
            .get(user_index(user))
            .await
            .map_err(|error| self.backend_failure("read user index", error))?;
        if let Some(key) = index.and_then(|bytes| String::from_utf8(bytes.to_vec()).ok()) {
            let entry = nats_entry(backend, &key)
                .await
                .map_err(|error| self.backend_failure("read key", error))?;
            if let Some(entry) = entry
                && entry.user == user
                && entry.expires_ms > now
            {
                nats_put(backend, &key, user, now + ttl_ms())
                    .await
                    .map_err(|error| self.backend_failure("refresh key", error))?;
                // The index shares the bucket's 60-minute max_age; refresh it
                // with the key so keepalive never loses the user -> key map.
                nats_put_index(backend, user, &key)
                    .await
                    .map_err(|error| self.backend_failure("refresh user index", error))?;
                return Ok(key);
            }
        }
        let key = self.random_key();
        nats_put(backend, &key, user, now + ttl_ms())
            .await
            .map_err(|error| self.backend_failure("store key", error))?;
        if let Err(error) = nats_put_index(backend, user, &key).await {
            // Do not leave an unreferenced bearer token behind when the index
            // write fails.
            let _ = backend.kv.delete(&key).await;
            return Err(self.backend_failure("store user index", error));
        }
        Ok(key)
    }

    /// Validates a handshake key without extending it. An expired entry is
    /// removed and its user index cleared.
    pub async fn validate(&self, key: &str) -> Result<Option<u64>, ListenKeyError> {
        let backend = match &self.backend {
            ListenBackend::Local => return Ok(self.local_validate(key)),
            #[cfg(test)]
            ListenBackend::Unavailable => {
                return Err(self.backend_failure("validate key", "backend unavailable"));
            }
            ListenBackend::Nats(backend) => backend,
        };
        let entry = nats_entry(backend, key)
            .await
            .map_err(|error| self.backend_failure("read key", error))?;
        let Some(entry) = entry else {
            return Ok(None);
        };
        if entry.expires_ms <= now_ms() {
            if backend.kv.delete(key).await.is_err() {
                self.errors.fetch_add(1, Ordering::Relaxed);
            }
            // Only clear the user index if it still points at this expired
            // key. A stale socket's key must not delete the index of a newer
            // key that a keepalive or reconnect already installed.
            if clear_index_if_matches(backend, entry.user, key)
                .await
                .is_err()
            {
                self.errors.fetch_add(1, Ordering::Relaxed);
            }
            self.notify_revoked(key);
            return Ok(None);
        }
        Ok(Some(entry.user))
    }

    /// `PUT /listenKey`: resets the age and keeps the key string stable.
    pub async fn keepalive(&self, user: u64) -> Result<String, ListenKeyError> {
        self.create(user).await
    }

    /// Extends an existing user's key without creating one.
    pub async fn extend(&self, user: u64) -> Result<bool, ListenKeyError> {
        let backend = match &self.backend {
            ListenBackend::Local => return Ok(self.local_extend(user)),
            #[cfg(test)]
            ListenBackend::Unavailable => {
                return Err(self.backend_failure("extend key", "backend unavailable"));
            }
            ListenBackend::Nats(backend) => backend,
        };
        let now = now_ms();
        let index = backend
            .kv
            .get(user_index(user))
            .await
            .map_err(|error| self.backend_failure("read user index", error))?;
        let Some(key) = index.and_then(|bytes| String::from_utf8(bytes.to_vec()).ok()) else {
            return Ok(false);
        };
        let entry = nats_entry(backend, &key)
            .await
            .map_err(|error| self.backend_failure("read key", error))?;
        let Some(entry) = entry else {
            return Ok(false);
        };
        if entry.user != user || entry.expires_ms <= now {
            return Ok(false);
        }
        nats_put(backend, &key, user, now + ttl_ms())
            .await
            .map_err(|error| self.backend_failure("refresh key", error))?;
        nats_put_index(backend, user, &key)
            .await
            .map_err(|error| self.backend_failure("refresh user index", error))?;
        Ok(true)
    }

    /// `DELETE /listenKey`: removes the key and notifies every product's
    /// local sockets so they receive `listenKeyExpired` and close.
    pub async fn delete(&self, user: u64) -> Result<Option<String>, ListenKeyError> {
        let backend = match &self.backend {
            ListenBackend::Local => {
                let key = self.local_delete(user);
                if let Some(key) = &key {
                    self.notify_revoked(key);
                }
                return Ok(key);
            }
            #[cfg(test)]
            ListenBackend::Unavailable => {
                return Err(self.backend_failure("delete key", "backend unavailable"));
            }
            ListenBackend::Nats(backend) => backend,
        };
        let index = backend
            .kv
            .get(user_index(user))
            .await
            .map_err(|error| self.backend_failure("read user index", error))?;
        let Some(key) = index.and_then(|bytes| String::from_utf8(bytes.to_vec()).ok()) else {
            return Ok(None);
        };
        backend
            .kv
            .delete(&key)
            .await
            .map_err(|error| self.backend_failure("delete key", error))?;
        self.notify_revoked(&key);
        backend
            .client
            .publish(
                format!("{}.revoked", backend.bucket),
                bytes::Bytes::from(key.clone()),
            )
            .await
            .map_err(|error| self.backend_failure("publish revocation", error))?;
        backend
            .kv
            .delete(user_index(user))
            .await
            .map_err(|error| self.backend_failure("delete user index", error))?;
        Ok(Some(key))
    }

    pub async fn delete_by_key(&self, key: &str) -> Result<bool, ListenKeyError> {
        match &self.backend {
            ListenBackend::Local => {}
            #[cfg(test)]
            ListenBackend::Unavailable => {
                return Err(self.backend_failure("delete key", "backend unavailable"));
            }
            ListenBackend::Nats(backend) => {
                let entry = nats_entry(backend, key)
                    .await
                    .map_err(|error| self.backend_failure("read key", error))?;
                backend
                    .kv
                    .delete(key)
                    .await
                    .map_err(|error| self.backend_failure("delete key", error))?;
                if let Some(entry) = entry
                    && clear_index_if_matches(backend, entry.user, key)
                        .await
                        .is_err()
                {
                    self.errors.fetch_add(1, Ordering::Relaxed);
                }
                backend
                    .client
                    .publish(
                        format!("{}.revoked", backend.bucket),
                        bytes::Bytes::from(key.to_string()),
                    )
                    .await
                    .map_err(|error| self.backend_failure("publish revocation", error))?;
            }
        }
        self.local_remove(key);
        self.notify_revoked(key);
        Ok(true)
    }

    fn local_create(&self, user: u64) -> String {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.purge_expired();
        if let Some(key) = inner.by_user.get(&user).cloned()
            && let Some(entry) = inner.keys.get_mut(&key)
        {
            entry.expires = Instant::now() + LISTEN_KEY_TTL;
            return key;
        }
        let key = self.random_key();
        inner.by_user.insert(user, key.clone());
        inner.keys.insert(
            key.clone(),
            ListenEntry {
                user,
                expires: Instant::now() + LISTEN_KEY_TTL,
            },
        );
        key
    }

    fn local_validate(&self, key: &str) -> Option<u64> {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let expired = inner
            .keys
            .get(key)
            .is_some_and(|entry| entry.expires <= Instant::now());
        if expired {
            inner.remove(key);
            return None;
        }
        inner.keys.get(key).map(|entry| entry.user)
    }

    fn local_extend(&self, user: u64) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.purge_expired();
        let Some(key) = inner.by_user.get(&user).cloned() else {
            return false;
        };
        let Some(entry) = inner.keys.get_mut(&key) else {
            return false;
        };
        entry.expires = Instant::now() + LISTEN_KEY_TTL;
        true
    }

    fn local_delete(&self, user: u64) -> Option<String> {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.purge_expired();
        let key = inner.by_user.remove(&user)?;
        inner.keys.remove(&key);
        Some(key)
    }

    fn local_remove(&self, key: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.remove(key);
    }

    fn random_key(&self) -> String {
        let mut bytes = [0u8; 16];
        if getrandom::fill(&mut bytes).is_err() {
            let nonce = self.next.fetch_add(1, Ordering::Relaxed);
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |value| value.as_nanos());
            let hash = blake3::hash(format!("{now}:{nonce}:{}", std::process::id()).as_bytes());
            bytes.copy_from_slice(&hash.as_bytes()[..16]);
        }
        hex::encode(bytes)
    }
}

async fn nats_entry(backend: &NatsKeyBackend, key: &str) -> Result<Option<KeyEntry>, String> {
    let bytes = backend
        .kv
        .get(key)
        .await
        .map_err(|error| error.to_string())?;
    Ok(bytes.and_then(|bytes| serde_json::from_slice(&bytes).ok()))
}

async fn nats_put(
    backend: &NatsKeyBackend,
    key: &str,
    user: u64,
    expires_ms: u64,
) -> Result<(), String> {
    let body = serde_json::to_vec(&KeyEntry { user, expires_ms }).map_err(|e| e.to_string())?;
    backend
        .kv
        .put(key, bytes::Bytes::from(body))
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
}

async fn nats_put_index(backend: &NatsKeyBackend, user: u64, key: &str) -> Result<(), String> {
    backend
        .kv
        .put(user_index(user), bytes::Bytes::from(key.to_string()))
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Deletes a user's index only when it still maps the user to `key`.
async fn clear_index_if_matches(
    backend: &NatsKeyBackend,
    user: u64,
    key: &str,
) -> Result<(), String> {
    let index_key = user_index(user);
    let current = backend
        .kv
        .get(&index_key)
        .await
        .map_err(|error| error.to_string())?;
    if current.as_deref() != Some(key.as_bytes()) {
        return Ok(());
    }
    backend
        .kv
        .delete(&index_key)
        .await
        .map_err(|error| error.to_string())?;
    Ok(())
}

/// Retryable error response for a failed shared listen-key store operation.
pub(crate) fn listen_key_store_error_response(_error: &ListenKeyError) -> HttpResponse {
    crate::error::simple_error_response(
        actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
        -1001,
        "listen_key_store_unavailable",
        "shared listen-key store is unavailable; retry shortly",
    )
}

fn ttl_ms() -> u64 {
    LISTEN_KEY_TTL.as_millis() as u64
}

impl Default for ListenKeyStore {
    fn default() -> Self {
        Self::new()
    }
}

impl ListenStoreInner {
    fn purge_expired(&mut self) {
        let now = Instant::now();
        let expired: Vec<String> = self
            .keys
            .iter()
            .filter(|(_, entry)| entry.expires <= now)
            .map(|(key, _)| key.clone())
            .collect();
        for key in expired {
            self.remove(&key);
        }
    }

    fn remove(&mut self, key: &str) {
        if let Some(entry) = self.keys.remove(key)
            && self.by_user.get(&entry.user) == Some(&key.to_string())
        {
            self.by_user.remove(&entry.user);
        }
    }
}

struct Connection {
    id: u64,
    key: String,
    tx: mpsc::Sender<String>,
    /// Out-of-band close signal so a full frame queue or a drain still
    /// delivers the exact close code (1012/1000/1013) instead of falling
    /// back to a generic close.
    close: watch::Sender<Option<(u16, String)>>,
}

/// Receivers for one registered options private socket.
pub struct OptionsSocketInbox {
    pub frames: mpsc::Receiver<String>,
    pub close: watch::Receiver<Option<(u16, String)>>,
}

#[derive(Default)]
struct HubInner {
    by_user: HashMap<u64, Vec<Connection>>,
}

/// Per-replica connection registry. The ledger feed is shared; fan-out is
/// local and never blocks the feed on a slow socket.
#[derive(Default)]
pub struct OptionsWsHub {
    inner: Mutex<HubInner>,
    next: AtomicU64,
}

impl OptionsWsHub {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HubInner::default()),
            next: AtomicU64::new(1),
        }
    }

    pub fn register(&self, user: u64, key: String) -> (u64, OptionsSocketInbox) {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, frames) = mpsc::channel(PRIVATE_MAX_QUEUE);
        let (close, close_rx) = watch::channel(None);
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner
            .by_user
            .entry(user)
            .or_default()
            .push(Connection { id, key, tx, close });
        (
            id,
            OptionsSocketInbox {
                frames,
                close: close_rx,
            },
        )
    }

    pub fn unregister(&self, user: u64, id: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let mut empty = false;
        if let Some(list) = inner.by_user.get_mut(&user) {
            list.retain(|connection| connection.id != id);
            empty = list.is_empty();
        }
        if empty {
            inner.by_user.remove(&user);
        }
    }

    pub fn connection_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .by_user
            .values()
            .map(Vec::len)
            .sum()
    }

    pub fn has_user(&self, user: u64) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .by_user
            .get(&user)
            .is_some_and(|list| !list.is_empty())
    }

    /// Enqueues one message for every socket of a user. A full queue drops the
    /// connection (the socket task sees a closed channel and closes it), so the
    /// ledger feed never waits for a slow consumer.
    pub fn send(&self, user: u64, message: String) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Some(list) = inner.by_user.get_mut(&user) else {
            return;
        };
        let mut failed = Vec::new();
        for connection in list.iter() {
            if connection.tx.try_send(message.clone()).is_err() {
                let _ = connection
                    .close
                    .send(Some((1013, "slow consumer".to_string())));
                failed.push(connection.id);
            }
        }
        if !failed.is_empty() {
            list.retain(|connection| !failed.contains(&connection.id));
        }
        if list.is_empty() {
            inner.by_user.remove(&user);
        }
    }

    pub fn close_key(&self, key: &str, code: u16, reason: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        for (user, list) in inner.by_user.iter_mut() {
            list.retain(|connection| {
                if connection.key == key {
                    let _ = connection.tx.try_send(
                        json!({
                            "e": "listenKeyExpired",
                            "E": now_ms(),
                            "u": *user,
                            "reason": reason,
                        })
                        .to_string(),
                    );
                    let _ = connection.close.send(Some((code, reason.to_string())));
                    false
                } else {
                    true
                }
            });
        }
        inner.by_user.retain(|_, list| !list.is_empty());
    }

    pub fn close_all(&self, code: u16, reason: &str) -> usize {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let mut closed = 0usize;
        for list in inner.by_user.values() {
            for connection in list {
                let _ = connection.close.send(Some((code, reason.to_string())));
                closed += 1;
            }
        }
        inner.by_user.clear();
        closed
    }
}

/// Shared private-stream state: the ledger client, key store and local hub.
pub struct OptionsPrivateState {
    app: web::Data<DemoApp>,
    listen_keys: Arc<ListenKeyStore>,
    hub: Arc<OptionsWsHub>,
    ledger: Option<OptionLedgerClient>,
    pricer: Option<PricerClient>,
    underlying_id: u32,
    underlying_code: String,
    default_contract: u32,
    risk_levels: Mutex<HashMap<u64, String>>,
    /// Last overview sent to a connected user. An event pushes only the
    /// changed sections against this state; a reconnect gets a full
    /// `SNAPSHOT`. This replaces the old periodic full-snapshot task.
    last_overview: Mutex<HashMap<u64, UserOverviewView>>,
    /// Bounded per-user recent frames for reconnect cursor replay (#63f).
    replay: Mutex<HashMap<u64, ReplayRing>>,
    next_frame: AtomicU64,
    max_connections: usize,
    feed_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

/// Starts the single shared options ledger feed the first time a private
/// options socket is admitted. Idle replicas (no options sockets) never poll
/// the ledger feed; the first connection's snapshot is read directly and
/// subsequent changes arrive on the feed.
pub(crate) fn ensure_feed_started(state: &web::Data<OptionsPrivateState>) {
    let mut guard = state
        .feed_task
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.as_ref().is_some_and(|handle| !handle.is_finished()) {
        return;
    }
    let Some(client) = state.ledger.clone() else {
        return;
    };
    let feed = state.clone();
    *guard = Some(tokio::spawn(async move {
        feed_loop(feed, client).await;
    }));
}

impl OptionsPrivateState {
    /// Builds the state. The single ledger feed task is started lazily when
    /// the first options private socket connects (`ensure_feed_started`), so
    /// an idle replica does not hold a ledger stream while it has no sockets.
    pub async fn start(
        app: web::Data<DemoApp>,
        listen_keys: Arc<ListenKeyStore>,
        max_connections: usize,
    ) -> web::Data<Self> {
        let backend = app
            .targets()
            .into_iter()
            .find(|backend| backend.options().is_some());
        let ledger = backend
            .as_ref()
            .and_then(|backend| backend.options())
            .map(|options| options.client().clone());
        let pricer = backend
            .as_ref()
            .and_then(|backend| backend.options())
            .and_then(|options| options.pricer_client());
        let underlying_code = backend
            .as_ref()
            .map(|backend| underlying_base(backend.options_underlying()))
            .unwrap_or_else(|| "OPTIONS".to_string());
        let underlying_id = match backend.as_ref().and_then(|backend| backend.options()) {
            Some(options) => options.underlying_id().await.unwrap_or(0),
            None => 0,
        };
        let default_contract = backend
            .as_ref()
            .and_then(|backend| backend.options())
            .map(|options| options.contract_id())
            .unwrap_or(0);
        let state = web::Data::new(Self {
            app: app.clone(),
            listen_keys,
            hub: Arc::new(OptionsWsHub::new()),
            ledger,
            pricer,
            underlying_id,
            underlying_code,
            default_contract,
            risk_levels: Mutex::new(HashMap::new()),
            last_overview: Mutex::new(HashMap::new()),
            replay: Mutex::new(HashMap::new()),
            next_frame: AtomicU64::new(1),
            max_connections: max_connections.max(1),
            feed_task: Mutex::new(None),
        });
        let hub = state.hub.clone();
        state.listen_keys.on_revoke(Arc::new(move |key| {
            hub.close_key(key, 1000, "listen key deleted");
        }));
        state
    }

    /// Cancels the shared options ledger feed task during graceful shutdown.
    pub fn shutdown(&self) {
        if let Some(handle) = self
            .feed_task
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            handle.abort();
        }
    }

    /// Closes every options private socket with a reconnectable code during
    /// graceful drain. Unlike revocation this does not emit `listenKeyExpired`.
    pub fn close_all_for_drain(&self) -> usize {
        self.hub.close_all(1012, "server draining; reconnect")
    }

    fn note_replay_floor(&self, user: u64, seq: u64) {
        let mut replay = self
            .replay
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if replay.len() >= REPLAY_USER_LIMIT && !replay.contains_key(&user) {
            let active: HashSet<u64> = replay
                .keys()
                .copied()
                .filter(|candidate| self.hub.has_user(*candidate))
                .collect();
            if let Some(candidate) = replay
                .keys()
                .copied()
                .find(|candidate| !active.contains(candidate))
            {
                replay.remove(&candidate);
            }
        }
        let ring = replay.entry(user).or_insert_with(|| ReplayRing {
            floor_seq: seq,
            latest_seq: seq,
            frames: VecDeque::new(),
        });
        ring.floor_seq = ring.floor_seq.min(seq);
        ring.latest_seq = ring.latest_seq.max(seq);
    }

    fn reset_replay(&self, user: u64, seq: u64) {
        let mut replay = self
            .replay
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        replay.insert(
            user,
            ReplayRing {
                floor_seq: seq,
                latest_seq: seq,
                frames: VecDeque::new(),
            },
        );
    }

    fn record_replay_frame(&self, user: u64, seq: u64, frame: &str) {
        let mut replay = self
            .replay
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let ring = replay.entry(user).or_insert_with(|| ReplayRing {
            floor_seq: seq,
            latest_seq: seq,
            frames: VecDeque::new(),
        });
        ring.latest_seq = ring.latest_seq.max(seq);
        ring.frames.push_back((seq, frame.to_string()));
        while ring.frames.len() > REPLAY_FRAME_LIMIT {
            if let Some((dropped_seq, _)) = ring.frames.pop_front() {
                ring.floor_seq = ring.floor_seq.max(dropped_seq);
            }
        }
    }

    fn replay_frames(&self, user: u64, cursor: u64, snapshot_seq: u64) -> Result<Vec<String>, ()> {
        let replay = self
            .replay
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(ring) = replay.get(&user) else {
            return Err(());
        };
        if cursor < ring.floor_seq || cursor > ring.latest_seq {
            return Err(());
        }
        Ok(ring
            .frames
            .iter()
            .filter(|(seq, _)| *seq > cursor && *seq <= snapshot_seq)
            .map(|(_, frame)| frame.clone())
            .collect())
    }

    fn risk_level(&self, overview: &UserOverviewView) -> String {
        match overview.risk.as_ref() {
            Some(risk)
                if risk.liquidation_health > Fixed::ZERO
                    && risk.health <= risk.liquidation_health =>
            {
                "LIQUIDATION".to_string()
            }
            Some(risk) if risk.close_only => "MARGIN_CALL".to_string(),
            _ => "NORMAL".to_string(),
        }
    }

    fn greek_update(
        &self,
        user: u64,
        overview: &UserOverviewView,
        mark: &PricerMark,
        seq: u64,
    ) -> Option<Value> {
        let mut delta = Fixed::ZERO;
        let mut gamma = Fixed::ZERO;
        let mut theta = Fixed::ZERO;
        let mut vega = Fixed::ZERO;
        let mut rho = Fixed::ZERO;
        let mut held = 0u32;
        for position in &overview.positions {
            let Some(entry) = mark
                .marks
                .iter()
                .find(|entry| entry.contract == position.contract.contract_id)
            else {
                continue;
            };
            let size = position.position.size;
            delta += entry.delta * size;
            gamma += entry.gamma * size;
            theta += entry.theta * size;
            vega += entry.vega * size;
            rho += entry.rho * size;
            held += 1;
        }
        if held == 0 {
            return None;
        }
        Some(json!({
            "e": "GREEK_UPDATE",
            "E": now_ms(),
            "u": user,
            "seq": seq,
            "underlying": self.underlying_code,
            "delta": delta,
            "gamma": gamma,
            "theta": theta,
            "vega": vega,
            "rho": rho,
            "markTsMs": mark.ts_ms,
            "healthy": mark.healthy,
        }))
    }

    async fn overview(&self, user: u64) -> Option<UserOverviewView> {
        let client = self.ledger.as_ref()?;
        client
            .user_overview(
                user,
                0,
                PRIVATE_OVERVIEW_ORDER_LIMIT,
                PRIVATE_OVERVIEW_TRANSFER_LIMIT,
            )
            .await
            .ok()
    }

    fn snapshot(&self, overview: &UserOverviewView) -> Value {
        let mut value = serde_json::to_value(overview).unwrap_or_else(|_| json!({}));
        if let Some(object) = value.as_object_mut() {
            object.insert("e".to_string(), json!("SNAPSHOT"));
            object.insert("E".to_string(), json!(now_ms()));
        }
        value
    }

    fn remember_overview(&self, user: u64, overview: &UserOverviewView) {
        let mut last = self
            .last_overview
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if last
            .get(&user)
            .is_some_and(|previous| previous.seq > overview.seq)
        {
            return;
        }
        last.insert(user, overview.clone());
    }

    /// Drops the cached diff source once the user's last socket closes, so a
    /// long-lived BFF does not retain every user that ever connected.
    fn forget_if_idle(&self, user: u64) {
        if self.hub.has_user(user) {
            return;
        }
        self.last_overview
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&user);
        self.risk_levels
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&user);
    }

    /// Diff against the last frame sent to this user. Sections that did not
    /// change are omitted; removed positions/orders are sent as ids so a
    /// cancel or a closed position does not require a full overview.
    fn overview_patch(previous: &UserOverviewView, overview: &UserOverviewView) -> Option<Value> {
        let mut changed = false;
        let mut patch = serde_json::Map::new();
        if previous.account != overview.account {
            patch.insert(
                "account".to_string(),
                serde_json::to_value(overview.account).ok()?,
            );
            changed = true;
        }
        if previous.risk != overview.risk {
            patch.insert(
                "risk".to_string(),
                serde_json::to_value(overview.risk).ok()?,
            );
            changed = true;
        }

        let previous_positions: HashMap<u32, &OptionPositionView> = previous
            .positions
            .iter()
            .map(|position| (position.contract.contract_id, position))
            .collect();
        let current_positions: HashMap<u32, &OptionPositionView> = overview
            .positions
            .iter()
            .map(|position| (position.contract.contract_id, position))
            .collect();
        let positions: Vec<&OptionPositionView> = current_positions
            .iter()
            .filter(|(contract, position)| {
                previous_positions.get(contract).copied() != Some(*position)
            })
            .map(|(_, position)| *position)
            .collect();
        let removed_positions: Vec<u32> = previous_positions
            .keys()
            .filter(|contract| !current_positions.contains_key(contract))
            .copied()
            .collect();
        if !positions.is_empty() {
            patch.insert(
                "positions".to_string(),
                serde_json::to_value(positions).ok()?,
            );
            changed = true;
        }
        if !removed_positions.is_empty() {
            patch.insert(
                "removedPositions".to_string(),
                serde_json::to_value(removed_positions).ok()?,
            );
            changed = true;
        }

        let previous_orders: HashMap<u128, &OrderView> = previous
            .orders
            .iter()
            .map(|order| (order.order.id, order))
            .collect();
        let current_orders: HashMap<u128, &OrderView> = overview
            .orders
            .iter()
            .map(|order| (order.order.id, order))
            .collect();
        let orders: Vec<&OrderView> = current_orders
            .iter()
            .filter(|(id, order)| previous_orders.get(id).copied() != Some(*order))
            .map(|(_, order)| *order)
            .collect();
        let removed_orders: Vec<String> = previous_orders
            .keys()
            .filter(|id| !current_orders.contains_key(id))
            .map(u128::to_string)
            .collect();
        if !orders.is_empty() {
            patch.insert("orders".to_string(), serde_json::to_value(orders).ok()?);
            changed = true;
        }
        if !removed_orders.is_empty() {
            patch.insert(
                "removedOrders".to_string(),
                serde_json::to_value(removed_orders).ok()?,
            );
            changed = true;
        }

        let previous_transfers: HashMap<&str, &BridgeTransferView> = previous
            .transfers
            .iter()
            .map(|transfer| (transfer.transfer_id.as_str(), transfer))
            .collect();
        let current_transfers: HashMap<&str, &BridgeTransferView> = overview
            .transfers
            .iter()
            .map(|transfer| (transfer.transfer_id.as_str(), transfer))
            .collect();
        let transfers: Vec<&BridgeTransferView> = current_transfers
            .iter()
            .filter(|(id, transfer)| previous_transfers.get(*id).copied() != Some(**transfer))
            .map(|(_, transfer)| *transfer)
            .collect();
        let removed_transfers: Vec<String> = previous_transfers
            .keys()
            .filter(|id| !current_transfers.contains_key(*id))
            .map(|id| id.to_string())
            .collect();
        if !transfers.is_empty() {
            patch.insert(
                "transfers".to_string(),
                serde_json::to_value(transfers).ok()?,
            );
            changed = true;
        }
        if !removed_transfers.is_empty() {
            patch.insert(
                "removedTransfers".to_string(),
                serde_json::to_value(removed_transfers).ok()?,
            );
            changed = true;
        }

        let previous_settlements: HashMap<u32, &OptionSettlement> = previous
            .settlements
            .iter()
            .map(|settlement| (settlement.contract, settlement))
            .collect();
        let current_settlements: HashMap<u32, &OptionSettlement> = overview
            .settlements
            .iter()
            .map(|settlement| (settlement.contract, settlement))
            .collect();
        let settlements: Vec<&OptionSettlement> = current_settlements
            .iter()
            .filter(|(contract, settlement)| {
                previous_settlements.get(contract).copied() != Some(*settlement)
            })
            .map(|(_, settlement)| *settlement)
            .collect();
        let removed_settlements: Vec<u32> = previous_settlements
            .keys()
            .filter(|contract| !current_settlements.contains_key(contract))
            .copied()
            .collect();
        if !settlements.is_empty() {
            patch.insert(
                "settlements".to_string(),
                serde_json::to_value(settlements).ok()?,
            );
            changed = true;
        }
        if !removed_settlements.is_empty() {
            patch.insert(
                "removedSettlements".to_string(),
                serde_json::to_value(removed_settlements).ok()?,
            );
            changed = true;
        }

        if !changed {
            return None;
        }
        patch.insert("e".to_string(), json!("OVERVIEW_PATCH"));
        patch.insert("E".to_string(), json!(now_ms()));
        patch.insert("u".to_string(), json!(overview.user));
        patch.insert("seq".to_string(), json!(overview.seq));
        Some(Value::Object(patch))
    }

    fn account_update(
        &self,
        overview: &UserOverviewView,
        changed: &HashSet<u32>,
        seq: u64,
    ) -> Value {
        let total = overview.account.available + overview.account.held;
        let balances = vec![json!({
            "a": "USD",
            "wb": total,
            "cw": overview.account.available,
            "bc": 0,
        })];
        let positions: Vec<Value> = overview
            .positions
            .iter()
            .filter(|position| changed.contains(&position.contract.contract_id))
            .map(|position| {
                let projected = project_position(position, position.contract.contract_multiplier);
                let symbol = self
                    .backend_for_contract(position.contract.contract_id)
                    .map(|backend| {
                        option_api_symbol(backend.options_underlying(), &position.contract)
                    })
                    .unwrap_or_else(|| position.contract.contract_id.to_string());
                json!({
                    "s": symbol,
                    "pa": position.position.size,
                    "ep": position.position.entry_price,
                    "up": projected.unrealized,
                    "mt": "isolated",
                    "iw": position.position.margin,
                    "ps": if position.position.size >= matchengine_raft::order_book::Fixed::ZERO {
                        "LONG"
                    } else {
                        "SHORT"
                    },
                })
            })
            .collect();
        json!({
            "e": "ACCOUNT_UPDATE",
            "E": now_ms(),
            "T": now_ms(),
            "u": overview.user,
            "seq": seq,
            "a": {
                "m": "ORDER",
                "B": balances,
                "P": positions,
            },
        })
    }

    fn backend_for_contract(&self, contract: u32) -> Option<std::sync::Arc<EngineBackend>> {
        self.app.targets().into_iter().find(|backend| {
            backend
                .options()
                .is_some_and(|options| options.contract_id() == contract)
        })
    }

    async fn order_trade_update(
        &self,
        event: &OptionUserEvent,
        overview: &UserOverviewView,
        fetched: &HashMap<u128, OrderView>,
        seq: u64,
    ) -> Option<Value> {
        let order_id = event.order_id?;
        let view = match overview
            .orders
            .iter()
            .find(|view| view.order.id == order_id)
            .cloned()
            .or_else(|| fetched.get(&order_id).cloned())
        {
            Some(view) => view,
            None => self.ledger.as_ref()?.order(order_id).await.ok().flatten()?,
        };
        let backend = self.backend_for_contract(event.contract)?;
        let options = backend.options()?;
        let spec: OptionContractSpec = options.contract().await.ok()?;
        let mut order = order_projection(&view, &spec, backend.as_ref());
        let state = view.order.state;
        let (execution, status) = match event.kind {
            OptionUserEventKind::Fill => (
                "TRADE",
                if state == OrderState::Filled {
                    "FILLED"
                } else {
                    "PARTIALLY_FILLED"
                },
            ),
            _ => {
                let execution = if state == OrderState::Cancelled {
                    "CANCELED"
                } else if state == OrderState::Expired {
                    "EXPIRED"
                } else if state == OrderState::Rejected {
                    "REJECTED"
                } else if view.order.pending_amend.is_some() {
                    "AMENDMENT"
                } else {
                    "NEW"
                };
                (execution, binance_status(state))
            }
        };
        let fill = event.fill;
        let side = fill.map_or(view.order.side, |fill| fill.side);
        let fee = fill.map_or(matchengine_raft::order_book::Fixed::ZERO, |fill| {
            if side == view.order.side {
                fill.taker_fee
            } else {
                fill.maker_fee
            }
        });
        if let Some(pending) = view.order.pending_amend
            && execution == "AMENDMENT"
            && let Some(object) = order.as_object_mut()
        {
            object.insert("price".to_string(), json!(pending.new_price));
            object.insert("quantity".to_string(), json!(pending.new_volume));
        }
        if let Some(object) = order.as_object_mut() {
            object.insert("x".to_string(), json!(execution));
            object.insert("X".to_string(), json!(status));
            object.insert(
                "l".to_string(),
                json!(
                    fill.map_or(matchengine_raft::order_book::Fixed::ZERO, |fill| fill
                        .volume)
                ),
            );
            object.insert(
                "L".to_string(),
                json!(fill.map_or(matchengine_raft::order_book::Fixed::ZERO, |fill| fill.price)),
            );
            object.insert("z".to_string(), json!(view.order.filled_volume));
            object.insert("n".to_string(), json!(fee));
            object.insert("N".to_string(), json!("USD"));
            object.insert(
                "t".to_string(),
                json!(fill.map_or(0, |fill| {
                    fill.event_id
                        .log_index
                        .saturating_mul(1_000)
                        .saturating_add(u64::from(fill.event_id.ordinal))
                })),
            );
            object.insert("T".to_string(), json!(now_ms()));
            object.insert("seq".to_string(), json!(seq));
        }
        let intent_id = order
            .get("intentId")
            .cloned()
            .unwrap_or_else(|| json!(order_id.to_string()));
        let client_order_id = order
            .get("clientOrderId")
            .cloned()
            .unwrap_or_else(|| json!(String::new()));
        let event_id = fill
            .map(|fill| format!("{}:{}", fill.event_id.log_index, fill.event_id.ordinal))
            .unwrap_or_else(|| format!("seq:{seq}"));
        Some(json!({
            "e": "ORDER_TRADE_UPDATE",
            "E": now_ms(),
            "T": now_ms(),
            "u": event.user,
            "seq": seq,
            "clientOrderId": client_order_id,
            "intentId": intent_id,
            "eventId": event_id,
            "o": order,
        }))
    }
}

/// Merge one per-contract `UserStateView` into the user's cached overview.
/// Account, positions and transfers are ledger-wide; settlement and risk are
/// updated for the requested contract.
fn merge_user_state(overview: &mut UserOverviewView, state: UserStateView) {
    let contract = state.contract;
    overview.account = state.account;
    overview.positions = state.positions;
    overview.transfers = state.transfers;
    overview.settlements.retain(|row| row.contract != contract);
    if let Some(record) = state.settlement {
        overview.settlements.push(record);
        overview.settlements.sort_by_key(|row| row.contract);
    }
    let first_contract = overview
        .positions
        .iter()
        .map(|row| row.contract.contract_id)
        .min();
    if overview.positions.is_empty() {
        overview.risk = None;
    } else if first_contract == Some(contract) {
        overview.risk = state.margin;
    }
    overview.seq = overview.seq.max(state.seq);
}

/// Upsert fetched order rows into the bounded recent-order window.
fn merge_order_rows(orders: &mut Vec<OrderView>, updates: Vec<OrderView>, limit: usize) {
    let mut by_id: HashMap<u128, OrderView> =
        orders.drain(..).map(|view| (view.order.id, view)).collect();
    for view in updates {
        by_id.insert(view.order.id, view);
    }
    let mut merged: Vec<OrderView> = by_id.into_values().collect();
    merged.sort_by(|left, right| {
        right
            .order
            .created_seq
            .cmp(&left.order.created_seq)
            .then_with(|| right.order.id.cmp(&left.order.id))
    });
    merged.truncate(limit.max(1));
    *orders = merged;
}

fn binance_status(state: OrderState) -> &'static str {
    match state {
        OrderState::PendingSubmit | OrderState::Open => "NEW",
        OrderState::PartiallyFilled => "PARTIALLY_FILLED",
        OrderState::Filled => "FILLED",
        OrderState::Cancelled => "CANCELED",
        OrderState::Rejected => "REJECTED",
        OrderState::Expired | OrderState::Unknown => "EXPIRED",
    }
}

async fn feed_loop(state: web::Data<OptionsPrivateState>, client: OptionLedgerClient) {
    let mut after_seq = 0u64;
    let mut backoff = Backoff::new(Duration::from_millis(500), Duration::from_secs(5));
    let mut failures = FailureLog::new(Duration::from_secs(30));
    loop {
        match client.stream_user_events(after_seq, 0, 0).await {
            Ok(mut stream) => {
                let opened_at = Instant::now();
                let mut delivered = false;
                while let Ok(Some(batch)) = stream.message().await {
                    delivered = true;
                    if batch.resync {
                        state
                            .hub
                            .close_all(1012, "ledger resync; reconnect and REST-resync");
                        state
                            .last_overview
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .clear();
                        after_seq = 0;
                        break;
                    }
                    after_seq = batch.seq;
                    let events: Vec<OptionUserEvent> =
                        decode_value(&batch.payload).unwrap_or_default();
                    if events.is_empty() {
                        continue;
                    }
                    dispatch_batch(&state, &client, events, batch.seq).await;
                }
                if delivered || opened_at.elapsed() >= Duration::from_secs(5) {
                    if let Some(recovered) = failures.succeed() {
                        eprintln!(
                            "options private stream: ledger feed recovered after {} attempt(s) ({} ms, {} suppressed)",
                            recovered.attempts, recovered.elapsed_ms, recovered.suppressed
                        );
                    }
                    backoff.reset();
                } else if let Some(notice) = failures.fail() {
                    eprintln!(
                        "options private stream: ledger feed closed; reconnecting (attempts={}, elapsed_ms={}, suppressed={})",
                        notice.attempts, notice.elapsed_ms, notice.suppressed
                    );
                }
            }
            Err(error) => {
                if let Some(notice) = failures.fail() {
                    eprintln!(
                        "options private stream: ledger feed unavailable: {error} (attempts={}, elapsed_ms={}, suppressed={})",
                        notice.attempts, notice.elapsed_ms, notice.suppressed
                    );
                }
            }
        }
        tokio::time::sleep(backoff.next_delay()).await;
    }
}

/// Pushes a per-user change frame. The full ledger-wide `SNAPSHOT` is sent
/// once on connect/resync; afterwards only the sections that differ from the
/// previous overview are pushed.
async fn dispatch_batch(
    state: &OptionsPrivateState,
    client: &OptionLedgerClient,
    events: Vec<OptionUserEvent>,
    seq: u64,
) {
    let replay_users: HashSet<u64> = state
        .replay
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .keys()
        .copied()
        .collect();
    let mut by_user: HashMap<u64, Vec<OptionUserEvent>> = HashMap::new();
    for event in events {
        if state.hub.has_user(event.user) || replay_users.contains(&event.user) {
            by_user.entry(event.user).or_default().push(event);
        }
    }
    let mark = match (&state.pricer, state.underlying_id) {
        (Some(pricer), underlying) if underlying != 0 => pricer.mark(underlying).await.ok(),
        _ => None,
    };
    for (user, events) in by_user {
        let previous = state
            .last_overview
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&user);
        let mut overview = match previous.clone() {
            Some(previous) => previous,
            None => {
                let Ok(full) = client
                    .user_overview_after(
                        user,
                        0,
                        PRIVATE_OVERVIEW_ORDER_LIMIT,
                        PRIVATE_OVERVIEW_TRANSFER_LIMIT,
                        seq,
                    )
                    .await
                else {
                    continue;
                };
                full
            }
        };

        // Use per-contract state reads for normal order/fill updates; fall
        // back to the ledger-wide overview only when a targeted read fails
        // (a detected gap/reconnect). This avoids reading up to 200 orders
        // and 64 transfers for every affected user on every applied batch.
        let mut contracts: HashSet<u32> = events
            .iter()
            .filter_map(|event| (event.contract != 0).then_some(event.contract))
            .collect();
        if let Some(first) = overview
            .positions
            .iter()
            .map(|row| row.contract.contract_id)
            .min()
        {
            // `UserOverviewView.risk` summarises the smallest open-contract
            // position; include it so a cash change updates that risk view too.
            contracts.insert(first);
        }
        if contracts.is_empty() && state.default_contract != 0 {
            contracts.insert(state.default_contract);
        }
        let mut targeted_ok = true;
        let mut fetched_contracts = HashSet::new();
        for contract in contracts {
            match client
                .user_state_after(
                    user,
                    overview.asset,
                    contract,
                    PRIVATE_OVERVIEW_TRANSFER_LIMIT,
                    seq,
                )
                .await
            {
                Ok(view) => {
                    fetched_contracts.insert(contract);
                    merge_user_state(&mut overview, view);
                }
                Err(_) => {
                    targeted_ok = false;
                    break;
                }
            }
        }
        if targeted_ok
            && let Some(first) = overview
                .positions
                .iter()
                .map(|row| row.contract.contract_id)
                .min()
            && !fetched_contracts.contains(&first)
        {
            match client
                .user_state_after(
                    user,
                    overview.asset,
                    first,
                    PRIVATE_OVERVIEW_TRANSFER_LIMIT,
                    seq,
                )
                .await
            {
                Ok(view) => merge_user_state(&mut overview, view),
                Err(_) => targeted_ok = false,
            }
        }
        if !targeted_ok {
            let Ok(full) = client
                .user_overview_after(
                    user,
                    0,
                    PRIVATE_OVERVIEW_ORDER_LIMIT,
                    PRIVATE_OVERVIEW_TRANSFER_LIMIT,
                    seq,
                )
                .await
            else {
                continue;
            };
            overview = full;
        }

        let mut order_ids = Vec::new();
        let mut seen_orders = HashSet::new();
        for event in &events {
            if let Some(order_id) = event.order_id
                && seen_orders.insert(order_id)
            {
                order_ids.push(order_id);
            }
        }
        let mut fetched_orders = HashMap::new();
        if !order_ids.is_empty()
            && let Ok(views) = client.orders_after(&order_ids, seq).await
        {
            let mut updates = Vec::new();
            for view in views.into_iter().flatten() {
                fetched_orders.insert(view.order.id, view.clone());
                updates.push(view);
            }
            merge_order_rows(&mut overview.orders, updates, PRIVATE_OVERVIEW_ORDER_LIMIT);
        }
        overview.seq = overview.seq.max(seq);

        // One diff per user per applied batch. A reconnect gets a full
        // SNAPSHOT from the handshake; afterwards only changed sections are
        // pushed, so a fill or cancel does not resend the order window.
        let frame = match previous.as_ref() {
            Some(previous) => OptionsPrivateState::overview_patch(previous, &overview),
            None => Some(state.snapshot(&overview)),
        };
        state
            .last_overview
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(user, overview.clone());
        state.note_replay_floor(user, seq);
        if let Some(frame) = frame {
            send_user_frame(state, user, seq, frame.to_string());
        }

        let changed_contracts: HashSet<u32> = events.iter().map(|event| event.contract).collect();
        for event in &events {
            if event.order_id.is_some()
                && matches!(
                    event.kind,
                    OptionUserEventKind::OrderChanged | OptionUserEventKind::Fill
                )
                && let Some(message) = state
                    .order_trade_update(event, &overview, &fetched_orders, seq)
                    .await
            {
                send_user_frame(state, user, seq, message.to_string());
            }
        }
        send_user_frame(
            state,
            user,
            seq,
            state
                .account_update(&overview, &changed_contracts, seq)
                .to_string(),
        );
        if let Some(mark) = &mark
            && let Some(update) = state.greek_update(user, &overview, mark, seq)
        {
            send_user_frame(state, user, seq, update.to_string());
        }
        let level = state.risk_level(&overview);
        let changed = {
            let mut levels = state
                .risk_levels
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if levels.get(&user) == Some(&level) {
                false
            } else {
                levels.insert(user, level.clone());
                true
            }
        };
        if changed {
            let risk = overview.risk.as_ref();
            send_user_frame(
                state,
                user,
                seq,
                json!({
                    "e": "RISK_LEVEL_CHANGE",
                    "E": now_ms(),
                    "u": user,
                    "seq": seq,
                    "level": level,
                    "health": risk.map_or(Fixed::ZERO, |risk| risk.health),
                    "marginEquity": risk.map_or(Fixed::ZERO, |risk| risk.margin_equity),
                    "initialMargin": risk.map_or(Fixed::ZERO, |risk| risk.initial_margin),
                    "maintenanceMargin": risk.map_or(Fixed::ZERO, |risk| risk.maintenance_margin),
                    "closeOnly": risk.is_some_and(|risk| risk.close_only),
                })
                .to_string(),
            );
        }
    }
}

fn frame_fid(frame: &str) -> Option<u64> {
    serde_json::from_str::<Value>(frame)
        .ok()
        .and_then(|value| value.get("fid").and_then(Value::as_u64))
}

impl OptionsPrivateState {
    fn send_user_frame(&self, user: u64, seq: u64, frame: String) {
        let fid = self.next_frame.fetch_add(1, Ordering::Relaxed);
        let text = match serde_json::from_str::<Value>(&frame) {
            Ok(mut value) => {
                if let Some(object) = value.as_object_mut() {
                    object.insert("seq".to_string(), json!(seq));
                    object.insert("fid".to_string(), json!(fid));
                }
                serde_json::to_string(&value).unwrap_or(frame)
            }
            Err(_) => frame,
        };
        self.record_replay_frame(user, seq, &text);
        self.hub.send(user, text);
    }
}

fn send_user_frame(state: &OptionsPrivateState, user: u64, seq: u64, frame: String) {
    state.send_user_frame(user, seq, frame);
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |value| value.as_millis() as u64)
}

#[derive(Deserialize)]
pub struct KeyQuery {
    #[serde(rename = "listenKey")]
    pub listen_key: Option<String>,
    #[serde(rename = "userId")]
    pub user_id: Option<u64>,
}

#[derive(Deserialize)]
pub struct CreateKeyBody {
    #[serde(rename = "userId")]
    pub user_id: u64,
}

pub(crate) fn same_origin(request: &HttpRequest) -> bool {
    let Some(origin) = request.headers().get("origin") else {
        return true;
    };
    let origin = origin.to_str().unwrap_or_default();
    matchengine_service::origin_matches_host(origin, request.connection_info().host())
}

/// Shared options private stream worker used by both product aliases
/// (`/private/stream` and `/api/v1/private/stream?target=<option>`).
pub(crate) async fn serve_options_stream(
    request: HttpRequest,
    body: web::Payload,
    state: web::Data<OptionsPrivateState>,
    limiter: web::Data<PrivateSocketLimiter>,
    listen_key: Option<String>,
    after_seq: Option<u64>,
) -> Result<HttpResponse, actix_web::Error> {
    if !same_origin(&request) {
        return Ok(crate::error::simple_error_response(
            actix_web::http::StatusCode::FORBIDDEN,
            -1000,
            "forbidden",
            "cross-origin socket",
        ));
    }
    let Some(key) = listen_key else {
        return Ok(crate::error::simple_error_response(
            actix_web::http::StatusCode::BAD_REQUEST,
            -1100,
            "bad_request",
            "listenKey is required",
        ));
    };
    let user = match state.listen_keys.validate(&key).await {
        Ok(Some(user)) => user,
        Ok(None) => {
            return Ok(crate::error::simple_error_response(
                actix_web::http::StatusCode::UNAUTHORIZED,
                -1125,
                "invalid_listen_key",
                "invalid listen key",
            ));
        }
        Err(error) => return Ok(listen_key_store_error_response(&error)),
    };
    if state.hub.connection_count() >= state.max_connections {
        return Ok(crate::error::simple_error_response(
            actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
            -1001,
            "unavailable",
            "private stream connection limit reached",
        ));
    }
    let lease = match limiter.acquire(user).await {
        Ok(lease) => lease,
        Err(LimitReject::PerUser) => {
            return Ok(crate::error::simple_error_response(
                actix_web::http::StatusCode::TOO_MANY_REQUESTS,
                -1003,
                "admission",
                "per-user private stream connection limit reached",
            ));
        }
        Err(LimitReject::Global) => {
            return Ok(crate::error::simple_error_response(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                -1001,
                "unavailable",
                "private stream connection limit reached",
            ));
        }
    };
    ensure_feed_started(&state);
    let (response, mut session, mut stream) = actix_ws::handle(&request, body)?;
    let (id, inbox) = state.hub.register(user, key.clone());
    let OptionsSocketInbox {
        frames: mut rx,
        close: mut close_signal,
    } = inbox;

    let worker = state.clone();
    let worker_key = key.clone();
    actix_web::rt::spawn(async move {
        let _lease = lease;
        let mut seen_fids: HashSet<u64> = HashSet::new();
        if let Some(overview) = worker.overview(user).await {
            let snapshot_seq = overview.seq;
            worker.remember_overview(user, &overview);
            let mut resync = false;
            let mut replay = Vec::new();
            if let Some(cursor) = after_seq {
                match worker.replay_frames(user, cursor, snapshot_seq) {
                    Ok(frames) => replay = frames,
                    Err(()) => {
                        resync = true;
                        worker.reset_replay(user, snapshot_seq);
                    }
                }
            }
            worker.note_replay_floor(user, snapshot_seq);
            if resync {
                let _ = session
                    .text(
                        json!({
                            "e": "RESYNC",
                            "E": now_ms(),
                            "u": user,
                            "seq": snapshot_seq,
                            "reason": "cursor_out_of_range",
                        })
                        .to_string(),
                    )
                    .await;
            }
            let mut failed = false;
            for frame in replay {
                if let Some(fid) = frame_fid(&frame)
                    && !seen_fids.insert(fid)
                {
                    continue;
                }
                if session.text(frame).await.is_err() {
                    failed = true;
                    break;
                }
            }
            if !failed {
                let _ = session.text(worker.snapshot(&overview).to_string()).await;
            }
        }
        let mut ping = tokio::time::interval(Duration::from_secs(180));
        let mut expiry = tokio::time::interval(Duration::from_secs(60));
        let mut close_reason: Option<(u16, String)> = None;
        loop {
            tokio::select! {
                message = stream.next() => match message {
                    Some(Ok(Message::Ping(payload))) => {
                        if session.pong(&payload).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                },
                outbound = rx.recv() => match outbound {
                    Some(text) => {
                        if let Some(fid) = frame_fid(&text)
                            && !seen_fids.insert(fid)
                        {
                            continue;
                        }
                        if session.text(text).await.is_err() {
                            break;
                        }
                    }
                    None => {
                        // The hub removes the connection after closing it,
                        // dropping the sender and closing the frame channel.
                        // Preserve the close code/reason before exiting.
                        if let Some(reason) = close_signal.borrow().clone() {
                            close_reason = Some(reason);
                        }
                        break;
                    }
                },
                _ = close_signal.changed() => {
                    // The hub removes the socket from its map after sending the
                    // close reason, which drops the sender. watch::Receiver
                    // keeps the last value even when changed() returns Err, so
                    // always read the reason from borrow().
                    if let Some(reason) = close_signal.borrow().clone() {
                        close_reason = Some(reason);
                    }
                    // Flush already-queued frames (such as listenKeyExpired)
                    // before applying the out-of-band close signal.
                    while let Ok(text) = rx.try_recv() {
                        if let Some(fid) = frame_fid(&text)
                            && !seen_fids.insert(fid)
                        {
                            continue;
                        }
                        if session.text(text).await.is_err() {
                            break;
                        }
                    }
                    break;
                },
                _ = ping.tick() => {
                    if session.ping(b"").await.is_err() {
                        break;
                    }
                }
                _ = expiry.tick() => {
                    match worker.listen_keys.validate(&worker_key).await {
                        Ok(Some(_)) => {}
                        Ok(None) => {
                            let _ = session
                                .text(
                                    json!({
                                        "e": "listenKeyExpired",
                                        "E": now_ms(),
                                        "u": user,
                                        "reason": "listen key expired",
                                    })
                                    .to_string(),
                                )
                                .await;
                            close_reason = Some((1000, "listen key expired".to_string()));
                            break;
                        }
                        // The shared store is unavailable: keep the socket open
                        // and retry on the next tick rather than falsely
                        // expiring a valid key.
                        Err(_) => {}
                    }
                }
            }
        }
        match close_reason {
            Some((code, reason)) => {
                let _ = session
                    .close(Some(CloseReason {
                        code: CloseCode::from(code),
                        description: Some(reason),
                    }))
                    .await;
            }
            None => {
                let _ = session.close(None).await;
            }
        }
        worker.hub.unregister(user, id);
        worker.forget_if_idle(user);
    });

    Ok(response)
}

#[post("/options/v1/private/listen-key")]
pub async fn create_native_key(
    state: web::Data<OptionsPrivateState>,
    body: web::Json<CreateKeyBody>,
) -> HttpResponse {
    if body.user_id == 0 {
        return crate::error::simple_error_response(
            actix_web::http::StatusCode::BAD_REQUEST,
            -1100,
            "bad_request",
            "userId is required",
        );
    }
    match state.listen_keys.create(body.user_id).await {
        Ok(key) => HttpResponse::Ok().json(json!({"listenKey": key})),
        Err(error) => listen_key_store_error_response(&error),
    }
}

#[put("/options/v1/private/listen-key")]
pub async fn keepalive_native_key(
    state: web::Data<OptionsPrivateState>,
    query: web::Query<KeyQuery>,
) -> HttpResponse {
    match query.user_id {
        Some(user) if user != 0 => match state.listen_keys.keepalive(user).await {
            Ok(key) => HttpResponse::Ok().json(json!({"listenKey": key})),
            Err(error) => listen_key_store_error_response(&error),
        },
        _ => crate::error::simple_error_response(
            actix_web::http::StatusCode::BAD_REQUEST,
            -1100,
            "bad_request",
            "userId is required",
        ),
    }
}

#[delete("/options/v1/private/listen-key")]
pub async fn delete_native_key(
    state: web::Data<OptionsPrivateState>,
    query: web::Query<KeyQuery>,
) -> HttpResponse {
    let result = match query.listen_key.clone() {
        Some(key) => state.listen_keys.delete_by_key(&key).await.map(|_| ()),
        None => match query.user_id {
            Some(user) => state.listen_keys.delete(user).await.map(|_| ()),
            None => Ok(()),
        },
    };
    match result {
        Ok(()) => HttpResponse::Ok().json(json!({})),
        Err(error) => listen_key_store_error_response(&error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use matchengine_options_ledger::types::AccountView;
    use matchengine_options_ledger::types::ContractStatus;
    use matchengine_options_ledger::types::ExerciseStyle;
    use matchengine_options_ledger::types::MarginMode;
    use matchengine_options_ledger::types::MarginTier;
    use matchengine_options_ledger::types::OptionRight;
    use matchengine_options_ledger::types::OrderIntent;
    use matchengine_options_ledger::types::OrderSide;
    use matchengine_options_ledger::types::OutboxState;
    use matchengine_options_ledger::types::SettlementStyle;
    use matchengine_raft::order_book::Order;

    /// Regression ceiling for one changed order row + account section. The
    /// 2026-12-14 lab measurement was 1,346 bytes for a cancel patch; a
    /// regression that reintroduces the full 50-order window fails here.
    const OVERVIEW_PATCH_CEILING_BYTES: usize = 4_096;

    fn sample_overview(order_state: OrderState, seq: u64) -> UserOverviewView {
        let contract = 685205004u32;
        let price = Fixed::from_units(4) + Fixed::from_raw(250_000_000_000_000_000);
        let volume = Fixed::from_units(1);
        let spec = OptionContractSpec {
            contract_id: contract,
            target: 1,
            symbol_id: 7,
            underlying_id: 1,
            contract_multiplier: Fixed::from_units(100),
            quote_asset: 2,
            settlement_asset: 2,
            premium_asset: 2,
            expiry_ts: 1_797_368_400_000,
            last_trade_ts: 1_797_350_000_000,
            settlement_ts: 1_797_368_400_000,
            strike: Fixed::from_units(600),
            right: OptionRight::Call,
            exercise_style: ExerciseStyle::European,
            settlement_style: SettlementStyle::Cash,
            price_tick: Fixed::from_raw(100_000_000_000_000),
            qty_step: Fixed::from_units(1),
            min_order: Fixed::from_units(1),
            max_order: Fixed::from_units(1_000),
            max_position: Fixed::from_units(10_000),
            max_exercise: Fixed::from_units(10_000),
            status: ContractStatus::Trading,
            auto_exercise: true,
            price_band_bps: 500,
            max_leverage: 5,
            margin_tiers: vec![MarginTier {
                max_notional: Fixed::from_units(1_000_000),
                max_leverage: 5,
                maintenance_margin_rate: Fixed::from_units(1) / Fixed::from_units(100),
            }],
            maker_fee_rate: Fixed::from_units(1) / Fixed::from_units(1_000),
            taker_fee_rate: Fixed::from_units(2) / Fixed::from_units(1_000),
            exercise_fee_rate: Fixed::ZERO,
            settlement_fee_rate: Fixed::ZERO,
            insurance_pool: 1,
        };
        let _ = spec;
        let mut engine_order = Order::new(
            matchengine_raft::order_book::OrderSide::Buy,
            price,
            volume,
            1,
        );
        engine_order.symbol_id = 7;
        let order = OrderIntent {
            id: 771_898_399_110_116_619_063_600,
            client_key: 253_417_569_547_947_481_725_533_568_141_126_453_386,
            user: 7,
            contract,
            side: OrderSide::Buy,
            price,
            volume,
            filled_volume: Fixed::ZERO,
            reduce_only: false,
            margin_mode: MarginMode::Standard,
            requested_leverage: 5,
            risk_epoch: 1,
            im_per_contract: Fixed::ZERO,
            mm_per_contract: Fixed::ZERO,
            max_initial_margin: Fixed::ZERO,
            hold_id: 771_898_399_110_116_619_063_600,
            hold_asset: 2,
            hold_amount: Fixed::from_units(400),
            state: order_state,
            cancel_pending: false,
            pending_amend: None,
            engine_id: Some(1),
            engine_sequence: Some(992),
            engine_order,
            created_seq: 1,
            updated_seq: seq,
        };
        UserOverviewView {
            user: 7,
            asset: 2,
            account: AccountView {
                available: Fixed::from_units(1_000),
                held: Fixed::from_units(400),
                seq,
            },
            positions: Vec::new(),
            orders: vec![OrderView {
                order,
                submit: OutboxState::Done,
                cancel: (order_state == OrderState::Cancelled).then_some(OutboxState::Done),
                amend: None,
                client_order_id: None,
            }],
            transfers: Vec::new(),
            settlements: Vec::new(),
            risk: None,
            seq,
        }
    }

    #[test]
    fn overview_patch_stays_under_the_documented_ceiling() {
        let previous = sample_overview(OrderState::Open, 1);
        let mut current = previous.clone();
        current.seq = 2;
        current.account.available = Fixed::from_units(990);
        current.account.seq = 2;
        current.orders[0].order.state = OrderState::Cancelled;
        current.orders[0].order.updated_seq = 2;
        current.orders[0].cancel = Some(OutboxState::Done);
        let patch = OptionsPrivateState::overview_patch(&previous, &current)
            .expect("changed sections must produce a patch");
        let bytes = serde_json::to_vec(&patch).unwrap().len();
        assert!(
            bytes <= OVERVIEW_PATCH_CEILING_BYTES,
            "OVERVIEW_PATCH regressed to {bytes} bytes (ceiling {OVERVIEW_PATCH_CEILING_BYTES})"
        );
        assert_eq!(PRIVATE_OVERVIEW_ORDER_LIMIT, 50);
        assert_eq!(patch["e"], "OVERVIEW_PATCH");
    }

    #[test]
    fn nats_kv_keys_use_the_safe_character_set() {
        let valid = |key: &str| {
            !key.is_empty()
                && key.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'/' | b'=' | b'.')
                })
        };
        assert_eq!("user-7", user_index(7));
        assert!(valid(&user_index(7)));
        assert!(valid(&ListenKeyStore::new().random_key()));
        assert!(!user_index(7).contains(':'));
    }

    #[tokio::test]
    #[ignore = "requires a NATS JetStream server via NATS_URL"]
    async fn nats_listen_keys_round_trip_across_two_stores() {
        let url = std::env::var("NATS_URL").expect("NATS_URL must point at a JetStream server");
        let bucket = format!(
            "order-listenkey-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |value| value.as_nanos())
        );
        let first = ListenKeyStore::connect_nats(&url, &bucket)
            .await
            .expect("first store");
        let second = ListenKeyStore::connect_nats(&url, &bucket)
            .await
            .expect("second store");
        let key = first.create(7).await.expect("create");
        let backend = match &first.backend {
            ListenBackend::Nats(backend) => backend,
            _ => unreachable!("test store uses NATS"),
        };
        let index_key = user_index(7);
        let index_revision = backend
            .kv
            .entry(&index_key)
            .await
            .unwrap()
            .expect("index entry")
            .revision;
        assert_eq!(
            Some(7),
            second.validate(&key).await.expect("validate on peer")
        );
        assert_eq!(key, second.keepalive(7).await.expect("keepalive on peer"));
        // keepalive must refresh the index entry in the same 60-minute KV
        // bucket; otherwise the index ages out while the socket key lives on.
        let refreshed = backend
            .kv
            .entry(&index_key)
            .await
            .unwrap()
            .expect("refreshed index entry");
        assert!(refreshed.revision > index_revision);
        assert_eq!(refreshed.value.as_ref(), key.as_bytes());
        assert!(second.extend(7).await.unwrap());
        let extended = backend
            .kv
            .entry(&index_key)
            .await
            .unwrap()
            .expect("extended index entry");
        assert!(extended.revision > refreshed.revision);

        // Expiring or deleting a stale key must not clear the user index that
        // now points at a newer key.
        let current = first.create(9).await.unwrap();
        let stale = "stale-expired-key";
        nats_put(backend, stale, 9, 0).await.unwrap();
        assert_eq!(None, first.validate(stale).await.unwrap());
        assert_eq!(current, first.create(9).await.unwrap());
        let stale_live = "stale-live-key";
        nats_put(backend, stale_live, 9, now_ms() + 60_000)
            .await
            .unwrap();
        assert!(first.delete_by_key(stale_live).await.unwrap());
        assert_eq!(current, first.create(9).await.unwrap());

        // Expiring the indexed key itself does clear its index.
        let expired = first.create(11).await.unwrap();
        nats_put(backend, &expired, 11, 0).await.unwrap();
        assert_eq!(None, first.validate(&expired).await.unwrap());
        assert!(backend.kv.get(user_index(11)).await.unwrap().is_none());

        assert_eq!(Some(key.clone()), second.delete(7).await.expect("delete"));
        assert_eq!(
            None,
            first.validate(&key).await.expect("validate after delete")
        );
        assert_eq!(0, first.error_count());
        assert_eq!(0, second.error_count());
        let _ = async_nats::jetstream::new(backend.client.clone())
            .delete_key_value(&bucket)
            .await;
    }

    #[tokio::test]
    async fn listen_keys_are_stable_validated_and_deleted() {
        let store = ListenKeyStore::new();
        assert_eq!("local", store.backend_name());
        let key = store.create(7).await.unwrap();
        assert_eq!(Some(7), store.validate(&key).await.unwrap());
        assert_eq!(key, store.create(7).await.unwrap());
        assert!(store.extend(7).await.unwrap());
        assert!(!store.extend(8).await.unwrap());
        assert_eq!(Some(key.clone()), store.delete(7).await.unwrap());
        assert_eq!(None, store.validate(&key).await.unwrap());
        assert!(!store.extend(7).await.unwrap());
    }

    #[tokio::test]
    async fn configured_shared_backend_fails_closed_without_local_keys() {
        let mut store = ListenKeyStore::unavailable();
        assert_eq!("nats", store.backend_name());
        assert!(store.create(7).await.is_err());
        assert!(store.validate("missing").await.is_err());
        assert!(store.keepalive(7).await.is_err());
        assert!(store.extend(7).await.is_err());
        assert!(store.delete(7).await.is_err());
        assert!(store.delete_by_key("missing").await.is_err());
        assert_eq!(6, store.error_count());
        // No operation may have populated the process-local map while the
        // shared backend was unavailable.
        store.backend = ListenBackend::Local;
        assert_eq!(None, store.validate("missing").await.unwrap());
        assert!(!store.extend(7).await.unwrap());
        assert_eq!(None, store.delete(7).await.unwrap());
    }

    #[tokio::test]
    async fn one_revocation_event_closes_desk_and_options_sockets() {
        let keys = Arc::new(ListenKeyStore::new());
        let desk = crate::user_data::DeskKeyRegistry::new(keys.clone());
        let hub = Arc::new(OptionsWsHub::new());
        let hub_hook = hub.clone();
        keys.on_revoke(Arc::new(move |key| {
            hub_hook.close_key(key, 1000, "listen key deleted");
        }));
        let key = keys.create(7).await.unwrap();
        let (tx, mut desk_inbox) = crate::private_limits::DeskSocketTx::channel(4);
        let desk_id = desk.register(&key, 7, tx);
        let (options_id, mut options_inbox) = hub.register(7, key.clone());
        keys.delete_by_key(&key).await.unwrap();

        let desk_frame = desk_inbox.frames.recv().await.unwrap();
        let desk_value: Value = serde_json::from_str(&desk_frame).unwrap();
        assert_eq!(desk_value["e"], "listenKeyExpired");
        assert_eq!(
            *desk_inbox.close.borrow(),
            Some((1000, "listen key deleted".to_string()))
        );
        let options_frame = options_inbox
            .frames
            .recv()
            .await
            .expect("expected listenKeyExpired text");
        let options_value: Value = serde_json::from_str(&options_frame).unwrap();
        assert_eq!(options_value["e"], "listenKeyExpired");
        assert_eq!(options_value["u"], 7);
        assert_eq!(
            *options_inbox.close.borrow(),
            Some((1000, "listen key deleted".to_string()))
        );
        desk.unregister(&key, desk_id);
        hub.unregister(7, options_id);
    }

    #[tokio::test]
    async fn drain_closes_options_sockets_without_listen_key_expired() {
        let hub = OptionsWsHub::new();
        let (_id, inbox) = hub.register(7, "key".to_string());
        assert_eq!(1, hub.close_all(1012, "server draining; reconnect"));
        assert_eq!(
            *inbox.close.borrow(),
            Some((1012, "server draining; reconnect".to_string()))
        );
        assert_eq!(0, hub.connection_count());
    }

    #[tokio::test]
    async fn hub_fans_out_and_closes_by_key() {
        let hub = OptionsWsHub::new();
        let (id, mut inbox) = hub.register(7, "key-a".to_string());
        assert!(hub.has_user(7));
        hub.send(7, "one".to_string());
        assert_eq!(inbox.frames.recv().await.as_deref(), Some("one"));
        hub.close_key("key-a", 1012, "resync");
        let expired = inbox
            .frames
            .recv()
            .await
            .expect("expected listenKeyExpired text");
        let expired: Value = serde_json::from_str(&expired).unwrap();
        assert_eq!(expired["e"], "listenKeyExpired");
        assert_eq!(expired["u"], 7);
        assert_eq!(*inbox.close.borrow(), Some((1012, "resync".to_string())));
        assert!(!hub.has_user(7));
        hub.unregister(7, id);
    }

    fn dummy_app() -> web::Data<DemoApp> {
        use crate::freeze::Product;
        use crate::state::TargetSpec;
        web::Data::new(DemoApp::new(vec![TargetSpec {
            id: "test".to_string(),
            label: "Test".to_string(),
            engine: "127.0.0.1:1".to_string(),
            engine_id: 1,
            product: Product::Spot,
            phase: "trading".to_string(),
            chain_revision: 0,
            group: String::new(),
            engine_members: Vec::new(),
            ledger_addr: None,
            ledger_target: None,
            order_entry: None,
            perp_ledger_addr: None,
            perp_instrument: None,
            perp_target: None,
            perp_mark_addr: None,
            delivery_ledger_addr: None,
            delivery_ledger_shards: Vec::new(),
            delivery_contract: None,
            delivery_target: None,
            delivery_mark_addr: None,
            delivery_expiry_ts: None,
            delivery_last_trade_ts: None,
            delivery_settlement_ts: None,
            delivery_contract_type: None,
            delivery_display_alias: None,
            delivery_multiplier: None,
            options_ledger_addr: None,
            options_contract: None,
            options_target: None,
            options_pricer_addr: None,
            market_data_addr: None,
            market_data_symbol: None,
            options_underlying: None,
            options_expiry_ts: None,
            options_strike: None,
            options_right: None,
            options_multiplier: None,
            options_last_trade_ts: None,
            options_settlement_ts: None,
            options_cutoff_time: None,
            price_decimals: None,
            price_tick: None,
            quantity_decimals: None,
            quantity_step: None,
            quote_decimals: None,
            ledger_shards: Vec::new(),
            perp_ledger_shards: Vec::new(),
            projection_stream: None,
            perp_projection_stream: None,

            market_hours: None,
        }]))
    }

    #[tokio::test]
    async fn feed_starts_lazily_on_first_options_socket() {
        let state =
            OptionsPrivateState::start(dummy_app(), Arc::new(ListenKeyStore::new()), 8).await;
        assert!(
            state
                .feed_task
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_none(),
            "an idle replica must not hold a ledger feed task at startup"
        );
        ensure_feed_started(&state);
        assert!(
            state
                .feed_task
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_none(),
            "without an options ledger client no feed task is spawned"
        );
    }

    #[tokio::test]
    async fn replay_ring_replays_after_cursor_and_resyncs_out_of_range() {
        let state = OptionsPrivateState {
            app: dummy_app(),
            listen_keys: Arc::new(ListenKeyStore::new()),
            hub: Arc::new(OptionsWsHub::new()),
            ledger: None,
            pricer: None,
            underlying_id: 0,
            underlying_code: "QQQ".to_string(),
            default_contract: 0,
            risk_levels: Mutex::new(HashMap::new()),
            last_overview: Mutex::new(HashMap::new()),
            replay: Mutex::new(HashMap::new()),
            next_frame: AtomicU64::new(1),
            max_connections: 8,
            feed_task: Mutex::new(None),
        };
        state.note_replay_floor(7, 10);
        let (id, mut inbox) = state.hub.register(7, "key".to_string());
        state.send_user_frame(7, 11, json!({"e": "ORDER_TRADE_UPDATE"}).to_string());
        state.send_user_frame(7, 11, json!({"e": "ACCOUNT_UPDATE"}).to_string());
        state.send_user_frame(7, 12, json!({"e": "OVERVIEW_PATCH"}).to_string());

        // Every emitted frame carries seq/fid; two frames in one batch keep
        // distinct fids even when seq matches.
        let mut fids = Vec::new();
        for expected_seq in [11, 11, 12] {
            let text = inbox.frames.recv().await.expect("expected frame text");
            let value: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(value["seq"], expected_seq);
            fids.push(value["fid"].as_u64().unwrap());
        }
        fids.sort_unstable();
        fids.dedup();
        assert_eq!(fids.len(), 3);

        // Reconnect cursor 10 replays the whole window once; cursor 11 only
        // replays batches after 11; a cursor below the retained floor resyncs.
        let replay = state.replay_frames(7, 10, 12).unwrap();
        assert_eq!(replay.len(), 3);
        assert_eq!(state.replay_frames(7, 11, 12).unwrap().len(), 1);
        assert_eq!(state.replay_frames(7, 12, 12).unwrap().len(), 0);
        assert!(state.replay_frames(7, 9, 12).is_err());
        assert!(state.replay_frames(7, 13, 13).is_err());

        state.reset_replay(7, 20);
        assert!(state.replay_frames(7, 10, 20).is_err());
        assert_eq!(state.replay_frames(7, 20, 20).unwrap().len(), 0);
        state.hub.unregister(7, id);
    }
}
