//! Bounded grid snapshots and updates for the existing private desk socket.
//!
//! A grid page subscribes with `grid=1` on `/api/v1/private/stream`. One
//! watcher per `(target, user)` reads the ledger grid list, diffs it against
//! the last delivered view and emits additive `GRID_SNAPSHOT` / `GRID_UPDATE`
//! / `GRID_ALERT` frames. A bounded per-user ring and cursor make reconnects
//! exact; a cursor outside the ring produces `{"type":"resync"}` followed by
//! a fresh `GRID_SNAPSHOT`.
//!
//! The ledger remains the authority. These frames are a bounded projection,
//! not a substitute for the scoped detail reads used before a write.

use std::collections::HashMap;
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use actix_web::web;
use futures::StreamExt;
use futures::stream;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;
use tokio::sync::Notify;

use crate::grid::GridJson;
use crate::grid::GridListJson;
use crate::grid::GridTargetJson;
use crate::private_limits::DeskSocketTx;
use crate::state::ApiError;
use crate::state::DemoApp;

const GRID_POLL_MIN: Duration = Duration::from_secs(1);
const GRID_POLL_MAX: Duration = Duration::from_secs(5);
const GRID_IDLE_GRACE: Duration = Duration::from_secs(30);
const GRID_POLL_CONCURRENCY: usize = 32;
const GRID_REPLAY_LIMIT: usize = 512;
const GRID_REPLAY_LIMIT_MAX: usize = 1_000;

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;
type GridFetch =
    Arc<dyn Fn(String, u64) -> BoxFuture<Result<GridListJson, ApiError>> + Send + Sync>;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |value| value.as_millis() as u64)
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GridStreamKey {
    target: String,
    user_id: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct GridAlertJson {
    #[serde(rename = "strategyId")]
    pub strategy_id: u64,
    #[serde(rename = "alertId")]
    pub alert_id: String,
    pub kind: String,
    pub severity: String,
    pub message: String,
    pub revision: u64,
    pub seq: u64,
    pub data: Value,
}

struct GridSubscriber {
    tx: DeskSocketTx,
    pending_resync: bool,
}

struct GridStreamState {
    subscribers: HashMap<u64, GridSubscriber>,
    list: Option<GridListJson>,
    seq: u64,
    floor: u64,
    ring: VecDeque<(u64, String)>,
    next_poll: Instant,
    idle_since: Option<Instant>,
    idle_streak: u32,
}

impl Default for GridStreamState {
    fn default() -> Self {
        Self {
            subscribers: HashMap::new(),
            list: None,
            seq: 0,
            floor: 0,
            ring: VecDeque::new(),
            next_poll: Instant::now(),
            idle_since: None,
            idle_streak: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GridStreamStats {
    pub accounts: usize,
    pub subscribers: usize,
    pub polls: u64,
    pub frames: u64,
}

/// Shared, lazily-woken projection of the ledger's per-user grid list.
pub struct GridStreamHub {
    fetch: GridFetch,
    inner: Mutex<HashMap<GridStreamKey, GridStreamState>>,
    next: AtomicU64,
    wake: Notify,
    min_interval: Duration,
    max_interval: Duration,
    idle_grace: Duration,
    polls: AtomicU64,
    frames: AtomicU64,
}

impl GridStreamHub {
    pub fn new(app: web::Data<DemoApp>) -> Arc<Self> {
        let fetch: GridFetch = Arc::new(move |target, user_id| {
            let app = app.clone();
            Box::pin(async move { app.grid_list(&target, user_id).await })
        });
        Self::with_fetch(fetch, GRID_POLL_MIN, GRID_POLL_MAX, GRID_IDLE_GRACE)
    }

    fn with_fetch(
        fetch: GridFetch,
        min_interval: Duration,
        max_interval: Duration,
        idle_grace: Duration,
    ) -> Arc<Self> {
        let min_interval = min_interval.max(Duration::from_millis(1));
        let max_interval = max_interval.max(min_interval);
        let hub = Arc::new(Self {
            fetch,
            inner: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
            wake: Notify::new(),
            min_interval,
            max_interval,
            idle_grace,
            polls: AtomicU64::new(0),
            frames: AtomicU64::new(0),
        });
        let poll = hub.clone();
        tokio::spawn(async move {
            poll_loop(poll).await;
        });
        hub
    }

    /// Registers one grid stream subscriber. Backfill/snapshot frames are
    /// enqueued under the hub lock so a live frame cannot overtake them.
    pub fn subscribe(
        &self,
        target: String,
        user_id: u64,
        after: Option<u64>,
        limit: usize,
        tx: DeskSocketTx,
    ) -> (GridStreamKey, u64) {
        let key = GridStreamKey { target, user_id };
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let limit = limit.clamp(1, GRID_REPLAY_LIMIT_MAX);
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let state = inner.entry(key.clone()).or_default();
        state.idle_since = None;
        state.idle_streak = 0;
        state.next_poll = Instant::now();
        let mut frames = Vec::new();
        let mut pending_resync = false;
        if let Some(list) = state.list.as_ref() {
            match after {
                None => frames.push(snapshot_frame(&key, list, state.seq)),
                Some(after) if after < state.floor || after > state.seq => {
                    let reason = if after < state.floor {
                        "grid_trimmed"
                    } else {
                        "grid_gap"
                    };
                    frames.push(resync_frame(&key, state.seq, state.floor, reason));
                    frames.push(snapshot_frame(&key, list, state.seq));
                }
                Some(after) => {
                    let backfill: Vec<String> = state
                        .ring
                        .iter()
                        .filter(|(seq, _)| *seq > after)
                        .map(|(_, frame)| frame.clone())
                        .collect();
                    if backfill.len() > limit {
                        frames.push(resync_frame(&key, state.seq, state.floor, "grid_trimmed"));
                        frames.push(snapshot_frame(&key, list, state.seq));
                    } else {
                        frames.extend(backfill);
                    }
                }
            }
        } else if after.is_some() {
            // The first successful poll will publish the snapshot; a caller
            // with a cursor gets an explicit resync before it.
            pending_resync = true;
        }
        for frame in frames {
            if !tx.send(frame) {
                tx.overload();
                break;
            }
        }
        state
            .subscribers
            .insert(id, GridSubscriber { tx, pending_resync });
        drop(inner);
        self.wake.notify_one();
        (key, id)
    }

    pub fn unsubscribe(&self, key: &GridStreamKey, id: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Some(state) = inner.get_mut(key) else {
            return;
        };
        state.subscribers.remove(&id);
        if state.subscribers.is_empty() {
            state.idle_since = Some(Instant::now());
        }
    }

    /// Match-event traffic is a low-latency hint; the ledger read is still
    /// authoritative. This resets the adaptive idle cadence for one target.
    pub fn refresh_target(&self, target: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        let mut armed = false;
        for (key, state) in inner.iter_mut() {
            if key.target == target && !state.subscribers.is_empty() {
                state.idle_streak = 0;
                state.next_poll = now;
                armed = true;
            }
        }
        drop(inner);
        if armed {
            self.wake.notify_one();
        }
    }

    pub fn stats(&self) -> GridStreamStats {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        GridStreamStats {
            accounts: inner.len(),
            subscribers: inner.values().map(|state| state.subscribers.len()).sum(),
            polls: self.polls.load(Ordering::Relaxed),
            frames: self.frames.load(Ordering::Relaxed),
        }
    }

    fn apply_poll(&self, key: &GridStreamKey, result: Result<GridListJson, ApiError>) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Some(state) = inner.get_mut(key) else {
            return;
        };
        if state.subscribers.is_empty() {
            return;
        }
        self.polls.fetch_add(1, Ordering::Relaxed);
        let list = match result {
            Ok(list) => list,
            Err(error) => {
                eprintln!(
                    "grid stream poll failed: target={} user={}: {}",
                    key.target, key.user_id, error.message
                );
                let (delay, streak) = next_cadence(
                    false,
                    state.idle_streak,
                    self.min_interval,
                    self.max_interval,
                );
                state.idle_streak = streak;
                state.next_poll = Instant::now() + delay;
                return;
            }
        };

        let mut changed = false;
        let mut emitted = 0u64;
        if let Some(previous) = state.list.clone() {
            if previous.policy != list.policy || !same_target_shape(&previous.target, &list.target)
            {
                // Policy/target metadata changes replace the whole list. The
                // snapshot is also retained in the ring so a cursor on either
                // side of the change converges without a REST read.
                state.seq = state.seq.saturating_add(1);
                let frame = snapshot_frame(key, &list, state.seq);
                push_ring(state, state.seq, frame.clone());
                let resync = resync_frame(key, state.seq, state.floor, "grid_gap");
                send_snapshot_to_all(state, &frame, &resync);
                emitted = emitted.saturating_add(1);
                changed = true;
            } else {
                let mut frames = Vec::new();
                for grid in &list.grids {
                    let old = previous
                        .grids
                        .iter()
                        .find(|old| old.strategy_id == grid.strategy_id);
                    if old == Some(grid) {
                        continue;
                    }
                    let changes = old
                        .map(|old| classify_changes(old, grid))
                        .unwrap_or_else(|| vec!["created"]);
                    let alerts = alerts_for_grid(grid);
                    let old_alerts = old.map(alerts_for_grid).unwrap_or_default();
                    state.seq = state.seq.saturating_add(1);
                    frames.push((
                        state.seq,
                        update_frame(key, &list, state.seq, grid, None, &changes, &alerts),
                    ));
                    for alert in &alerts {
                        let unchanged = old_alerts
                            .iter()
                            .find(|old| old.alert_id == alert.alert_id)
                            .is_some_and(|old| !alert_changed(old, alert));
                        if !unchanged {
                            state.seq = state.seq.saturating_add(1);
                            frames.push((
                                state.seq,
                                alert_frame(
                                    key,
                                    &list,
                                    state.seq,
                                    grid.strategy_id,
                                    grid.revision,
                                    grid.updated_seq,
                                    alert,
                                ),
                            ));
                        }
                    }
                }
                for removed in &previous.grids {
                    if list
                        .grids
                        .iter()
                        .any(|grid| grid.strategy_id == removed.strategy_id)
                    {
                        continue;
                    }
                    state.seq = state.seq.saturating_add(1);
                    frames.push((
                        state.seq,
                        update_frame(
                            key,
                            &list,
                            state.seq,
                            removed,
                            Some(removed),
                            &["removed"],
                            &[],
                        ),
                    ));
                }
                if !frames.is_empty() {
                    changed = true;
                    emitted = emitted.saturating_add(frames.len() as u64);
                    for (seq, frame) in frames {
                        push_ring(state, seq, frame.clone());
                        send_frame_to_all(state, &frame);
                    }
                }
            }
        } else {
            // First sample: use a time-based cursor floor so a stale cursor
            // from a previous BFF process cannot accidentally look current.
            state.seq = now_ms().max(1);
            state.floor = state.seq;
            let snapshot = snapshot_frame(key, &list, state.seq);
            let resync = resync_frame(key, state.seq, state.floor, "grid_gap");
            send_snapshot_to_all(state, &snapshot, &resync);
            emitted = emitted.saturating_add(1);
            changed = true;
        }
        state.list = Some(list);
        let (delay, streak) = next_cadence(
            changed,
            state.idle_streak,
            self.min_interval,
            self.max_interval,
        );
        state.idle_streak = streak;
        state.next_poll = Instant::now() + delay;
        if emitted > 0 {
            self.frames.fetch_add(emitted, Ordering::Relaxed);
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

fn push_ring(state: &mut GridStreamState, seq: u64, frame: String) {
    state.ring.push_back((seq, frame));
    while state.ring.len() > GRID_REPLAY_LIMIT {
        if let Some((dropped, _)) = state.ring.pop_front() {
            state.floor = state.floor.max(dropped);
        }
    }
}

fn send_frame_to_all(state: &mut GridStreamState, frame: &str) {
    let mut failed = Vec::new();
    for (id, subscriber) in state.subscribers.iter_mut() {
        if !subscriber.tx.send(frame.to_string()) {
            subscriber.tx.overload();
            failed.push(*id);
        }
    }
    for id in failed {
        state.subscribers.remove(&id);
    }
    if state.subscribers.is_empty() && state.idle_since.is_none() {
        state.idle_since = Some(Instant::now());
    }
}

fn send_snapshot_to_all(state: &mut GridStreamState, snapshot: &str, resync: &str) {
    let mut failed = Vec::new();
    for (id, subscriber) in state.subscribers.iter_mut() {
        if subscriber.pending_resync {
            let _ = subscriber.tx.send(resync.to_string());
            subscriber.pending_resync = false;
        }
        if !subscriber.tx.send(snapshot.to_string()) {
            subscriber.tx.overload();
            failed.push(*id);
        }
    }
    for id in failed {
        state.subscribers.remove(&id);
    }
    if state.subscribers.is_empty() && state.idle_since.is_none() {
        state.idle_since = Some(Instant::now());
    }
}

async fn poll_loop(hub: Arc<GridStreamHub>) {
    loop {
        let now = Instant::now();
        let (due, next_wait) = {
            let mut inner = hub.inner.lock().unwrap_or_else(|p| p.into_inner());
            inner.retain(|_, state| {
                if !state.subscribers.is_empty() {
                    return true;
                }
                state
                    .idle_since
                    .is_some_and(|since| now.duration_since(since) < hub.idle_grace)
            });
            let mut due = Vec::new();
            let mut next_wait: Option<Instant> = None;
            for (key, state) in inner.iter() {
                if state.subscribers.is_empty() {
                    if let Some(since) = state.idle_since {
                        let at = since + hub.idle_grace;
                        next_wait = Some(next_wait.map_or(at, |current: Instant| current.min(at)));
                    }
                    continue;
                }
                if state.next_poll <= now {
                    due.push(key.clone());
                } else {
                    next_wait = Some(next_wait.map_or(state.next_poll, |current: Instant| {
                        current.min(state.next_poll)
                    }));
                }
            }
            (due, next_wait)
        };
        if !due.is_empty() {
            let fetch = hub.fetch.clone();
            let results = stream::iter(due.into_iter().map(|key| {
                let fetch = fetch.clone();
                async move {
                    let result = fetch(key.target.clone(), key.user_id).await;
                    (key, result)
                }
            }))
            .buffer_unordered(GRID_POLL_CONCURRENCY)
            .collect::<Vec<_>>()
            .await;
            for (key, result) in results {
                hub.apply_poll(&key, result);
            }
            continue;
        }
        match next_wait {
            Some(at) => {
                let delay = at.saturating_duration_since(Instant::now());
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = hub.wake.notified() => {}
                }
            }
            None => hub.wake.notified().await,
        }
    }
}

fn same_target_shape(left: &Option<GridTargetJson>, right: &Option<GridTargetJson>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => {
            left.target == right.target
                && left.symbol == right.symbol
                && left.display_symbol == right.display_symbol
                && left.base_asset == right.base_asset
                && left.quote_asset == right.quote_asset
                && left.base_asset_id == right.base_asset_id
                && left.quote_asset_id == right.quote_asset_id
                && left.price_tick == right.price_tick
                && left.price_decimals == right.price_decimals
                && left.quantity_step == right.quantity_step
                && left.quantity_decimals == right.quantity_decimals
                && left.phase == right.phase
        }
        _ => false,
    }
}

fn classify_changes(old: &GridJson, new: &GridJson) -> Vec<&'static str> {
    let mut changes = Vec::new();
    let fill_changed = old.filled_qty != new.filled_qty || old.cancelled_qty != new.cancelled_qty;
    let funds_changed = old.funds != new.funds;
    let risk_changed = old.take_profit_price != new.take_profit_price
        || old.stop_loss_price != new.stop_loss_price
        || old.range_action != new.range_action
        || old.config_fingerprint != new.config_fingerprint;
    let state_changed = old.status != new.status
        || old.fence_target != new.fence_target
        || old.stop_reason != new.stop_reason
        || old.reference_price != new.reference_price
        || old.last_decision_id != new.last_decision_id
        || old.terminal_seq != new.terminal_seq
        || old.start_trigger_price != new.start_trigger_price
        || old.start_trigger_direction != new.start_trigger_direction;
    if risk_changed {
        changes.push("risk");
    }
    if state_changed {
        changes.push("state");
    }
    if old.working_children != new.working_children {
        changes.push("children");
        changes.push("ladder");
    }
    if old.dormant_levels != new.dormant_levels {
        changes.push("dormant");
        changes.push("ladder");
    }
    if fill_changed {
        changes.push("fills");
        changes.push("pnl");
    }
    if old.pending_action != new.pending_action {
        changes.push("pending_action");
    }
    if funds_changed {
        changes.push("funds");
        if !fill_changed {
            changes.push("transfers");
        }
    }
    if changes.is_empty() && old.revision != new.revision {
        changes.push("state");
    }
    if old.updated_seq != new.updated_seq {
        changes.push("updated");
    }
    if changes.is_empty() {
        changes.push("updated");
    }
    changes
}

fn alerts_for_grid(grid: &GridJson) -> Vec<GridAlertJson> {
    let mut alerts = Vec::new();
    if let Some(pending) = &grid.pending_action {
        let critical = matches!(pending.kind.as_str(), "close" | "child_missing");
        alerts.push(GridAlertJson {
            strategy_id: grid.strategy_id,
            alert_id: format!("pending:{}:{}", pending.kind, pending.reason),
            kind: "pending_action".to_string(),
            severity: if critical { "critical" } else { "warning" }.to_string(),
            message: format!("Pending {}: {}", pending.kind, pending.reason),
            revision: grid.revision,
            seq: grid.updated_seq,
            data: json!({
                "pendingKind": pending.kind,
                "reason": pending.reason,
                "level": pending.level,
                "side": pending.side,
                "qty": pending.qty,
                "price": pending.price,
                "fillSeq": pending.fill_seq,
            }),
        });
        if grid.fence_target == "close" {
            alerts.push(GridAlertJson {
                strategy_id: grid.strategy_id,
                alert_id: "close_blocked".to_string(),
                kind: "close_blocked".to_string(),
                severity: "warning".to_string(),
                message: format!("Close is blocked: {}", pending.reason),
                revision: grid.revision,
                seq: grid.updated_seq,
                data: json!({
                    "reason": pending.reason,
                    "pendingKind": pending.kind,
                    "level": pending.level,
                }),
            });
        }
    }
    if grid.status == "stopping" {
        let label = match grid.fence_target.as_str() {
            "close" => "Closing",
            "pause" => "Pausing",
            "stop" => "Stopping",
            _ => "Draining",
        };
        let children = grid.working_children;
        alerts.push(GridAlertJson {
            strategy_id: grid.strategy_id,
            alert_id: format!("drain:{}", grid.fence_target),
            kind: "drain".to_string(),
            severity: "info".to_string(),
            message: format!(
                "{label}: {children} working {} remaining",
                if children == 1 { "child" } else { "children" }
            ),
            revision: grid.revision,
            seq: grid.updated_seq,
            data: json!({
                "fenceTarget": grid.fence_target,
                "status": grid.status,
                "workingChildren": children,
            }),
        });
    }
    if grid.status == "failed" {
        alerts.push(GridAlertJson {
            strategy_id: grid.strategy_id,
            alert_id: "failed".to_string(),
            kind: "failed".to_string(),
            severity: "critical".to_string(),
            message: format!(
                "Strategy failed: {}",
                grid.stop_reason.as_deref().unwrap_or("unknown")
            ),
            revision: grid.revision,
            seq: grid.updated_seq,
            data: json!({ "stopReason": grid.stop_reason }),
        });
    }
    if let Some(reason) = grid.stop_reason.as_deref()
        && matches!(reason, "take_profit" | "stop_loss" | "range_exit")
    {
        alerts.push(GridAlertJson {
            strategy_id: grid.strategy_id,
            alert_id: format!("risk_exit:{reason}"),
            kind: "risk_exit".to_string(),
            severity: "info".to_string(),
            message: match reason {
                "take_profit" => "Take-profit triggered".to_string(),
                "stop_loss" => "Stop-loss triggered".to_string(),
                _ => "Range exit triggered".to_string(),
            },
            revision: grid.revision,
            seq: grid.updated_seq,
            data: json!({
                "stopReason": reason,
                "fenceTarget": grid.fence_target,
                "status": grid.status,
            }),
        });
    }
    if !grid.dormant_levels.is_empty() {
        alerts.push(GridAlertJson {
            strategy_id: grid.strategy_id,
            alert_id: "dormant".to_string(),
            kind: "dormant".to_string(),
            severity: "warning".to_string(),
            message: format!(
                "{} ladder {} dormant after post-only rejection",
                grid.dormant_levels.len(),
                if grid.dormant_levels.len() == 1 {
                    "level is"
                } else {
                    "levels are"
                }
            ),
            revision: grid.revision,
            seq: grid.updated_seq,
            data: json!({ "levels": grid.dormant_levels }),
        });
    }
    alerts
}

fn alert_changed(old: &GridAlertJson, new: &GridAlertJson) -> bool {
    old.kind != new.kind
        || old.severity != new.severity
        || old.message != new.message
        || old.data != new.data
}

fn snapshot_frame(key: &GridStreamKey, list: &GridListJson, seq: u64) -> String {
    let alerts: Vec<GridAlertJson> = list.grids.iter().flat_map(alerts_for_grid).collect();
    json!({
        "e": "GRID_SNAPSHOT",
        "E": now_ms(),
        "target": key.target,
        "user_id": key.user_id,
        "gridSeq": seq,
        "cursor": seq,
        "ledgerSeq": list.seq,
        "policy": &list.policy,
        "gridTarget": &list.target,
        "grids": &list.grids,
        "alerts": alerts,
    })
    .to_string()
}

fn resync_frame(key: &GridStreamKey, seq: u64, floor: u64, reason: &str) -> String {
    json!({
        "type": "resync",
        "data": {
            "reason": reason,
            "target": key.target,
            "user_id": key.user_id,
            "gridSeq": seq,
            "cursor": seq,
            "oldestGridSeq": floor,
            "lastGridSeq": seq,
        },
    })
    .to_string()
}

#[allow(clippy::too_many_arguments)]
fn update_frame(
    key: &GridStreamKey,
    list: &GridListJson,
    seq: u64,
    grid: &GridJson,
    removed: Option<&GridJson>,
    changes: &[&str],
    alerts: &[GridAlertJson],
) -> String {
    let current = removed.unwrap_or(grid);
    let kind = changes.first().copied().unwrap_or("updated");
    json!({
        "e": "GRID_UPDATE",
        "E": now_ms(),
        "target": key.target,
        "user_id": key.user_id,
        "gridSeq": seq,
        "cursor": seq,
        "ledgerSeq": list.seq,
        "strategyId": current.strategy_id,
        "revision": current.revision,
        "seq": current.updated_seq,
        "kind": kind,
        "changes": changes,
        "grid": if removed.is_some() { Value::Null } else { json!(grid) },
        "alerts": alerts,
    })
    .to_string()
}

fn alert_frame(
    key: &GridStreamKey,
    list: &GridListJson,
    seq: u64,
    strategy_id: u64,
    revision: u64,
    ledger_updated_seq: u64,
    alert: &GridAlertJson,
) -> String {
    json!({
        "e": "GRID_ALERT",
        "E": now_ms(),
        "target": key.target,
        "user_id": key.user_id,
        "gridSeq": seq,
        "cursor": seq,
        "ledgerSeq": list.seq,
        "strategyId": strategy_id,
        "revision": revision,
        "seq": ledger_updated_seq,
        "alertId": alert.alert_id,
        "kind": alert.kind,
        "severity": alert.severity,
        "message": alert.message,
        "data": alert.data,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::GridPolicyJson;
    use serde_json::from_str;
    use std::sync::atomic::AtomicUsize;

    fn sample_list(strategy_id: u64, status: &str, pending: bool) -> GridListJson {
        let mut grid: GridJson = serde_json::from_str(
            r#"{
                "strategy_id":1,
                "user_id":7,
                "target":"gbpusd",
                "ledger_target":42,
                "client_strategy_id":"g1",
                "symbol":"GBP/USD",
                "base_asset":"GBP",
                "quote_asset":"USD",
                "product":"spot",
                "mode":"long",
                "spacing":"arithmetic",
                "lower_price":"1.29800",
                "upper_price":"1.30200",
                "grid_count":8,
                "quantity_per_grid":"7.69",
                "leverage":1,
                "reference_price":"1.30000",
                "status":"active",
                "fence_target":"none",
                "stop_reason":null,
                "revision":1,
                "take_profit_price":"1.30100",
                "stop_loss_price":"1.29900",
                "start_trigger_price":null,
                "start_trigger_direction":null,
                "range_action":"pause",
                "working_children":8,
                "filled_qty":"0",
                "cancelled_qty":"0",
                "dormant_levels":[],
                "pending_action":null,
                "last_decision_id":null,
                "config_fingerprint":"0000000000000001",
                "funds":[{"asset":"USD","available":"0","held":"10","reserved":"0","takeable":"0"}],
                "created_ts_ms":1,
                "updated_seq":1,
                "terminal_seq":null
            }"#,
        )
        .unwrap();
        grid.strategy_id = strategy_id;
        grid.status = status.to_string();
        if pending {
            grid.fence_target = "close".to_string();
            grid.pending_action = Some(crate::grid::GridPendingActionJson {
                kind: "close".to_string(),
                reason: "child_missing".to_string(),
                revision: 1,
                level: Some(2),
                side: Some("sell".to_string()),
                qty: "1".parse().unwrap(),
                price: "1.30000".parse().unwrap(),
                fill_seq: 3,
            });
        }
        let mut target: GridTargetJson = serde_json::from_str(
            r#"{
                "target":"gbpusd",
                "symbol":"GBPUSD",
                "display_symbol":"GBP/USD",
                "base_asset":"GBP",
                "quote_asset":"USD",
                "base_asset_id":1,
                "quote_asset_id":2,
                "price_tick":"0.00001",
                "price_decimals":5,
                "quantity_step":"0.01",
                "quantity_decimals":2,
                "phase":"trading",
                "suggested_lower":"1.29800",
                "suggested_upper":"1.30200",
                "suggested_reference":"1.30000",
                "suggested_quantity":"7.69"
            }"#,
        )
        .unwrap();
        target.suggested_reference = Some("1.30000".parse().unwrap());
        let policy: GridPolicyJson = serde_json::from_str(
            r#"{
                "enabled":true,
                "max_grids_per_user":10,
                "max_children_per_grid":200,
                "max_active_grids":10000,
                "max_grids_per_symbol":200,
                "max_same_fingerprint":32,
                "max_trigger_bucket":64,
                "max_tp_sl_bucket":64,
                "price_bucket_ticks":100,
                "max_grid_children_per_user":2000,
                "max_grid_children_per_symbol":1000,
                "reserved_risk_slots":8,
                "entries_enabled":true
            }"#,
        )
        .unwrap();
        GridListJson {
            policy,
            target: Some(target),
            grids: vec![grid],
            seq: 7,
        }
    }

    async fn next_frame(inbox: &mut crate::private_limits::DeskSocketInbox) -> Value {
        let frame = tokio::time::timeout(Duration::from_secs(2), inbox.frames.recv())
            .await
            .expect("grid frame timed out")
            .expect("grid frame channel closed");
        from_str(&frame).unwrap()
    }

    #[tokio::test]
    async fn snapshot_has_seq_and_unbounded_policy_and_alerts() {
        let initial = sample_list(1, "active", true);
        let fetch: GridFetch = Arc::new(move |_target, _user| {
            let list = initial.clone();
            Box::pin(async move { Ok(list) })
        });
        let hub = GridStreamHub::with_fetch(
            fetch,
            Duration::from_millis(20),
            Duration::from_millis(100),
            GRID_IDLE_GRACE,
        );
        let (tx, mut inbox) = DeskSocketTx::channel(16);
        let (key, id) = hub.subscribe("gbpusd".to_string(), 7, None, 500, tx);
        let snapshot = next_frame(&mut inbox).await;
        assert_eq!(snapshot["e"], "GRID_SNAPSHOT");
        assert_eq!(snapshot["target"], "gbpusd");
        assert_eq!(snapshot["user_id"], 7);
        assert_eq!(snapshot["gridSeq"], snapshot["cursor"]);
        assert!(snapshot["gridSeq"].as_u64().unwrap() > 0);
        assert_eq!(snapshot["grids"][0]["strategy_id"], 1);
        assert_eq!(snapshot["policy"]["enabled"], true);
        assert_eq!(snapshot["gridTarget"]["price_tick"], "0.00001");
        let alerts = snapshot["alerts"].as_array().unwrap();
        assert!(alerts.iter().any(|alert| alert["kind"] == "pending_action"));
        assert!(alerts.iter().any(|alert| alert["kind"] == "close_blocked"));
        hub.unsubscribe(&key, id);
        let stats = hub.stats();
        assert_eq!(stats.accounts, 1);
        assert_eq!(stats.subscribers, 0);
    }

    #[tokio::test]
    async fn update_alert_cursor_backfill_and_resync_share_one_sequence() {
        let state = Arc::new(Mutex::new(sample_list(1, "active", false)));
        let fetch_state = state.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let fetch_calls = calls.clone();
        let fetch: GridFetch = Arc::new(move |_target, _user| {
            fetch_calls.fetch_add(1, Ordering::Relaxed);
            let list = fetch_state.lock().unwrap().clone();
            Box::pin(async move { Ok(list) })
        });
        let hub = GridStreamHub::with_fetch(
            fetch,
            Duration::from_millis(5),
            Duration::from_millis(25),
            GRID_IDLE_GRACE,
        );
        let (tx, mut inbox) = DeskSocketTx::channel(64);
        let (key, id) = hub.subscribe("gbpusd".to_string(), 7, None, 500, tx);
        let snapshot = next_frame(&mut inbox).await;
        let initial_cursor = snapshot["cursor"].as_u64().unwrap();

        *state.lock().unwrap() = sample_list(1, "stopping", false);
        let update = next_frame(&mut inbox).await;
        assert_eq!(update["e"], "GRID_UPDATE");
        assert_eq!(update["strategyId"], 1);
        assert_eq!(update["changes"][0], "state");
        let alert = loop {
            let frame = next_frame(&mut inbox).await;
            if frame["e"] == "GRID_ALERT" {
                break frame;
            }
        };
        assert_eq!(alert["kind"], "drain");
        assert!(alert["cursor"].as_u64().unwrap() > initial_cursor);

        let (tx2, mut inbox2) = DeskSocketTx::channel(16);
        let (key2, id2) = hub.subscribe("gbpusd".to_string(), 7, Some(initial_cursor), 500, tx2);
        let replayed = next_frame(&mut inbox2).await;
        assert_eq!(replayed["e"], "GRID_UPDATE");
        assert_eq!(replayed["cursor"], update["cursor"]);

        let (tx3, mut inbox3) = DeskSocketTx::channel(16);
        let (key3, id3) = hub.subscribe("gbpusd".to_string(), 7, Some(u64::MAX), 500, tx3);
        let resync = next_frame(&mut inbox3).await;
        assert_eq!(resync["type"], "resync");
        assert_eq!(resync["data"]["reason"], "grid_gap");
        let fresh = next_frame(&mut inbox3).await;
        assert_eq!(fresh["e"], "GRID_SNAPSHOT");
        assert_eq!(fresh["cursor"], alert["cursor"]);
        assert!(calls.load(Ordering::Relaxed) >= 1);
        hub.unsubscribe(&key, id);
        hub.unsubscribe(&key2, id2);
        hub.unsubscribe(&key3, id3);
    }

    #[tokio::test]
    async fn policy_change_replaces_the_snapshot_and_updates_alerts() {
        let state = Arc::new(Mutex::new(sample_list(1, "active", false)));
        let fetch_state = state.clone();
        let fetch: GridFetch = Arc::new(move |_target, _user| {
            let list = fetch_state.lock().unwrap().clone();
            Box::pin(async move { Ok(list) })
        });
        let hub = GridStreamHub::with_fetch(
            fetch,
            Duration::from_millis(5),
            Duration::from_millis(20),
            GRID_IDLE_GRACE,
        );
        let (tx, mut inbox) = DeskSocketTx::channel(16);
        let (key, id) = hub.subscribe("gbpusd".to_string(), 7, None, 500, tx);
        let first = next_frame(&mut inbox).await;
        assert_eq!(first["e"], "GRID_SNAPSHOT");
        let mut changed = sample_list(1, "active", false);
        changed.policy.max_grids_per_user = 5;
        changed.target.as_mut().unwrap().price_decimals = 5;
        // A suggestion tick is not a shape change and must not emit a snapshot.
        changed.target.as_mut().unwrap().suggested_reference = Some("1.30000".parse().unwrap());
        *state.lock().unwrap() = changed;
        let replacement = next_frame(&mut inbox).await;
        assert_eq!(replacement["e"], "GRID_SNAPSHOT");
        assert_eq!(replacement["policy"]["max_grids_per_user"], 5);
        // The policy change emits one replacement snapshot; no duplicate
        // snapshot follows from the suggestion-only change.
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(inbox.frames.try_recv().is_err());
        hub.unsubscribe(&key, id);
    }

    #[test]
    fn cadence_backs_off_and_resets_on_change() {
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
}
