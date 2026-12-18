//! Private asset-balance push socket for the spot/perp/options desk.
//!
//! The terminal used to poll `/demo/api/assets` once per second for the
//! selected target and once per wallet account every three seconds. The BFF
//! already owns a one-second perp user-state cache, so this socket pushes the
//! same `AssetsState` snapshot from one server-side read and only sends a
//! frame when the balances change. The first frame is sent on connect; an idle
//! account then backs off from a 1 s cadence to 5 s.
//!
//! # Shared polling
//!
//! A per-connection poll does not scale: N idle tabs would still produce N
//! ledger reads per second. `AssetHub` keeps one subscription per
//! `(target, user)` and one shared poll. Every connection for that account
//! receives the same changed frame, so the server cost is bounded by the
//! number of distinct logged-in accounts, not by the number of sockets.
//!
//! REST `/demo/api/assets` remains the fallback for clients without a socket.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use actix_web::HttpRequest;
use actix_web::HttpResponse;
use actix_web::routes;
use actix_web::web;
use actix_ws::CloseCode;
use actix_ws::CloseReason;
use actix_ws::Message;
use futures::StreamExt;
use futures::stream;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Notify;

use crate::options_private::same_origin;
use crate::private_limits::DeskSocketInbox;
use crate::private_limits::DeskSocketTx;
use crate::private_limits::LimitReject;
use crate::private_limits::PrivateSocketLimiter;
use crate::state::ApiError;
use crate::state::AssetsState;
use crate::state::DemoApp;

const PUSH_MIN_INTERVAL: Duration = Duration::from_secs(1);
const PUSH_MAX_INTERVAL: Duration = Duration::from_secs(5);
/// Bounded ledger read concurrency for distinct accounts. A 1,000-account
/// cell keeps the same pinned read rate without opening 1,000 sockets' worth
/// of concurrent gRPC calls.
const POLL_CONCURRENCY: usize = 64;
const SUBSCRIBER_QUEUE: usize = 8;

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;
type AssetFetch =
    Arc<dyn Fn(String, u64) -> BoxFuture<Result<AssetsState, ApiError>> + Send + Sync>;

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct AssetKey {
    target: String,
    user_id: u64,
}

#[derive(Default)]
struct HubInner {
    subscribers: HashMap<AssetKey, HashMap<u64, DeskSocketTx>>,
    last: HashMap<AssetKey, String>,
    idle_streak: HashMap<AssetKey, u32>,
    next_poll: HashMap<AssetKey, Instant>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AssetHubStats {
    pub accounts: usize,
    pub subscribers: usize,
    pub polls_total: u64,
    pub changed_total: u64,
    pub polls_per_second: f64,
    pub changed_frame_ratio: f64,
}

/// One shared poller for every `(target, user)` asset socket.
pub struct AssetHub {
    fetch: AssetFetch,
    inner: Mutex<HubInner>,
    next: AtomicU64,
    wake: Notify,
    min_interval: Duration,
    max_interval: Duration,
    started: Instant,
    polls: AtomicU64,
    changed: AtomicU64,
}

impl AssetHub {
    pub fn new(app: web::Data<DemoApp>) -> Arc<Self> {
        let fetch: AssetFetch = Arc::new(move |target, user_id| {
            let app = app.clone();
            Box::pin(async move { app.assets(&target, user_id).await })
        });
        Self::with_fetch(fetch, PUSH_MIN_INTERVAL, PUSH_MAX_INTERVAL)
    }

    fn with_fetch(fetch: AssetFetch, min_interval: Duration, max_interval: Duration) -> Arc<Self> {
        let min_interval = min_interval.max(Duration::from_millis(1));
        let max_interval = max_interval.max(min_interval);
        let hub = Arc::new(Self {
            fetch,
            inner: Mutex::new(HubInner::default()),
            next: AtomicU64::new(1),
            wake: Notify::new(),
            min_interval,
            max_interval,
            started: Instant::now(),
            polls: AtomicU64::new(0),
            changed: AtomicU64::new(0),
        });
        let poll = hub.clone();
        tokio::spawn(async move {
            poll_loop(poll).await;
        });
        hub
    }

