//! Shared match-event fan-out for the desk private sockets.
//!
//! `/api/v1/private/stream` and `/api/v1/private/events` used to run one
//! engine `/events` long-poll per socket. With N idle terminals that is N
//! requests per second for the same page. `EventHub` keeps one watcher per
//! target, a bounded recent-event ring for reconnect backfill and a local
//! fan-out to every subscribed socket. The engine cost is therefore one
//! long-poll per target, independent of the number of terminals.

use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use actix_web::web;
use futures::StreamExt;
use matchengine_raft::match_result::EventId;
use matchengine_raft::match_result::MatchEvent;
use matchengine_raft::match_result::MatchEventKind;
use matchengine_raft::order_book::FeeAsset;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::OrderSide;
use matchengine_raft::order_book::OrderType;
use matchengine_raft::order_book::TimeInForce;
use serde_json::Value;
use serde_json::json;

use crate::freeze::Product;
use crate::grid_stream::GridStreamHub;
use crate::private_assets::AssetHub;
use crate::private_limits::DeskSocketTx;
use crate::state::ApiError;
use crate::state::DemoApp;
use crate::state::EventsPage;
use crate::state::StreamOrder;

const WAIT_MS: u64 = 1_000;
const PAGE_LIMIT: usize = 1_000;
const RECENT_LIMIT: usize = 4_096;
/// Order-context lookups for one event page run with this small concurrency
/// bound and share a single whole-page deadline. A slow or stale ledger must
/// not delay the fan-out socket by socket.
const EVENT_CONTEXT_CONCURRENCY: usize = 16;
const EVENT_CONTEXT_DEADLINE: Duration = Duration::from_secs(1);
/// Empty targets keep their recent-event ring for a short reconnect window.
/// The watcher evicts the target when no subscriber returned before it ends.
const TARGET_IDLE_GRACE: Duration = Duration::from_secs(30);
/// Bounded look-back window used to hydrate a fresh watcher/terminal with the
/// current user's recent fills/events. Expressing the start as a log-index
/// floor lets the engine's existing cursor API return a recent slice without a
/// wire change; the 500-event cap keeps order-owner resolution cheap.
const PREFILL_LOG_WINDOW: u64 = 256;
const PREFILL_LIMIT: usize = 200;
const PREFILL_MAX_PAGES: usize = 2;
const ERROR_RETRY: Duration = Duration::from_millis(500);
/// Internal cursor for a target whose engine window was empty at subscribe
/// time. It is never sent to clients; the next event page advances it.
const FRESH_EVENT_CURSOR: EventId = EventId {
    log_index: 0,
    ordinal: 0,
};

fn public_cursor(cursor: Option<EventId>) -> Option<EventId> {
    cursor.filter(|cursor| *cursor != FRESH_EVENT_CURSOR)
}

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;
type EventFetch = Arc<
    dyn Fn(String, Option<EventId>, usize, u64) -> BoxFuture<Result<EventsPage, ApiError>>
        + Send
        + Sync,
>;

struct Subscriber {
    user_id: u64,
    tx: DeskSocketTx,
}

/// One retained event plus the users whose orders it touches. Fills belong to
/// both the taker and the maker; other events belong to the order's owner.
/// Backfill and live fan-out use this to keep each socket's Fills & Events
/// feed scoped to its current user.
struct RecentEvent {
    event: MatchEvent,
    users: Vec<u64>,
}

#[derive(Default)]
struct TargetState {
    subscribers: HashMap<u64, Subscriber>,
    /// Bounded event ring for a reconnect whose cursor is still in range.
    recent: VecDeque<RecentEvent>,
    /// Last event broadcast to the target, the next watcher cursor.
    cursor: Option<EventId>,
    /// The engine's retained-window oldest event, used to detect a trim.
    oldest: Option<EventId>,
    last_error: Option<String>,
    watching: bool,
    /// Unique per insertion. A stale idle watcher must not evict a target
    /// re-created under the same name.
    generation: u64,
    /// Bumped whenever a new watcher takes ownership. A watcher that already
    /// retired cannot evict a target whose reconnect grace restarted.
    watch_epoch: u64,
}

#[derive(Default)]
struct HubInner {
    targets: HashMap<String, TargetState>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EventHubStats {
    pub targets: usize,
    pub watching: usize,
    pub subscribers: usize,
}

/// Shared match-event watcher. One instance per BFF process.
pub struct EventHub {
    fetch: EventFetch,
    app: Option<web::Data<DemoApp>>,
    assets: Option<Arc<AssetHub>>,
    grids: OnceLock<Arc<GridStreamHub>>,
    inner: Mutex<HubInner>,
    next: AtomicU64,
    idle_grace: Duration,
    /// Runtime captured at startup so per-target event watchers run off the
    /// Actix worker threads that also serve HTTP and probes.
    runtime: Option<tokio::runtime::Handle>,
}

impl EventHub {
    pub fn new(app: web::Data<DemoApp>, assets: Option<Arc<AssetHub>>) -> Arc<Self> {
        let fetch_app = app.clone();
        let fetch: EventFetch = Arc::new(move |target, after, limit, wait_ms| {
            let app = fetch_app.clone();
            Box::pin(async move { app.events_with_wait(&target, after, limit, wait_ms).await })
        });
        Self::with_parts(fetch, Some(app), assets)
    }

    fn with_parts(
        fetch: EventFetch,
        app: Option<web::Data<DemoApp>>,
        assets: Option<Arc<AssetHub>>,
    ) -> Arc<Self> {
        Self::with_parts_grace(fetch, app, assets, TARGET_IDLE_GRACE)
    }

    fn with_parts_grace(
        fetch: EventFetch,
        app: Option<web::Data<DemoApp>>,
        assets: Option<Arc<AssetHub>>,
        idle_grace: Duration,
    ) -> Arc<Self> {
        Arc::new(Self {
            fetch,
            app,
            assets,
            grids: OnceLock::new(),
            inner: Mutex::new(HubInner::default()),
            next: AtomicU64::new(1),
            idle_grace,
            runtime: tokio::runtime::Handle::try_current().ok(),
        })
    }

    /// Starts one shared target watcher without pinning it to the Actix
    /// worker runtime of the socket that happened to subscribe first.
    pub fn spawn_watch(hub: web::Data<Self>, target: String) {
        if let Some(runtime) = hub.runtime.clone() {
            runtime.spawn(async move {
                watch(hub, target).await;
            });
        } else {
            tokio::spawn(async move {
                watch(hub, target).await;
            });
        }
    }

    /// Lets match-event pages wake grid streams for the same target. This is
    /// only a hint: the grid stream still reads and diffs the ledger list.
    pub fn set_grid_stream(&self, hub: Arc<GridStreamHub>) {
        let _ = self.grids.set(hub);
    }

    #[cfg(test)]
    fn with_fetch(fetch: EventFetch, assets: Option<Arc<AssetHub>>) -> Arc<Self> {
        Self::with_parts(fetch, None, assets)
    }

    #[cfg(test)]
    fn with_fetch_grace(
        fetch: EventFetch,
        assets: Option<Arc<AssetHub>>,
        idle_grace: Duration,
    ) -> Arc<Self> {
        Self::with_parts_grace(fetch, None, assets, idle_grace)
    }

    /// Registers a socket and returns `(target, id, start_watcher)`. The caller
    /// spawns `watch` when `start_watcher` is true. Backfill is sent under the
    /// same lock that registers the socket, so a live page cannot overtake it.
    pub fn subscribe(
        &self,
        target: String,
        user_id: u64,
        after: Option<EventId>,
        limit: usize,
        tx: DeskSocketTx,
    ) -> (String, u64, bool) {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let generation = self.next.fetch_add(1, Ordering::Relaxed);
        let state = inner
            .targets
            .entry(target.clone())
            .or_insert_with(|| TargetState {
                generation,
                ..TargetState::default()
            });
        // A first subscriber with an explicit cursor must make the shared
        // watcher start there; `None` would start at the retained tail and
        // skip the reconnect gap.
        if state.cursor.is_none() {
            state.cursor = after;
        }
        let backfill = backfill(state, &target, user_id, after, limit.clamp(1, PAGE_LIMIT));
        for frame in backfill {
            if !tx.send(frame) {
                tx.overload();
            }
        }
        state.subscribers.insert(id, Subscriber { user_id, tx });
        let start = !state.watching;
        if start {
            state.watching = true;
            state.watch_epoch = self.next.fetch_add(1, Ordering::Relaxed);
        }
        (target, id, start)
    }

