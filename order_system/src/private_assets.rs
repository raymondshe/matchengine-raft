//! Private asset-balance push socket for the spot/perp/options desk.
//!
//! The terminal used to poll `/demo/api/assets` once per second for the
//! selected target and once per wallet account every three seconds. The BFF
//! already owns a one-second perp user-state cache, so this socket pushes the
//! same `AssetsState` snapshot from one server-side read and only sends a
//! frame when the balances change. The first frame is sent on connect; an idle
//! account then stays quiet.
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
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;

use actix_web::HttpRequest;
use actix_web::HttpResponse;
use actix_web::get;
use actix_web::web;
use actix_ws::Message;
use futures::StreamExt;
use futures::stream;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc;

use crate::options_private::same_origin;
use crate::state::DemoApp;

const PUSH_INTERVAL: Duration = Duration::from_secs(1);
/// Bounded ledger read concurrency for distinct accounts. A 1,000-account
/// cell keeps the same pinned read rate without opening 1,000 sockets' worth
/// of concurrent gRPC calls.
const POLL_CONCURRENCY: usize = 64;
const SUBSCRIBER_QUEUE: usize = 8;

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct AssetKey {
    target: String,
    user_id: u64,
}

#[derive(Default)]
struct HubInner {
    subscribers: HashMap<AssetKey, HashMap<u64, mpsc::Sender<String>>>,
    last: HashMap<AssetKey, String>,
}

/// One shared poller for every `(target, user)` asset socket.
pub struct AssetHub {
    app: web::Data<DemoApp>,
    inner: Mutex<HubInner>,
    next: AtomicU64,
}

impl AssetHub {
    pub fn new(app: web::Data<DemoApp>) -> Arc<Self> {
        let hub = Arc::new(Self {
            app,
            inner: Mutex::new(HubInner::default()),
            next: AtomicU64::new(1),
        });
        let poll = hub.clone();
        tokio::spawn(async move {
            poll_loop(poll).await;
        });
        hub
    }

    /// Registers one socket. The last changed frame (if any) is sent
    /// immediately so a new tab paints without waiting for the next tick.
    pub fn subscribe(
        &self,
        target: String,
        user_id: u64,
        tx: mpsc::Sender<String>,
    ) -> (AssetKey, u64) {
        let key = AssetKey { target, user_id };
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(last) = inner.last.get(&key) {
            let _ = tx.try_send(last.clone());
        }
        inner
            .subscribers
            .entry(key.clone())
            .or_default()
            .insert(id, tx);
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
        }
    }
}

async fn poll_loop(hub: Arc<AssetHub>) {
    let mut ticker = tokio::time::interval(PUSH_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        let keys: Vec<AssetKey> = {
            let inner = hub.inner.lock().unwrap_or_else(|p| p.into_inner());
            inner.subscribers.keys().cloned().collect()
        };
        if keys.is_empty() {
            continue;
        }
        let app = hub.app.clone();
        let frames = stream::iter(keys.into_iter().map(|key| {
            let app = app.clone();
            async move {
                let frame = match app.assets(&key.target, key.user_id).await {
                    Ok(assets) => json!({"type": "assets", "data": assets}).to_string(),
                    Err(error) => json!({
                        "type": "error",
                        "error": {"kind": error.kind, "message": error.message},
                    })
                    .to_string(),
                };
                (key, frame)
            }
        }))
        .buffer_unordered(POLL_CONCURRENCY)
        .collect::<Vec<_>>()
        .await;
        for (key, frame) in frames {
            let mut inner = hub.inner.lock().unwrap_or_else(|p| p.into_inner());
            if inner.last.get(&key) == Some(&frame) {
                continue;
            }
            let mut failed = Vec::new();
            let empty;
            if let Some(subscribers) = inner.subscribers.get_mut(&key) {
                for (id, tx) in subscribers.iter() {
                    if tx.try_send(frame.clone()).is_err() {
                        failed.push(*id);
                    }
                }
                for id in failed {
                    subscribers.remove(&id);
                }
                empty = subscribers.is_empty();
            } else {
                continue;
            }
            if empty {
                inner.subscribers.remove(&key);
                inner.last.remove(&key);
            } else {
                inner.last.insert(key, frame);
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

#[get("/demo/api/private/assets")]
pub async fn private_assets(
    request: HttpRequest,
    body: web::Payload,
    hub: web::Data<AssetHub>,
    query: web::Query<PrivateAssetsQuery>,
) -> Result<HttpResponse, actix_web::Error> {
    if !same_origin(&request) {
        return Ok(HttpResponse::Forbidden().json(json!({"error": "cross-origin socket"})));
    }
    let target = query.product.clone().unwrap_or_default();
    let user_id = query.user_id.unwrap_or(0);
    let (response, mut session, mut stream) = actix_ws::handle(&request, body)?;
    let (tx, mut rx) = mpsc::channel::<String>(SUBSCRIBER_QUEUE);
    let (key, id) = hub.subscribe(target, user_id, tx);
    actix_web::rt::spawn(async move {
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
                frame = rx.recv() => match frame {
                    Some(frame) => {
                        if session.text(frame).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                }
            }
        }
        let _ = session.close(None).await;
        hub.unsubscribe(&key, id);
    });
    Ok(response)
}