    /// Registers one socket. The last changed frame (if any) is sent
    /// immediately so a new tab paints without waiting for the next tick.
    pub fn subscribe(&self, target: String, user_id: u64, tx: DeskSocketTx) -> (AssetKey, u64) {
        let key = AssetKey { target, user_id };
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(last) = inner.last.get(&key)
            && !tx.send(last.clone())
        {
            tx.overload();
        }
        inner
            .subscribers
            .entry(key.clone())
            .or_default()
            .insert(id, tx);
        // A newly active key is due immediately; an existing key keeps its
        // adaptive schedule.
        inner
            .next_poll
            .entry(key.clone())
            .or_insert_with(Instant::now);
        drop(inner);
        self.wake.notify_one();
        (key, id)
    }

    pub fn unsubscribe(&self, key: &AssetKey, id: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let mut empty = false;
        if let Some(subscribers) = inner.subscribers.get_mut(key) {
            subscribers.remove(&id);
            empty = subscribers.is_empty();
        }
        if empty {
            inner.subscribers.remove(key);
            inner.last.remove(key);
            inner.idle_streak.remove(key);
            inner.next_poll.remove(key);
        }
    }

    /// Trigger an immediate poll for every subscribed account of a target.
    /// Called when the shared match-event watcher observes an event (fill,
    /// cancel, rest, reject), so an idle account does not wait out its backoff.
    pub fn refresh_target(&self, target: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        let keys: Vec<AssetKey> = inner
            .subscribers
            .keys()
            .filter(|key| key.target == target)
            .cloned()
            .collect();
        for key in keys {
            inner.idle_streak.insert(key.clone(), 0);
            inner.next_poll.insert(key, now);
        }
        drop(inner);
        self.wake.notify_one();
    }