    pub fn unsubscribe(&self, target: &str, id: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(state) = inner.targets.get_mut(target) {
            state.subscribers.remove(&id);
        }
    }

    pub fn stats(&self) -> EventHubStats {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        EventHubStats {
            targets: inner.targets.len(),
            watching: inner
                .targets
                .values()
                .filter(|state| state.watching)
                .count(),
            subscribers: inner
                .targets
                .values()
                .map(|state| state.subscribers.len())
                .sum(),
        }
    }
}

fn events_frame(
    target: &str,
    events: Vec<MatchEvent>,
    next_after: Option<EventId>,
    oldest: Option<EventId>,
    last: Option<EventId>,
) -> String {
    json!({
        "type": "events",
        "data": {
            "schema_version": crate::state::SCHEMA_VERSION,
            "target": target,
            "events": events,
            "next_after": next_after,
            "oldest_event_id": oldest,
            "last_event_id": last,
            "has_more": false,
        },
    })
    .to_string()
}

fn backfill(
    state: &TargetState,
    target: &str,
    user_id: u64,
    after: Option<EventId>,
    limit: usize,
) -> Vec<String> {
    let last = public_cursor(state.cursor);
    let oldest = state.oldest;
    let Some(after) = after else {
        let mut frames = vec![
            json!({
                "type": "resync",
                "data": {
                    "reason": "tail",
                    "last_event_id": last,
                    "oldest_event_id": oldest,
                },
            })
            .to_string(),
        ];
        // Hydrate a fresh socket with this user's recent events from the
        // shared ring so Fills & Events is immediately populated instead of
        // starting blank until the next trade.
        let mut recent: Vec<MatchEvent> = state
            .recent
            .iter()
            .filter(|entry| entry.users.contains(&user_id))
            .map(|entry| entry.event)
            .collect();
        if recent.len() > limit {
            recent.drain(..recent.len() - limit);
        }
        if !recent.is_empty() {
            let next_after = last.or_else(|| recent.last().map(|event| event.event_id));
            frames.push(events_frame(target, recent, next_after, oldest, last));
        }
        return frames;
    };
    let buffered_oldest = state.recent.front().map(|entry| entry.event.event_id);
    if oldest.is_some_and(|oldest| after < oldest)
        || buffered_oldest.is_some_and(|buffer_oldest| after < buffer_oldest)
    {
        return vec![
            json!({
                "type": "resync",
                "data": {
                    "reason": "trimmed",
                    "last_event_id": last,
                    "oldest_event_id": oldest,
                },
            })
            .to_string(),
        ];
    }
    let events: Vec<MatchEvent> = state
        .recent
        .iter()
        .filter(|entry| entry.users.contains(&user_id) && entry.event.event_id > after)
        .map(|entry| entry.event)
        .collect();
    // Never truncate a backfill: the client has no follow-up request for the
    // omitted middle. A cursor that needs more than the configured page is
    // resynced to the tail instead.
    if events.len() > limit {
        return vec![
            json!({
                "type": "resync",
                "data": {
                    "reason": "trimmed",
                    "last_event_id": last,
                    "oldest_event_id": oldest,
                },
            })
            .to_string(),
        ];
    }
    // A reconnect can carry a cursor that is ahead of this process's watcher
    // (for example after a BFF restart). Never move the client cursor back.
    let next_after = match last {
        Some(last) if last >= after => Some(last),
        _ => Some(after),
    };
    vec![events_frame(target, events, next_after, oldest, last)]
}

async fn hydrate_recent(
    hub: web::Data<EventHub>,
    target: String,
    last: EventId,
    subscribed_users: HashSet<u64>,
) {
    // Drain forward to the probe tail (bounded pages) and keep the newest
    // PREFILL_LIMIT events; a fixed look-back can hold more than one page on
    // a busy market, and truncating the front would otherwise omit the most
    // recent fills/events.
    let start = EventId {
        log_index: last.log_index.saturating_sub(PREFILL_LOG_WINDOW),
        ordinal: 0,
    };
    let mut history_events: Vec<MatchEvent> = Vec::new();
    let mut fetch_cursor = Some(start);
    for _ in 0..PREFILL_MAX_PAGES {
        let Ok(history) = hub.fetch.clone()(target.clone(), fetch_cursor, PREFILL_LIMIT, 0).await
        else {
            break;
        };
        let mut page_last = None;
        for event in history.events {
            if event.event_id > last {
                break;
            }
            page_last = Some(event.event_id);
            history_events.push(event);
        }
        let Some(page_last) = page_last else {
            break;
        };
        if page_last >= last {
            break;
        }
        fetch_cursor = Some(page_last);
    }
    if history_events.len() > PREFILL_LIMIT {
        let excess = history_events.len() - PREFILL_LIMIT;
        history_events.drain(..excess);
    }
    if history_events.is_empty() {
        return;
    }
    let normalized = normalize_events(&hub, &target, &history_events, &subscribed_users).await;
    let mut inner = hub.inner.lock().unwrap_or_else(|p| p.into_inner());
    let Some(state) = inner.targets.get_mut(&target) else {
        return;
    };
    let history: Vec<RecentEvent> = history_events
        .iter()
        .enumerate()
        .map(|(index, event)| RecentEvent {
            event: *event,
            users: normalized.owners.get(index).cloned().unwrap_or_default(),
        })
        .collect();
    // History precedes any live events the watcher has already appended.
    let live = std::mem::take(&mut state.recent);
    state.recent.extend(history);
    state.recent.extend(live);
    while state.recent.len() > RECENT_LIMIT {
        state.recent.pop_front();
    }
    let tail = public_cursor(state.cursor);
    let oldest = state.oldest;
    for (user, events) in normalized.events_by_user {
        if events.is_empty() {
            continue;
        }
        let frame = events_frame(&target, events, tail, oldest, tail);
        send_to_user(state, user, &frame);
    }
}

/// Watches one target until it has no subscribers. The caller spawns this from
/// `subscribe`; a reconnect for the same target starts a fresh watcher.
pub async fn watch(hub: web::Data<EventHub>, target: String) {
    loop {
        let (cursor, has_subscribers, generation, watch_epoch) = {
            let inner = hub.inner.lock().unwrap_or_else(|p| p.into_inner());
            match inner.targets.get(&target) {
                Some(state) => (
                    state.cursor,
                    !state.subscribers.is_empty(),
                    state.generation,
                    state.watch_epoch,
                ),
                None => return,
            }
        };
        if !has_subscribers {
            let retired = {
                let mut inner = hub.inner.lock().unwrap_or_else(|p| p.into_inner());
                let Some(state) = inner.targets.get_mut(&target) else {
                    return;
                };
                if state.generation != generation || state.watch_epoch != watch_epoch {
                    // A reconnecting socket already started a replacement
                    // watcher; this one has nothing left to own.
                    return;
                }
                if !state.subscribers.is_empty() {
                    false
                } else {
                    state.watching = false;
                    true
                }
            };
            if !retired {
                continue;
            }
            // Keep the recent-event ring available for a short reconnect
            // window, then drop the target when nobody came back. The
            // generation/epoch checks prevent this stale watcher from
            // evicting a target that was re-created or re-watched meanwhile.
            tokio::time::sleep(hub.idle_grace).await;
            let mut inner = hub.inner.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(state) = inner.targets.get(&target)
                && state.generation == generation
                && state.watch_epoch == watch_epoch
                && !state.watching
                && state.subscribers.is_empty()
            {
                inner.targets.remove(&target);
            }
            return;
        }
        if cursor.is_none() {
            // A fresh target has no cursor yet. Establish the retained tail with a
            // one-event probe instead of replaying the whole retained window.
            match hub.fetch.clone()(target.clone(), None, 1, 0).await {
                Ok(page) => {
                    let last_event_id = page.last_event_id;
                    let subscribed_users: HashSet<u64> = {
                        let mut inner = hub.inner.lock().unwrap_or_else(|p| p.into_inner());
                        let Some(state) = inner.targets.get_mut(&target) else {
                            return;
                        };
                        state.oldest = page.oldest_event_id;
                        state.cursor = Some(last_event_id.unwrap_or(FRESH_EVENT_CURSOR));
                        state.last_error = None;
                        let frame = json!({
                            "type": "resync",
                            "data": {
                                "reason": "tail",
                                "last_event_id": last_event_id,
                                "oldest_event_id": page.oldest_event_id,
                            },
                        })
                        .to_string();
                        send_to_subscribers(state, &frame);
                        state
                            .subscribers
                            .values()
                            .map(|subscriber| subscriber.user_id)
                            .collect()
                    };
                    // Hydrate a fresh watcher with the current user's recent
                    // fills/events from the engine's retained tail. Run it off
                    // the watcher task: resolving order owners is a bounded
                    // fan of engine/ledger reads and must not stall live pages.
                    if let Some(last) = last_event_id {
                        let hub = hub.clone();
                        let target = target.clone();
                        tokio::spawn(async move {
                            hydrate_recent(hub, target, last, subscribed_users).await;
                        });
                    }
                }
                Err(error) => {
                    let message = format!("{}: {}", error.kind, error.message);
                    {
                        let mut inner = hub.inner.lock().unwrap_or_else(|p| p.into_inner());
                        let Some(state) = inner.targets.get_mut(&target) else {
                            return;
                        };
                        if state.last_error.as_deref() != Some(message.as_str()) {
                            let frame = json!({
                                "type": "error",
                                "error": {"kind": error.kind, "message": error.message},
                            })
                            .to_string();
                            send_to_subscribers(state, &frame);
                            state.last_error = Some(message);
                        }
                    }
                    tokio::time::sleep(ERROR_RETRY).await;
                }
            }
            continue;
        }
        match hub.fetch.clone()(target.clone(), cursor, PAGE_LIMIT, WAIT_MS).await {
            Ok(page) => {
                let subscribed_users: HashSet<u64> = {
                    let mut inner = hub.inner.lock().unwrap_or_else(|p| p.into_inner());
                    let Some(state) = inner.targets.get_mut(&target) else {
                        return;
                    };
                    state.oldest = page.oldest_event_id;
                    state.last_error = None;
                    if cursor.is_some_and(|cursor| {
                        cursor != FRESH_EVENT_CURSOR
                            && page.oldest_event_id.is_some_and(|oldest| cursor < oldest)
                    }) {
                        // The watcher fell behind retention. Skip the page and
                        // resync every subscriber to the retained tail; the
                        // terminal reconciles with the private snapshot on resync.
                        state.recent.clear();
                        state.cursor = Some(
                            page.last_event_id
                                .or(public_cursor(cursor))
                                .unwrap_or(FRESH_EVENT_CURSOR),
                        );
                        let frame = json!({
                            "type": "resync",
                            "data": {
                                "reason": "trimmed",
                                "last_event_id": public_cursor(state.cursor),
                                "oldest_event_id": state.oldest,
                            },
                        })
                        .to_string();
                        send_to_subscribers(state, &frame);
                        drop(inner);
                        if let Some(assets) = &hub.assets {
                            assets.refresh_target(&target);
                        }
                        if let Some(grids) = hub.grids.get() {
                            grids.refresh_target(&target);
                        }
                        continue;
                    }
                    if !page.events.is_empty() {
                        // Continue from the page's own cursor so a burst larger
                        // than one page is drained without skipping the middle.
                        state.cursor = page
                            .next_after
                            .or_else(|| page.events.last().map(|event| event.event_id));
                    }
                    state
                        .subscribers
                        .values()
                        .map(|subscriber| subscriber.user_id)
                        .collect()
                };
                if !page.events.is_empty() {
                    let normalized =
                        normalize_events(&hub, &target, &page.events, &subscribed_users).await;
                    let mut inner = hub.inner.lock().unwrap_or_else(|p| p.into_inner());
                    let Some(state) = inner.targets.get_mut(&target) else {
                        return;
                    };
                    for (index, event) in page.events.iter().enumerate() {
                        let users = normalized.owners.get(index).cloned().unwrap_or_default();
                        state.recent.push_back(RecentEvent {
                            event: *event,
                            users,
                        });
                    }
                    while state.recent.len() > RECENT_LIMIT {
                        state.recent.pop_front();
                    }
                    // Send normalized order frames before the events page so
                    // the terminal records the patched order sequence before
                    // its fallback event handler evaluates the page.
                    let NormalizedEvents {
                        updates,
                        events_by_user,
                        perp_users,
                        owners: _,
                        broadcast_all,
                    } = normalized;
                    if broadcast_all {
                        for (user, frames) in updates {
                            for frame in frames {
                                send_to_user(state, user, &frame);
                            }
                        }
                        let frame = json!({"type": "events", "data": &page}).to_string();
                        send_to_subscribers(state, &frame);
                    } else {
                        for (user, frames) in updates {
                            for frame in frames {
                                send_to_user(state, user, &frame);
                            }
                        }
                        for (user, events) in events_by_user {
                            if events.is_empty() {
                                continue;
                            }
                            let frame = user_events_frame(&page, events);
                            send_to_user(state, user, &frame);
                        }
                    }
                    let page_event_id = page.events.last().map(|event| event.event_id);
                    drop(inner);
                    for user in perp_users {
                        let hub = hub.clone();
                        let target = target.clone();
                        tokio::spawn(async move {
                            // The perp ledger ingestor applies the same engine
                            // events asynchronously; give it a moment to commit
                            // before reading the fresh account snapshot.
                            tokio::time::sleep(Duration::from_millis(150)).await;
                            let Some(app) = hub.app.as_ref() else {
                                return;
                            };
                            let Ok(backend) = app.backend(&target) else {
                                return;
                            };
                            let Some(account) = backend
                                .stream_perp_account_update(user, page_event_id)
                                .await
                            else {
                                return;
                            };
                            let mut inner = hub.inner.lock().unwrap_or_else(|p| p.into_inner());
                            if let Some(state) = inner.targets.get_mut(&target) {
                                send_to_user(state, user, &account.to_string());
                            }
                        });
                    }
                    if let Some(assets) = &hub.assets {
                        assets.refresh_target(&target);
                    }
                    if let Some(grids) = hub.grids.get() {
                        grids.refresh_target(&target);
                    }
                }
            }
            Err(error) => {
                let message = format!("{}: {}", error.kind, error.message);
                {
                    let mut inner = hub.inner.lock().unwrap_or_else(|p| p.into_inner());
                    let Some(state) = inner.targets.get_mut(&target) else {
                        return;
                    };
                    if state.last_error.as_deref() != Some(message.as_str()) {
                        let frame = json!({
                            "type": "error",
                            "error": {"kind": error.kind, "message": error.message},
                        })
                        .to_string();
                        send_to_subscribers(state, &frame);
                        state.last_error = Some(message);
                    }
                }
                tokio::time::sleep(ERROR_RETRY).await;
            }
        }
    }
}

fn user_events_frame(page: &EventsPage, events: Vec<MatchEvent>) -> String {
    json!({
        "type": "events",
        "data": {
            "schema_version": page.schema_version,
            "target": page.target,
            "product": page.product,
            "events": events,
            "next_after": page.next_after,
            "oldest_event_id": page.oldest_event_id,
            "last_event_id": page.last_event_id,
            "has_more": page.has_more,
        },
    })
    .to_string()
}

fn send_to_subscribers(state: &mut TargetState, frame: &str) {
    let mut failed = Vec::new();
    for (id, subscriber) in state.subscribers.iter() {
        if !subscriber.tx.send(frame.to_string()) {
            subscriber.tx.overload();
            failed.push(*id);
        }
    }
    for id in failed {
        state.subscribers.remove(&id);
    }
}

/// Send one frame only to sockets belonging to `user_id`.
fn send_to_user(state: &mut TargetState, user_id: u64, frame: &str) {
    let mut failed = Vec::new();
    for (id, subscriber) in state.subscribers.iter() {
        if subscriber.user_id == user_id && !subscriber.tx.send(frame.to_string()) {
            subscriber.tx.overload();
            failed.push(*id);
        }
    }
    for id in failed {
        state.subscribers.remove(&id);
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |value| value.as_millis() as u64)
}

fn fee_code(event: &MatchEvent, is_maker: bool, base: &str, quote: &str) -> String {
    let asset = if is_maker {
        event.maker_fee_asset
    } else {
        event.taker_fee_asset
    };
    match asset {
        Some(FeeAsset::Base) => base.to_string(),
        Some(FeeAsset::Quote) => quote.to_string(),
        None => String::new(),
    }
}

fn side_label(side: OrderSide) -> &'static str {
    match side {
        OrderSide::Buy => "BUY",
        OrderSide::Sell => "SELL",
    }
}

