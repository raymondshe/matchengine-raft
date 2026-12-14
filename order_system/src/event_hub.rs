//! Shared match-event fan-out for the desk private sockets.
//!
//! `/demo/api/private/stream` used to run one engine `/events` long-poll per
//! socket. With N idle terminals that is N requests per second for the same
//! page. `EventHub` keeps one watcher per target, a bounded recent-event ring
//! for reconnect backfill and a local fan-out to every subscribed socket. The
//! engine cost is therefore one long-poll per target, independent of the
//! number of terminals.

use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;

use actix_web::web;
use matchengine_raft::match_result::EventId;
use matchengine_raft::match_result::MatchEvent;
use serde_json::json;
use tokio::sync::mpsc;

use crate::state::DemoApp;

const WAIT_MS: u64 = 1_000;
const PAGE_LIMIT: usize = 1_000;
const RECENT_LIMIT: usize = 4_096;
const ERROR_RETRY: Duration = Duration::from_millis(500);

#[derive(Default)]
struct TargetState {
    subscribers: HashMap<u64, mpsc::Sender<String>>,
    /// Bounded event ring for a reconnect whose cursor is still in range.
    recent: VecDeque<MatchEvent>,
    /// Last event broadcast to the target, the next watcher cursor.
    cursor: Option<EventId>,
    /// The engine's retained-window oldest event, used to detect a trim.
    oldest: Option<EventId>,
    last_error: Option<String>,
    watching: bool,
}

#[derive(Default)]
struct HubInner {
    targets: HashMap<String, TargetState>,
}

/// Shared match-event watcher. One instance per BFF process.
pub struct EventHub {
    app: web::Data<DemoApp>,
    inner: Mutex<HubInner>,
    next: AtomicU64,
}

impl EventHub {
    pub fn new(app: web::Data<DemoApp>) -> Arc<Self> {
        Arc::new(Self {
            app,
            inner: Mutex::new(HubInner::default()),
            next: AtomicU64::new(1),
        })
    }

    /// Registers a socket and returns `(target, id, start_watcher)`. The caller
    /// spawns `watch` when `start_watcher` is true. Backfill is sent under the
    /// same lock that registers the socket, so a live page cannot overtake it.
    pub fn subscribe(
        &self,
        target: String,
        after: Option<EventId>,
        limit: usize,
        tx: mpsc::Sender<String>,
    ) -> (String, u64, bool) {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let state = inner.targets.entry(target.clone()).or_default();
        // A first subscriber with an explicit cursor must make the shared
        // watcher start there; `None` would start at the retained tail and
        // skip the reconnect gap.
        if state.cursor.is_none() {
            state.cursor = after;
        }
        let backfill = backfill(state, &target, after, limit.clamp(1, PAGE_LIMIT));
        if let Some(frame) = backfill {
            let _ = tx.try_send(frame);
        }
        state.subscribers.insert(id, tx);
        let start = !state.watching;
        if start {
            state.watching = true;
        }
        (target, id, start)
    }

    pub fn unsubscribe(&self, target: &str, id: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(state) = inner.targets.get_mut(target) {
            state.subscribers.remove(&id);
        }
    }
}

fn backfill(
    state: &TargetState,
    target: &str,
    after: Option<EventId>,
    limit: usize,
) -> Option<String> {
    let last = state.cursor;
    let oldest = state.oldest;
    let Some(after) = after else {
        return Some(
            json!({
                "type": "resync",
                "data": {
                    "reason": "tail",
                    "last_event_id": last,
                    "oldest_event_id": oldest,
                },
            })
            .to_string(),
        );
    };
    let buffered_oldest = state.recent.front().map(|event| event.event_id);
    if oldest.is_some_and(|oldest| after < oldest)
        || buffered_oldest.is_some_and(|buffer_oldest| after < buffer_oldest)
    {
        return Some(
            json!({
                "type": "resync",
                "data": {
                    "reason": "trimmed",
                    "last_event_id": last,
                    "oldest_event_id": oldest,
                },
            })
            .to_string(),
        );
    }
    let events: Vec<MatchEvent> = state
        .recent
        .iter()
        .filter(|event| event.event_id > after)
        .copied()
        .collect();
    // Never truncate a backfill: the client has no follow-up request for the
    // omitted middle. A cursor that needs more than the configured page is
    // resynced to the tail instead.
    if events.len() > limit {
        return Some(
            json!({
                "type": "resync",
                "data": {
                    "reason": "trimmed",
                    "last_event_id": last,
                    "oldest_event_id": oldest,
                },
            })
            .to_string(),
        );
    }
    // A reconnect can carry a cursor that is ahead of this process's watcher
    // (for example after a BFF restart). Never move the client cursor back.
    let next_after = match last {
        Some(last) if last >= after => Some(last),
        _ => Some(after),
    };
    Some(
        json!({
            "type": "events",
            "data": {
                "target": target,
                "events": events,
                "next_after": next_after,
                "oldest_event_id": oldest,
                "last_event_id": last,
                "has_more": false,
            },
        })
        .to_string(),
    )
}

/// Watches one target until it has no subscribers. The caller spawns this from
/// `subscribe`; a reconnect for the same target starts a fresh watcher.
pub async fn watch(hub: web::Data<EventHub>, target: String) {
    loop {
        let (cursor, has_subscribers) = {
            let inner = hub.inner.lock().unwrap_or_else(|p| p.into_inner());
            match inner.targets.get(&target) {
                Some(state) => (state.cursor, !state.subscribers.is_empty()),
                None => (None, false),
            }
        };
        if !has_subscribers {
            let mut inner = hub.inner.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(state) = inner.targets.get_mut(&target)
                && state.subscribers.is_empty()
            {
                state.watching = false;
                return;
            }
            continue;
        }
        match hub
            .app
            .events_with_wait(&target, cursor, PAGE_LIMIT, WAIT_MS)
            .await
        {
            Ok(page) => {
                let mut inner = hub.inner.lock().unwrap_or_else(|p| p.into_inner());
                let Some(state) = inner.targets.get_mut(&target) else {
                    return;
                };
                state.oldest = page.oldest_event_id;
                if let Some(last) = page.last_event_id {
                    state.cursor = Some(last);
                }
                for event in &page.events {
                    state.recent.push_back(*event);
                }
                while state.recent.len() > RECENT_LIMIT {
                    state.recent.pop_front();
                }
                state.last_error = None;
                if !page.events.is_empty() {
                    let frame = json!({"type": "events", "data": page}).to_string();
                    send_to_subscribers(state, &frame);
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

fn send_to_subscribers(state: &mut TargetState, frame: &str) {
    let mut failed = Vec::new();
    for (id, tx) in state.subscribers.iter() {
        if tx.try_send(frame.to_string()).is_err() {
            failed.push(*id);
        }
    }
    for id in failed {
        state.subscribers.remove(&id);
    }
}