    pub fn stats(&self) -> AssetHubStats {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let polls = self.polls.load(Ordering::Relaxed);
        let changed = self.changed.load(Ordering::Relaxed);
        let elapsed = self.started.elapsed().as_secs_f64().max(0.001);
        AssetHubStats {
            accounts: inner.subscribers.len(),
            subscribers: inner.subscribers.values().map(HashMap::len).sum(),
            polls_total: polls,
            changed_total: changed,
            polls_per_second: polls as f64 / elapsed,
            changed_frame_ratio: if polls == 0 {
                0.0
            } else {
                changed as f64 / polls as f64
            },
        }
    }
}

fn next_cadence(
    changed: bool,
    streak: u32,
    min_interval: Duration,
    max_interval: Duration,
) -> (Duration, u32) {
    if changed {
        return (min_interval, 0);
    }
    let next_streak = streak.saturating_add(1);
    let factor = 1u32 << next_streak.min(3);
    let delay = min_interval.saturating_mul(factor).min(max_interval);
    (delay, next_streak)
}

async fn poll_loop(hub: Arc<AssetHub>) {
    loop {
        let now = Instant::now();
        let (due, next_wait) = {
            let inner = hub.inner.lock().unwrap_or_else(|p| p.into_inner());
            let mut due = Vec::new();
            let mut next_wait: Option<Instant> = None;
            for key in inner.subscribers.keys() {
                let at = inner.next_poll.get(key).copied().unwrap_or(now);
                if at <= now {
                    due.push(key.clone());
                } else {
                    next_wait = Some(next_wait.map_or(at, |current| current.min(at)));
                }
            }
            (due, next_wait)
        };
        if due.is_empty() {
            match next_wait {
                Some(at) => {
                    let delay = at.saturating_duration_since(Instant::now());
                    tokio::select! {
                        _ = tokio::time::sleep(delay) => {}
                        _ = hub.wake.notified() => {}
                    }
                }
                None => {
                    hub.wake.notified().await;
                }
            }
            continue;
        }

        let fetch = hub.fetch.clone();
        let frames = stream::iter(due.into_iter().map(|key| {
            let fetch = fetch.clone();
            async move {
                let result = fetch(key.target.clone(), key.user_id).await;
                (key, result)
            }
        }))
        .buffer_unordered(POLL_CONCURRENCY)
        .collect::<Vec<_>>()
        .await;

        for (key, result) in frames {
            let frame = match result {
                Ok(assets) => json!({"type": "assets", "data": assets}).to_string(),
                Err(error) => json!({
                    "type": "error",
                    "error": {"kind": error.kind, "message": error.message},
                })
                .to_string(),
            };
            let mut inner = hub.inner.lock().unwrap_or_else(|p| p.into_inner());
            if !inner.subscribers.contains_key(&key) {
                continue;
            }
            let changed = inner.last.get(&key) != Some(&frame);
            hub.polls.fetch_add(1, Ordering::Relaxed);
            if changed {
                hub.changed.fetch_add(1, Ordering::Relaxed);
            }
            let mut failed = Vec::new();
            let empty;
            if let Some(subscribers) = inner.subscribers.get_mut(&key) {
                if changed {
                    for (id, tx) in subscribers.iter() {
                        if !tx.send(frame.clone()) {
                            tx.overload();
                            failed.push(*id);
                        }
                    }
                    for id in failed {
                        subscribers.remove(&id);
                    }
                }
                empty = subscribers.is_empty();
            } else {
                continue;
            }
            let streak = inner.idle_streak.get(&key).copied().unwrap_or(0);
            let (delay, next_streak) =
                next_cadence(changed, streak, hub.min_interval, hub.max_interval);
            if empty {
                inner.subscribers.remove(&key);
                inner.last.remove(&key);
                inner.idle_streak.remove(&key);
                inner.next_poll.remove(&key);
            } else {
                if changed {
                    inner.last.insert(key.clone(), frame);
                }
                inner.idle_streak.insert(key.clone(), next_streak);
                inner.next_poll.insert(key, Instant::now() + delay);
            }
        }
    }
}

#[derive(Deserialize)]
pub struct PrivateAssetsQuery {
    /// Target id (the `product` alias is kept for the existing WebUI/scripts).
    #[serde(default, alias = "target")]
    pub product: Option<String>,
    #[serde(default)]
    pub user_id: Option<u64>,
}

#[routes]
#[get("/demo/api/private/assets")]
#[get("/api/v1/private/assets")]
pub async fn private_assets(
    request: HttpRequest,
    body: web::Payload,
    hub: web::Data<AssetHub>,
    limiter: web::Data<PrivateSocketLimiter>,
    query: web::Query<PrivateAssetsQuery>,
) -> Result<HttpResponse, actix_web::Error> {
    if !same_origin(&request) {
        return Ok(crate::error::simple_error_response(
            actix_web::http::StatusCode::FORBIDDEN,
            -1000,
            "forbidden",
            "cross-origin socket",
        ));
    }
    let target = query.product.clone().unwrap_or_default();
    let user_id = query.user_id.unwrap_or(0);
    let lease = match limiter.acquire(user_id).await {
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
    let mut drain = limiter.drain_receiver();
    let (response, mut session, mut stream) = actix_ws::handle(&request, body)?;
    let (tx, inbox) = DeskSocketTx::channel(SUBSCRIBER_QUEUE);
    let (key, id) = hub.subscribe(target, user_id, tx.clone());
    drop(tx);
    let DeskSocketInbox {
        mut frames,
        mut close,
    } = inbox;
    actix_web::rt::spawn(async move {
        let _lease = lease;
        let mut close_reason = None;
        loop {
            tokio::select! {
                message = stream.next() => match message {
                    Some(Ok(Message::Ping(payload))) => {
                        if session.pong(&payload).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                },
                frame = frames.recv() => match frame {
                    Some(frame) => {
                        if session.text(frame).await.is_err() {
                            break;
                        }
                    }
                    None => {
                        // The hub closes and removes the socket, dropping the
                        // frame sender; preserve the close code/reason.
                        if let Some(reason) = close.borrow().clone() {
                            close_reason = Some(reason);
                        }
                        break;
                    }
                },
                _ = close.changed() => {
                    // The hub closes and removes the socket, dropping the
                    // watch sender. The receiver keeps the last value, so read
                    // the close reason from borrow() even when changed() is Err.
                    if let Some(reason) = close.borrow().clone() {
                        close_reason = Some(reason);
                    }
                    break;
                }
                _ = drain.wait_for(|draining| *draining) => {
                    close_reason = Some((1012, "server draining; reconnect".to_string()));
                    break;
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
        hub.unsubscribe(&key, id);
    });
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::SCHEMA_VERSION;
    use std::sync::atomic::AtomicUsize;

    fn sample_assets() -> AssetsState {
        AssetsState {
            schema_version: SCHEMA_VERSION,
            target: "gbpusd".to_string(),
            user_id: 7,
            enforced: true,
            ledger: true,
            source_target: "gbpusd".to_string(),
            balances: Vec::new(),
            spot_balances: None,
        }
    }

    #[test]
    fn cadence_backs_off_from_min_to_max_and_resets_on_change() {
        let min = Duration::from_secs(1);
        let max = Duration::from_secs(5);
        let (delay, streak) = next_cadence(false, 0, min, max);
        assert_eq!((delay, streak), (Duration::from_secs(2), 1));
        let (delay, streak) = next_cadence(false, streak, min, max);
        assert_eq!((delay, streak), (Duration::from_secs(4), 2));
        let (delay, streak) = next_cadence(false, streak, min, max);
        assert_eq!((delay, streak), (Duration::from_secs(5), 3));
        assert_eq!(next_cadence(true, streak, min, max), (min, 0));
    }

    #[tokio::test]
    async fn one_thousand_sockets_share_one_asset_poll_per_account() {
        let calls = Arc::new(AtomicUsize::new(0));
        let fetch_calls = calls.clone();
        let fetch: AssetFetch = Arc::new(move |_target, _user_id| {
            fetch_calls.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { Ok(sample_assets()) })
        });
        let hub =
            AssetHub::with_fetch(fetch, Duration::from_millis(30), Duration::from_millis(120));
        let mut inboxes = Vec::with_capacity(1_000);
        for _ in 0..1_000 {
            let (tx, inbox) = DeskSocketTx::channel(4);
            hub.subscribe("gbpusd".to_string(), 7, tx);
            inboxes.push(inbox);
        }
        for inbox in &mut inboxes {
            let frame = tokio::time::timeout(Duration::from_secs(2), inbox.frames.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(frame.contains("\"type\":\"assets\""));
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(
            calls.load(Ordering::Relaxed) <= 4,
            "1000 sockets must share one poll per account: {} calls",
            calls.load(Ordering::Relaxed)
        );
        let stats = hub.stats();
        assert_eq!(stats.accounts, 1);
        assert_eq!(stats.subscribers, 1000);
        assert!(stats.polls_total >= 1);
        assert!(stats.changed_frame_ratio >= 0.0);
    }

    #[tokio::test]
    async fn fill_notification_triggers_an_immediate_poll() {
        let calls = Arc::new(AtomicUsize::new(0));
        let fetch_calls = calls.clone();
        let fetch: AssetFetch = Arc::new(move |_target, _user_id| {
            fetch_calls.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { Ok(sample_assets()) })
        });
        let hub = AssetHub::with_fetch(fetch, Duration::from_secs(5), Duration::from_secs(5));
        let (tx, mut inbox) = DeskSocketTx::channel(4);
        let (_key, _id) = hub.subscribe("gbpusd".to_string(), 7, tx);
        tokio::time::timeout(Duration::from_secs(2), inbox.frames.recv())
            .await
            .unwrap()
            .unwrap();
        let initial = calls.load(Ordering::Relaxed);
        hub.refresh_target("gbpusd");
        let refreshed = tokio::time::timeout(Duration::from_millis(300), async {
            loop {
                if calls.load(Ordering::Relaxed) > initial {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(
            refreshed.is_ok(),
            "refresh_target must bypass the idle backoff"
        );
    }
}