fn opposite(side: OrderSide) -> OrderSide {
    match side {
        OrderSide::Buy => OrderSide::Sell,
        OrderSide::Sell => OrderSide::Buy,
    }
}

/// View a fill from the maker's side: the maker's own sequence is the primary
/// order, the counterparty is the taker, and the side is flipped.
fn maker_event(event: &MatchEvent) -> MatchEvent {
    let mut view = *event;
    if let Some(maker_sequence) = event.counterparty_sequence {
        view.order_sequence = maker_sequence;
        view.counterparty_sequence = Some(event.order_sequence);
    }
    view.side = opposite(event.side);
    view
}

fn order_type_label(order: &StreamOrder) -> &'static str {
    match order.engine_order.live {
        OrderType::Limit => "LIMIT",
        OrderType::Market => "MARKET",
    }
}

fn tif_label(tif: TimeInForce) -> &'static str {
    match tif {
        TimeInForce::Gtc => "GTC",
        TimeInForce::Ioc => "IOC",
        TimeInForce::Fok => "FOK",
        TimeInForce::Gtd(_) => "GTD",
        TimeInForce::Day => "DAY",
    }
}

fn event_kind_label(kind: MatchEventKind) -> &'static str {
    match kind {
        MatchEventKind::Fill => "fill",
        MatchEventKind::Rested => "rested",
        MatchEventKind::Cancelled => "cancelled",
        MatchEventKind::Expired => "expired",
        MatchEventKind::Rejected => "rejected",
        MatchEventKind::Amended => "amended",
        MatchEventKind::Triggered => "triggered",
    }
}

fn execution_and_status(
    product: Product,
    event: &MatchEvent,
    order: &StreamOrder,
    cumulative: Fixed,
) -> (&'static str, &'static str) {
    match event.kind {
        MatchEventKind::Fill => {
            let filled = cumulative >= order.volume || order.remaining <= Fixed::ZERO;
            ("TRADE", if filled { "FILLED" } else { "PARTIALLY_FILLED" })
        }
        MatchEventKind::Rested => ("NEW", "NEW"),
        MatchEventKind::Cancelled => ("CANCELED", "CANCELED"),
        MatchEventKind::Expired => ("EXPIRED", "EXPIRED"),
        MatchEventKind::Rejected => ("REJECTED", "REJECTED"),
        MatchEventKind::Amended => (
            match product {
                Product::Spot => "REPLACED",
                _ => "AMENDMENT",
            },
            "NEW",
        ),
        MatchEventKind::Triggered => ("NEW", "NEW"),
    }
}

#[allow(clippy::too_many_arguments)]
fn order_update_frame(
    product: Product,
    symbol: &str,
    event: &MatchEvent,
    order: &StreamOrder,
    sequence: u64,
    side: OrderSide,
    is_maker: bool,
    base: &str,
    quote: &str,
    now: u64,
) -> Value {
    let is_fill = event.kind == MatchEventKind::Fill;
    let is_amended = event.kind == MatchEventKind::Amended;
    let fill_qty = if is_fill { event.volume } else { Fixed::ZERO };
    let fill_price = if is_fill { event.price } else { Fixed::ZERO };
    let cumulative = if is_fill {
        order.filled_volume.max(fill_qty)
    } else {
        order.filled_volume
    };
    // The ledger binding for a reprice/sequence-changing amend can lag the
    // engine event watcher, so the amended event itself is the authoritative
    // source for the post-amend price and open volume (#64a).
    let event_price = if is_amended { event.price } else { order.price };
    let event_volume = if is_amended {
        event.volume
    } else {
        order.volume
    };
    let event_remaining = if is_amended {
        event.volume
    } else {
        order.remaining
    };
    let (execution, status) = execution_and_status(product, event, order, cumulative);
    let fee = if is_fill {
        if is_maker {
            event.maker_fee
        } else {
            event.taker_fee
        }
    } else {
        Fixed::ZERO
    };
    let fee_asset = fee_code(event, is_maker, base, quote);
    let trade_id = event
        .event_id
        .log_index
        .saturating_mul(1_000_000)
        .saturating_add(u64::from(event.event_id.ordinal));
    let reason = event
        .reason
        .map(|reason| format!("{reason:?}"))
        .unwrap_or_default();
    let client_order_id = match order.client_order_id.as_deref() {
        Some(id) if !id.is_empty() => id.to_string(),
        // A real ledger client key remains the fallback correlation id for
        // conditional/triggered orders. Zero marks an engine-book-only
        // resolution with no ledger identity; never emit "0" as a client id.
        _ if order.client_key != 0 => order.client_key.to_string(),
        _ => String::new(),
    };
    let intent_id = order.intent_id.map(|id| id.to_string()).unwrap_or_default();
    let event_id = format!("{}:{}", event.event_id.log_index, event.event_id.ordinal);
    let desc = json!({
        "s": symbol,
        "c": client_order_id,
        "clientOrderId": client_order_id,
        "intentId": intent_id,
        "eventId": event_id,
        "logIndex": event.event_id.log_index,
        "ordinal": event.event_id.ordinal,
        "S": side_label(side),
        "o": order_type_label(order),
        "f": tif_label(order.engine_order.tif),
        "q": event_volume,
        "p": event_price,
        "ap": if is_fill { fill_price } else { Fixed::ZERO },
        "sp": order.engine_order.stop_price,
        "x": execution,
        "X": status,
        "k": event_kind_label(event.kind),
        "r": reason,
        "i": sequence,
        "l": fill_qty,
        "z": cumulative,
        "L": fill_price,
        "n": fee,
        "N": fee_asset,
        "T": now,
        "t": trade_id,
        "O": order.engine_order.timestamp,
        "Z": order.price * cumulative,
        "Q": fill_price * fill_qty,
        "m": is_maker,
        "R": order.reduce_only,
        "prev": event.previous_sequence,
        "remaining": event_remaining,
        "seq": order.engine_sequence_placeholder(sequence),
    });
    match product {
        Product::Perpetual | Product::Delivery => json!({
            "e": "ORDER_TRADE_UPDATE",
            "E": now,
            "T": now,
            "eventId": event_id,
            "logIndex": event.event_id.log_index,
            "ordinal": event.event_id.ordinal,
            "clientOrderId": desc["clientOrderId"].clone(),
            "intentId": desc["intentId"].clone(),
            "o": desc,
        }),
        _ => {
            let mut frame = desc;
            if let Some(object) = frame.as_object_mut() {
                object.insert("e".to_string(), json!("executionReport"));
                object.insert("E".to_string(), json!(now));
            }
            frame
        }
    }
}

impl StreamOrder {
    fn engine_sequence_placeholder(&self, sequence: u64) -> u64 {
        sequence
    }
}

struct NormalizedEvents {
    updates: HashMap<u64, Vec<String>>,
    events_by_user: HashMap<u64, Vec<MatchEvent>>,
    perp_users: HashSet<u64>,
    owners: Vec<Vec<u64>>,
    /// Test-only hubs without a backend preserve the old all-subscriber page
    /// so the fan-out tests can exercise the socket/watcher layer.
    broadcast_all: bool,
}

fn broadcast_normalized(
    events: &[MatchEvent],
    subscribed_users: &HashSet<u64>,
) -> NormalizedEvents {
    let users: Vec<u64> = subscribed_users.iter().copied().collect();
    NormalizedEvents {
        updates: HashMap::new(),
        events_by_user: HashMap::new(),
        perp_users: HashSet::new(),
        owners: vec![users; events.len()],
        broadcast_all: true,
    }
}

fn push_user_event(
    events_by_user: &mut HashMap<u64, Vec<MatchEvent>>,
    subscribed_users: &HashSet<u64>,
    event: MatchEvent,
    user: u64,
    seen: &mut Vec<u64>,
) {
    if seen.contains(&user) {
        return;
    }
    seen.push(user);
    if subscribed_users.contains(&user) {
        events_by_user.entry(user).or_default().push(event);
    }
}

async fn normalize_events(
    hub: &EventHub,
    target: &str,
    events: &[MatchEvent],
    subscribed_users: &HashSet<u64>,
) -> NormalizedEvents {
    let Some(app) = hub.app.as_ref() else {
        return broadcast_normalized(events, subscribed_users);
    };
    let Ok(backend) = app.backend(target) else {
        return broadcast_normalized(events, subscribed_users);
    };
    let product = backend.product;
    let symbol = backend.public_id();
    let (base, quote) = backend.stream_asset_codes().await.unwrap_or_default();
    let now = now_ms();
    // Resolve each distinct sequence identity once and concurrently. Fills
    // contribute a taker and an optional maker identity; amended events may
    // need both their post-amend and previous identity. The whole page shares
    // one deadline so a slow ledger cannot hold every private socket behind
    // one page of owner lookups.
    let contexts = resolve_contexts_bounded(
        context_keys(events),
        EVENT_CONTEXT_CONCURRENCY,
        EVENT_CONTEXT_DEADLINE,
        |(sequence, previous)| {
            let backend = &backend;
            async move {
                match previous {
                    Some(previous) => backend.stream_order_amended(sequence, Some(previous)).await,
                    None => backend.stream_order(sequence).await,
                }
            }
        },
    )
    .await;
    let mut updates: HashMap<u64, Vec<String>> = HashMap::new();
    let mut events_by_user: HashMap<u64, Vec<MatchEvent>> = HashMap::new();
    let mut perp_users: HashSet<u64> = HashSet::new();
    let mut owners: Vec<Vec<u64>> = Vec::with_capacity(events.len());

    for event in events {
        let mut seen_users: Vec<u64> = Vec::new();
        if event.kind == MatchEventKind::Fill {
            if let Some(order) = contexts
                .get(&context_key(event.order_sequence, None))
                .cloned()
            {
                let user = order.user;
                let subscribed = subscribed_users.contains(&user);
                if subscribed {
                    push_user_event(
                        &mut events_by_user,
                        subscribed_users,
                        *event,
                        user,
                        &mut seen_users,
                    );
                    let frame = order_update_frame(
                        product,
                        &symbol,
                        event,
                        &order,
                        event.order_sequence,
                        event.side,
                        false,
                        &base,
                        &quote,
                        now,
                    );
                    updates.entry(user).or_default().push(frame.to_string());
                    if matches!(product, Product::Perpetual | Product::Delivery) {
                        perp_users.insert(user);
                    }
                } else if !seen_users.contains(&user) {
                    seen_users.push(user);
                }
            }
            if let Some(counterparty) = event.counterparty_sequence
                && let Some(order) = contexts.get(&context_key(counterparty, None)).cloned()
            {
                let user = order.user;
                let subscribed = subscribed_users.contains(&user);
                if subscribed {
                    push_user_event(
                        &mut events_by_user,
                        subscribed_users,
                        maker_event(event),
                        user,
                        &mut seen_users,
                    );
                    let frame = order_update_frame(
                        product,
                        &symbol,
                        event,
                        &order,
                        counterparty,
                        opposite(event.side),
                        true,
                        &base,
                        &quote,
                        now,
                    );
                    updates.entry(user).or_default().push(frame.to_string());
                    if matches!(product, Product::Perpetual | Product::Delivery) {
                        perp_users.insert(user);
                    }
                } else if !seen_users.contains(&user) {
                    seen_users.push(user);
                }
            }
        } else {
            // An amended event can carry the new sequence before the ledger's
            // binding update is visible, or after the previous mapping was
            // removed. Try both identities during the bounded bind wait.
            let key = if event.kind == MatchEventKind::Amended {
                context_key(event.order_sequence, event.previous_sequence)
            } else {
                context_key(event.order_sequence, None)
            };
            let resolved = contexts.get(&key).cloned();
            if let Some(order) = resolved {
                let user = order.user;
                if subscribed_users.contains(&user) {
                    push_user_event(
                        &mut events_by_user,
                        subscribed_users,
                        *event,
                        user,
                        &mut seen_users,
                    );
                    let frame = order_update_frame(
                        product,
                        &symbol,
                        event,
                        &order,
                        event.order_sequence,
                        event.side,
                        false,
                        &base,
                        &quote,
                        now,
                    );
                    updates.entry(user).or_default().push(frame.to_string());
                    if matches!(product, Product::Perpetual | Product::Delivery) {
                        perp_users.insert(user);
                    }
                } else if !seen_users.contains(&user) {
                    seen_users.push(user);
                }
            }
        }
        owners.push(seen_users);
    }

    NormalizedEvents {
        updates,
        events_by_user,
        perp_users,
        owners,
        broadcast_all: false,
    }
}

/// Distinct order identities a page needs for owner attribution. The previous
/// sequence is only relevant to amended events and only when it differs from
/// the live sequence.
fn context_key(sequence: u64, previous: Option<u64>) -> (u64, Option<u64>) {
    (sequence, previous.filter(|previous| *previous != sequence))
}

fn context_keys(events: &[MatchEvent]) -> Vec<(u64, Option<u64>)> {
    let mut seen = HashSet::new();
    let mut keys = Vec::new();
    let mut add = |key: (u64, Option<u64>)| {
        if seen.insert(key) {
            keys.push(key);
        }
    };
    for event in events {
        match event.kind {
            MatchEventKind::Fill => {
                add(context_key(event.order_sequence, None));
                if let Some(counterparty) = event.counterparty_sequence {
                    add(context_key(counterparty, None));
                }
            }
            MatchEventKind::Amended => {
                add(context_key(event.order_sequence, event.previous_sequence));
            }
            _ => add(context_key(event.order_sequence, None)),
        }
    }
    keys
}

/// Resolves page identities with a bounded number of concurrent lookups and a
/// single deadline. Results that finish before the deadline are kept; missing
/// keys are treated as unresolved by the caller.
async fn resolve_contexts_bounded<K, V, F, Fut>(
    keys: Vec<K>,
    concurrency: usize,
    deadline: Duration,
    mut resolve: F,
) -> HashMap<K, V>
where
    K: Eq + std::hash::Hash + Clone,
    F: FnMut(K) -> Fut,
    Fut: Future<Output = Option<V>>,
{
    let pending = futures::stream::iter(keys)
        .map(|key| {
            let resolved = resolve(key.clone());
            async move { (key, resolved.await) }
        })
        .buffer_unordered(concurrency.max(1));
    let mut pending = Box::pin(pending);
    let deadline = tokio::time::Instant::now() + deadline;
    let mut resolved = HashMap::new();
    loop {
        match tokio::time::timeout_at(deadline, pending.next()).await {
            Ok(Some((key, Some(value)))) => {
                resolved.insert(key, value);
            }
            Ok(Some((_, None))) => {}
            Ok(None) => break,
            Err(_) => break,
        }
    }
    resolved
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    use matchengine_raft::order_book::MatchErrors;
    use matchengine_raft::order_book::Order;
    use matchengine_raft::order_book::VolumeUnit;

    use crate::freeze::Product;
    use crate::private_limits::DeskSocketTx;

    fn event(log_index: u64, sequence: u64) -> MatchEvent {
        MatchEvent {
            event_id: EventId {
                log_index,
                ordinal: 0,
            },
            kind: MatchEventKind::Rested,
            order_sequence: sequence,
            side: OrderSide::Buy,
            counterparty_sequence: None,
            previous_sequence: None,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            quote_volume: Fixed::ZERO,
            volume_unit: VolumeUnit::Base,
            taker_fee_asset: None,
            maker_fee_asset: None,
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
            error: MatchErrors::default(),
            reason: None,
        }
    }

    fn page(
        events: Vec<MatchEvent>,
        next_after: Option<EventId>,
        oldest: Option<EventId>,
        last: Option<EventId>,
        has_more: bool,
    ) -> EventsPage {
        EventsPage {
            schema_version: crate::state::SCHEMA_VERSION,
            target: "gbpusd".to_string(),
            product: Product::Spot,
            events,
            next_after,
            oldest_event_id: oldest,
            last_event_id: last,
            has_more,
        }
    }

    fn id(log_index: u64) -> EventId {
        EventId {
            log_index,
            ordinal: 0,
        }
    }

    struct Mock {
        pages: Mutex<std::collections::VecDeque<EventsPage>>,
        calls: AtomicUsize,
        inflight: AtomicUsize,
        peak_inflight: AtomicUsize,
    }

    impl Mock {
        fn new(pages: Vec<EventsPage>) -> Arc<Self> {
            Arc::new(Self {
                pages: Mutex::new(pages.into()),
                calls: AtomicUsize::new(0),
                inflight: AtomicUsize::new(0),
                peak_inflight: AtomicUsize::new(0),
            })
        }

        fn fetch(self: &Arc<Self>) -> EventFetch {
            let state = self.clone();
            Arc::new(move |_target, after, limit, wait_ms| {
                state.calls.fetch_add(1, Ordering::Relaxed);
                let current = state.inflight.fetch_add(1, Ordering::Relaxed) + 1;
                state.peak_inflight.fetch_max(current, Ordering::Relaxed);
                // The watcher's bounded history hydration probe has its own
                // dedicated page size; keep it empty so the scripted live
                // pages below are delivered by the normal long-poll.
                let queued = if limit == PREFILL_LIMIT {
                    None
                } else {
                    state
                        .pages
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .pop_front()
                };
                let state = state.clone();
                Box::pin(async move {
                    let result = match queued {
                        Some(page) => Ok(page),
                        None => {
                            if wait_ms > 0 {
                                tokio::time::sleep(Duration::from_millis(500)).await;
                            }
                            Ok(page(Vec::new(), after, Some(id(0)), after, false))
                        }
                    };
                    state.inflight.fetch_sub(1, Ordering::Relaxed);
                    result
                })
            })
        }
    }

    fn parse_events(frame: &str) -> Vec<MatchEvent> {
        let value: Value = serde_json::from_str(frame).unwrap();
        let events = value["data"]["events"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        events
            .into_iter()
            .map(|event| serde_json::from_value(event).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn one_watcher_fans_a_page_to_one_thousand_desk_sockets() {
        let mock = Mock::new(vec![page(
            vec![event(3, 10), event(4, 11)],
            Some(id(4)),
            Some(id(1)),
            Some(id(4)),
            false,
        )]);
        let hub = EventHub::with_fetch(mock.fetch(), None);
        let mut inboxes = Vec::with_capacity(1_000);
        for index in 0..1_000u64 {
            let (tx, inbox) = DeskSocketTx::channel(8);
            hub.subscribe("gbpusd".to_string(), index % 7 + 1, Some(id(2)), 500, tx);
            inboxes.push(inbox);
        }
        let watch_hub = web::Data::from(hub.clone());
        let started = tokio::time::Instant::now();
        let watcher = tokio::spawn(async move {
            watch(watch_hub, "gbpusd".to_string()).await;
        });
        for inbox in &mut inboxes {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            loop {
                let frame = tokio::time::timeout_at(deadline, inbox.frames.recv())
                    .await
                    .expect("all 1000 sockets receive the page")
                    .expect("socket queue open");
                let events = parse_events(&frame);
                if events.is_empty() {
                    continue;
                }
                let ids: Vec<u64> = events
                    .iter()
                    .map(|event| event.event_id.log_index)
                    .collect();
                assert_eq!(ids, vec![3, 4]);
                break;
            }
        }
        assert!(mock.pages.lock().unwrap().is_empty());
        assert_eq!(mock.peak_inflight.load(Ordering::Relaxed), 1);
        // One watcher makes the scripted page fetch plus repeated 500 ms
        // long-polls while the test drains 1,000 inboxes; under parallel test
        // load that drain can exceed one long-poll interval.
        let long_polls = (started.elapsed().as_millis() / 500) as usize;
        assert!(
            mock.calls.load(Ordering::Relaxed) <= 2 + long_polls,
            "one shared watcher, not one per socket: {} calls",
            mock.calls.load(Ordering::Relaxed)
        );
        watcher.abort();
        assert_eq!(hub.stats().subscribers, 1_000);
    }

    #[tokio::test]
    async fn target_with_no_events_waits_instead_of_spinning() {
        let mock = Mock::new(Vec::new());
        let hub = EventHub::with_fetch(mock.fetch(), None);
        let (tx, mut inbox) = DeskSocketTx::channel(8);
        hub.subscribe("gbpusd".to_string(), 7, None, 500, tx);
        let watch_hub = web::Data::from(hub.clone());
        let watcher = tokio::spawn(async move {
            watch(watch_hub, "gbpusd".to_string()).await;
        });
        let frame = tokio::time::timeout(Duration::from_secs(1), inbox.frames.recv())
            .await
            .unwrap()
            .unwrap();
        let value: Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(value["type"], "resync");
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(
            mock.calls.load(Ordering::Relaxed) <= 2,
            "empty target must wait on the long-poll, not spin: {} calls",
            mock.calls.load(Ordering::Relaxed)
        );
        watcher.abort();
    }

    #[tokio::test]
    async fn fresh_subscriber_starts_at_the_retained_tail_without_replaying_history() {
        let pages = vec![
            page(
                vec![event(1, 1)],
                Some(id(1)),
                Some(id(1)),
                Some(id(2)),
                true,
            ),
            page(
                vec![event(3, 3)],
                Some(id(3)),
                Some(id(1)),
                Some(id(3)),
                false,
            ),
        ];
        let mock = Mock::new(pages);
        let hub = EventHub::with_fetch(mock.fetch(), None);
        let (tx, mut inbox) = DeskSocketTx::channel(8);
        hub.subscribe("gbpusd".to_string(), 7, None, 500, tx);
        let watch_hub = web::Data::from(hub.clone());
        let watcher = tokio::spawn(async move {
            watch(watch_hub, "gbpusd".to_string()).await;
        });
        let mut tail = None;
        let mut events = Vec::new();
        while events.is_empty() {
            let frame = tokio::time::timeout(Duration::from_secs(3), inbox.frames.recv())
                .await
                .expect("frames arrive")
                .expect("queue open");
            let value: Value = serde_json::from_str(&frame).unwrap();
            if value["type"] == "resync" {
                tail = value["data"]["last_event_id"]["log_index"].as_u64();
            } else if value["type"] == "events" {
                for event in parse_events(&frame) {
                    events.push(event.event_id.log_index);
                }
            }
        }
        assert_eq!(tail, Some(2));
        assert_eq!(events, vec![3]);
        watcher.abort();
    }

    #[tokio::test]
    async fn burst_pages_are_not_lost_or_duplicated_and_reconnect_backfills() {
        let pages = vec![
            page(
                vec![event(2, 1), event(3, 2)],
                Some(id(3)),
                Some(id(0)),
                Some(id(5)),
                true,
            ),
            page(
                vec![event(4, 3), event(5, 4)],
                Some(id(5)),
                Some(id(0)),
                Some(id(5)),
                false,
            ),
        ];
        let mock = Mock::new(pages);
        let hub = EventHub::with_fetch(mock.fetch(), None);
        let (tx, mut inbox) = DeskSocketTx::channel(8);
        hub.subscribe("gbpusd".to_string(), 7, Some(id(1)), 500, tx);
        let watch_hub = web::Data::from(hub.clone());
        let watcher = tokio::spawn(async move {
            watch(watch_hub, "gbpusd".to_string()).await;
        });
        let mut received = Vec::new();
        while received.len() < 4 {
            let frame = tokio::time::timeout(Duration::from_secs(3), inbox.frames.recv())
                .await
                .expect("burst pages arrive")
                .expect("queue open");
            let value: Value = serde_json::from_str(&frame).unwrap();
            if value["type"] == "events" {
                for event in parse_events(&frame) {
                    received.push(event.event_id.log_index);
                }
            }
        }
        assert_eq!(received, vec![2, 3, 4, 5]);
        assert_eq!(mock.peak_inflight.load(Ordering::Relaxed), 1);

        // Reconnect at cursor 3: the ring backfill is 4..=5 with no loss or
        // duplicate, and it advances the client cursor to the watcher cursor.
        let (tx, mut reconnect) = DeskSocketTx::channel(8);
        hub.subscribe("gbpusd".to_string(), 7, Some(id(3)), 500, tx);
        let frame = reconnect.frames.recv().await.unwrap();
        let value: Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(value["type"], "events");
        let ids: Vec<u64> = value["data"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["event_id"]["log_index"].as_u64().unwrap())
            .collect();
        assert_eq!(ids, vec![4, 5]);
        assert_eq!(value["data"]["next_after"]["log_index"], 5);
        watcher.abort();
    }

    #[test]
    fn backfill_hydrates_and_filters_recent_events_for_the_current_user() {
        let mut state = TargetState {
            cursor: Some(id(2)),
            oldest: Some(id(1)),
            ..TargetState::default()
        };
        state.recent.push_back(RecentEvent {
            event: event(1, 10),
            users: vec![7],
        });
        state.recent.push_back(RecentEvent {
            event: event(2, 11),
            users: vec![8],
        });

        // Fresh connect: resync tail followed by only user 7's recent events.
        let frames = backfill(&state, "gbpusd", 7, None, 500);
        assert_eq!(frames.len(), 2);
        let resync: Value = serde_json::from_str(&frames[0]).unwrap();
        assert_eq!(resync["type"], "resync");
        assert_eq!(resync["data"]["reason"], "tail");
        let hydrated: Value = serde_json::from_str(&frames[1]).unwrap();
        assert_eq!(hydrated["type"], "events");
        let hydrated_events = hydrated["data"]["events"].as_array().unwrap();
        assert_eq!(hydrated_events.len(), 1);
        assert_eq!(hydrated_events[0]["order_sequence"], 10);

        // Reconnect with a cursor returns only this user's newer events and
        // advances the cursor to the shared watcher tail.
        state.recent.push_back(RecentEvent {
            event: event(3, 12),
            users: vec![7, 8],
        });
        state.cursor = Some(id(3));
        let frames = backfill(&state, "gbpusd", 7, Some(id(1)), 500);
        assert_eq!(frames.len(), 1);
        let page: Value = serde_json::from_str(&frames[0]).unwrap();
        let events = page["data"]["events"].as_array().unwrap();
        let ids: Vec<u64> = events
            .iter()
            .map(|event| event["event_id"]["log_index"].as_u64().unwrap())
            .collect();
        assert_eq!(ids, vec![3]);
        assert_eq!(page["data"]["next_after"]["log_index"], 3);

        let other = backfill(&state, "gbpusd", 8, Some(id(1)), 500);
        let other_page: Value = serde_json::from_str(&other[0]).unwrap();
        let other_events = other_page["data"]["events"].as_array().unwrap();
        let other_ids: Vec<u64> = other_events
            .iter()
            .map(|event| event["event_id"]["log_index"].as_u64().unwrap())
            .collect();
        assert_eq!(other_ids, vec![2, 3]);
    }

    #[test]
    fn normalized_order_frames_carry_client_intent_and_event_ids() {
        let mut engine_order = Order::new(
            OrderSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(1),
            1,
        );
        engine_order.sequence = 5;
        let order = StreamOrder {
            user: 7,
            client_key: 99,
            intent_id: Some(12345),
            client_order_id: Some("cid-1".to_string()),
            engine_order,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            filled_volume: Fixed::ZERO,
            remaining: Fixed::from_units(1),
            reduce_only: false,
        };
        let mut fill = event(4, 5);
        fill.kind = MatchEventKind::Fill;
        fill.volume = Fixed::from_units(1);
        let spot = order_update_frame(
            Product::Spot,
            "BTCUSDT",
            &fill,
            &order,
            5,
            OrderSide::Buy,
            false,
            "BTC",
            "USDT",
            123,
        );
        assert_eq!(spot["e"], "executionReport");
        assert_eq!(spot["c"], "cid-1");
        assert_eq!(spot["clientOrderId"], "cid-1");
        assert_eq!(spot["intentId"], "12345");
        assert_eq!(spot["eventId"], "4:0");
        assert_eq!(spot["logIndex"], 4);
        assert_eq!(spot["ordinal"], 0);

        let perp = order_update_frame(
            Product::Perpetual,
            "BTCUSDT",
            &fill,
            &order,
            5,
            OrderSide::Buy,
            false,
            "BTC",
            "USDT",
            123,
        );
        assert_eq!(perp["e"], "ORDER_TRADE_UPDATE");
        assert_eq!(perp["clientOrderId"], "cid-1");
        assert_eq!(perp["intentId"], "12345");
        assert_eq!(perp["eventId"], "4:0");
        assert_eq!(perp["o"]["c"], "cid-1");
        assert_eq!(perp["o"]["clientOrderId"], "cid-1");
        assert_eq!(perp["o"]["intentId"], "12345");
        assert_eq!(perp["o"]["eventId"], "4:0");
        assert_eq!(perp["o"]["k"], "fill");
        let mut triggered_event = fill;
        triggered_event.kind = MatchEventKind::Triggered;
        let triggered = order_update_frame(
            Product::Spot,
            "BTCUSDT",
            &triggered_event,
            &order,
            5,
            OrderSide::Buy,
            false,
            "BTC",
            "USDT",
            126,
        );
        assert_eq!(triggered["k"], "triggered");

        // Terminal cancel/amend frames retain the same persisted client id and
        // event cursor so a reconnecting listener can resolve the lifecycle.
        let mut cancelled = event(5, 5);
        cancelled.kind = MatchEventKind::Cancelled;
        let cancel_frame = order_update_frame(
            Product::Spot,
            "BTCUSDT",
            &cancelled,
            &order,
            5,
            OrderSide::Buy,
            false,
            "BTC",
            "USDT",
            124,
        );
        assert_eq!(cancel_frame["e"], "executionReport");
        assert_eq!(cancel_frame["x"], "CANCELED");
        assert_eq!(cancel_frame["X"], "CANCELED");
        assert_eq!(cancel_frame["clientOrderId"], "cid-1");
        assert_eq!(cancel_frame["eventId"], "5:0");
        let mut amended = event(6, 5);
        amended.kind = MatchEventKind::Amended;
        amended.previous_sequence = Some(5);
        amended.price = Fixed::from_units(101);
        amended.volume = Fixed::from_units(2);
        let amend_frame = order_update_frame(
            Product::Perpetual,
            "BTCUSDT",
            &amended,
            &order,
            5,
            OrderSide::Buy,
            false,
            "BTC",
            "USDT",
            125,
        );
        assert_eq!(amend_frame["e"], "ORDER_TRADE_UPDATE");
        assert_eq!(amend_frame["o"]["x"], "AMENDMENT");
        assert_eq!(amend_frame["clientOrderId"], "cid-1");
        assert_eq!(amend_frame["eventId"], "6:0");
        assert_eq!(amend_frame["o"]["p"], "101");
        assert_eq!(amend_frame["o"]["q"], "2");
        assert_eq!(amend_frame["o"]["remaining"], "2");
    }

    #[test]
    fn unresolved_engine_book_order_never_fabricates_zero_client_id() {
        let mut engine_order = Order::new(
            OrderSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(1),
            1,
        );
        engine_order.sequence = 5;
        let unresolved = StreamOrder {
            user: 7,
            client_key: 0,
            intent_id: None,
            client_order_id: None,
            engine_order,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            filled_volume: Fixed::ZERO,
            remaining: Fixed::from_units(1),
            reduce_only: false,
        };
        let frame = order_update_frame(
            Product::Spot,
            "BTCUSDT",
            &event(4, 5),
            &unresolved,
            5,
            OrderSide::Buy,
            false,
            "BTC",
            "USDT",
            123,
        );
        assert_eq!(frame["c"], "");
        assert_eq!(frame["clientOrderId"], "");
        assert_eq!(frame["intentId"], "");

        // A real ledger client key remains the correlation fallback when no
        // string client id exists (conditions/triggered orders rely on it).
        let mut keyed_engine_order = Order::new(
            OrderSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(1),
            1,
        );
        keyed_engine_order.sequence = 5;
        let keyed = StreamOrder {
            user: 7,
            client_key: 99,
            intent_id: Some(12345),
            client_order_id: None,
            engine_order: keyed_engine_order,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            filled_volume: Fixed::ZERO,
            remaining: Fixed::from_units(1),
            reduce_only: false,
        };
        let keyed_frame = order_update_frame(
            Product::Spot,
            "BTCUSDT",
            &event(4, 5),
            &keyed,
            5,
            OrderSide::Buy,
            false,
            "BTC",
            "USDT",
            123,
        );
        assert_eq!(keyed_frame["c"], "99");
        assert_eq!(keyed_frame["clientOrderId"], "99");
        assert_eq!(keyed_frame["intentId"], "12345");
    }

    #[test]
    fn maker_view_rewrites_sequence_and_side() {
        let mut fill = event(7, 42);
        fill.kind = MatchEventKind::Fill;
        fill.counterparty_sequence = Some(77);
        let maker = maker_event(&fill);
        assert_eq!(maker.order_sequence, 77);
        assert_eq!(maker.counterparty_sequence, Some(42));
        assert_eq!(maker.side, OrderSide::Sell);
        assert_eq!(maker.event_id, fill.event_id);
    }

    #[test]
    fn context_keys_deduplicate_fill_maker_and_amended_identities() {
        let mut fill = event(1, 42);
        fill.kind = MatchEventKind::Fill;
        fill.counterparty_sequence = Some(77);
        let mut amended = event(2, 43);
        amended.kind = MatchEventKind::Amended;
        amended.previous_sequence = Some(42);
        // A same-price amend keeps its sequence: one identity, not two.
        let mut same_sequence = event(3, 44);
        same_sequence.kind = MatchEventKind::Amended;
        same_sequence.previous_sequence = Some(44);
        let mut duplicate_maker = event(4, 45);
        duplicate_maker.kind = MatchEventKind::Fill;
        duplicate_maker.counterparty_sequence = Some(42);
        let keys = context_keys(&[fill, amended, same_sequence, duplicate_maker, event(5, 46)]);
        assert_eq!(
            keys,
            vec![
                (42, None),
                (77, None),
                (43, Some(42)),
                (44, None),
                (45, None),
                (46, None),
            ]
        );
    }

    #[tokio::test]
    async fn bounded_context_resolution_caps_concurrency_and_keeps_completed_results() {
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let keys: Vec<u64> = (0..16).collect();
        let results: HashMap<u64, u64> =
            resolve_contexts_bounded(keys, 4, Duration::from_secs(2), {
                let active = active.clone();
                let peak = peak.clone();
                move |key| {
                    let active = active.clone();
                    let peak = peak.clone();
                    async move {
                        let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(current, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(2)).await;
                        active.fetch_sub(1, Ordering::SeqCst);
                        Some(key * 2)
                    }
                }
            })
            .await;
        assert_eq!(results.len(), 16);
        assert_eq!(results.get(&3), Some(&6));
        assert!(
            peak.load(Ordering::SeqCst) <= 4,
            "resolver exceeded its concurrency bound: {}",
            peak.load(Ordering::SeqCst)
        );

        // The whole page shares one deadline. A lookup that has not completed
        // when it fires is dropped instead of delaying the fan-out.
        let partial: HashMap<u64, u64> = resolve_contexts_bounded(
            vec![1, 2, 3, 4],
            2,
            Duration::from_millis(30),
            |key| async move {
                if key == 1 {
                    Some(10)
                } else {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    Some(0)
                }
            },
        )
        .await;
        assert_eq!(partial.get(&1), Some(&10));
        assert_eq!(partial.len(), 1);
    }

    fn fast_empty_fetch() -> EventFetch {
        Arc::new(|_target, after, _limit, wait_ms| {
            Box::pin(async move {
                if wait_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Ok(page(Vec::new(), after, Some(id(0)), after, false))
            })
        })
    }

    #[tokio::test]
    async fn idle_target_is_evicted_after_the_reconnect_grace() {
        let hub = EventHub::with_fetch_grace(fast_empty_fetch(), None, Duration::from_millis(30));
        let (tx, _inbox) = DeskSocketTx::channel(8);
        let (_, id, start) = hub.subscribe("gbpusd".to_string(), 7, Some(id(1)), 10, tx);
        assert!(start);
        let watch_hub = web::Data::from(hub.clone());
        let watcher = tokio::spawn(async move {
            watch(watch_hub, "gbpusd".to_string()).await;
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        hub.unsubscribe("gbpusd", id);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while hub.stats().targets != 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            hub.stats().targets,
            0,
            "an empty target must not retain its event ring indefinitely"
        );
        let _ = watcher.await;
    }

    #[tokio::test]
    async fn reconnect_during_grace_keeps_a_new_watcher_and_target() {
        let hub = EventHub::with_fetch_grace(fast_empty_fetch(), None, Duration::from_millis(250));
        let (first_tx, _first_inbox) = DeskSocketTx::channel(8);
        let (_, first_id, start) =
            hub.subscribe("gbpusd".to_string(), 7, Some(id(1)), 10, first_tx);
        assert!(start);
        let watch_hub = web::Data::from(hub.clone());
        let first_watcher = tokio::spawn(async move {
            watch(watch_hub, "gbpusd".to_string()).await;
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        hub.unsubscribe("gbpusd", first_id);
        // Let the retired watcher observe the empty subscriber set and begin
        // its grace sleep, then reconnect inside that window.
        tokio::time::sleep(Duration::from_millis(20)).await;
        let (second_tx, _second_inbox) = DeskSocketTx::channel(8);
        let (_, second_id, restart) =
            hub.subscribe("gbpusd".to_string(), 7, Some(id(1)), 10, second_tx);
        assert!(restart, "a reconnect during grace must start a watcher");
        let watch_hub = web::Data::from(hub.clone());
        let second_watcher = tokio::spawn(async move {
            watch(watch_hub, "gbpusd".to_string()).await;
        });
        // Wait past the first watcher's grace. Its epoch is stale, so it must
        // leave the revived target and its new watcher alone.
        tokio::time::sleep(Duration::from_millis(350)).await;
        let stats = hub.stats();
        assert_eq!(stats.targets, 1);
        assert_eq!(stats.subscribers, 1);
        hub.unsubscribe("gbpusd", second_id);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while hub.stats().targets != 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(hub.stats().targets, 0);
        first_watcher.abort();
        second_watcher.abort();
    }
}
