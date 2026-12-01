//! One WebSocket connection: control protocol, subscriptions, snapshots and
//! per-connection backpressure.

use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use actix_ws::CloseCode;
use actix_ws::CloseReason;
use actix_ws::Message;
use actix_ws::MessageStream;
use actix_ws::Session;
use bytes::Bytes;
use futures_util::StreamExt;
use tokio::sync::broadcast;
use tokio::sync::mpsc;
use tokio::sync::watch;

use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::OrderSide;

use crate::config::Config;
use crate::config::FeedProfile;
use crate::config::MAX_HISTORY_SNAPSHOT_BARS;
use crate::config::SymbolSpec;
use crate::feed::Registry;
use crate::feed::SharedState;
use crate::feed::Stats;
use crate::feed::SymbolRuntime;
use crate::protocol;
use crate::protocol::ControlMessage;
use crate::protocol::ProtocolError;
use crate::protocol::StreamKind;

/// Messages handed to the writer half of the session.
pub enum Outbound {
    Frame(Bytes),
    Close(u16, String),
}

/// Commands to the one multiplexed forward task owned by a connection.
pub(crate) enum ForwardCommand {
    Add {
        key: String,
        receiver: broadcast::Receiver<Bytes>,
        guard: SubscriptionGuard,
        latest_value: bool,
        conflation: Option<Duration>,
        budget: Option<Arc<FrameBudget>>,
    },
    Remove {
        key: String,
    },
}

/// A stream that has passed every pre-subscription check. Keeping the runtime
/// alongside the parsed spec makes an entire SUBSCRIBE request atomic: no
/// subscription is mutated until every name in the request validates.
struct ValidatedStream {
    spec: protocol::StreamSpec,
    runtime: Arc<SymbolRuntime>,
}

/// Per-connection context cloned from the server state.
pub struct SessionCtx {
    pub config: Arc<Config>,
    pub symbols: Arc<HashMap<String, Arc<SymbolRuntime>>>,
    pub registry: Arc<Mutex<Registry>>,
    pub stats: Arc<Stats>,
    pub stop: watch::Receiver<bool>,
    pub combined: bool,
    pub profile: FeedProfile,
    /// Fast connections are pinned to the symbol in the request path.
    pub restrict_symbol: Option<String>,
    /// Terminal-only budget for conflatable display frames.
    pub frame_budget: Option<Arc<FrameBudget>>,
    /// Per-connection/per-process queued-byte budget.
    pub queue_budget: Arc<QueueBudget>,
    /// One multiplexed forward task per connection; set when the session runs.
    pub(crate) forward_tx: Option<mpsc::Sender<ForwardCommand>>,
    pub initial: Vec<String>,
}

/// Fixed-window per-connection budget for terminal display frames.
pub struct FrameBudget {
    limit: u64,
    window: Mutex<(Instant, u64)>,
}

impl FrameBudget {
    pub fn new(limit: u64) -> Self {
        Self {
            limit,
            window: Mutex::new((Instant::now(), 0)),
        }
    }

    /// Returns false when this second's budget is exhausted.
    pub fn allow(&self) -> bool {
        if self.limit == 0 {
            return true;
        }
        let mut window = self.window.lock().expect("frame budget lock");
        let now = Instant::now();
        if now.duration_since(window.0) >= Duration::from_secs(1) {
            *window = (now, 0);
        }
        window.1 = window.1.saturating_add(1);
        window.1 <= self.limit
    }
}

/// Decrements the connection counters when the session ends.
pub struct ConnectionGuard {
    stats: Arc<Stats>,
    profile: FeedProfile,
}

impl ConnectionGuard {
    /// Atomically reserves one connection slot. Returns `None` when full.
    pub fn try_acquire(stats: Arc<Stats>, profile: FeedProfile, limit: usize) -> Option<Self> {
        let mut current = stats.connections.load(Ordering::Relaxed);
        loop {
            if current >= limit as u64 {
                stats.connection_rejections.fetch_add(1, Ordering::Relaxed);
                match profile {
                    FeedProfile::Fast => {
                        stats
                            .fast_connections_rejected
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    FeedProfile::Terminal => {
                        stats
                            .terminal_connections_rejected
                            .fetch_add(1, Ordering::Relaxed);
                    }
                }
                return None;
            }
            match stats.connections.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
        match profile {
            FeedProfile::Fast => {
                stats.fast_connections.fetch_add(1, Ordering::Relaxed);
            }
            FeedProfile::Terminal => {
                stats.terminal_connections.fetch_add(1, Ordering::Relaxed);
            }
        }
        Some(Self { stats, profile })
    }
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.stats.connections.fetch_sub(1, Ordering::Relaxed);
        match self.profile {
            FeedProfile::Fast => {
                self.stats.fast_connections.fetch_sub(1, Ordering::Relaxed);
            }
            FeedProfile::Terminal => {
                self.stats
                    .terminal_connections
                    .fetch_sub(1, Ordering::Relaxed);
            }
        }
    }
}

/// Per-connection queued-byte accounting with a process-wide ceiling.
///
/// Counts are not enough: one large depth frame can exceed a small queue's
/// memory while using only a handful of slots. Senders reserve bytes before
/// enqueueing and the session releases them after writing (or on drop).
#[derive(Debug)]
pub struct QueueBudget {
    used: std::sync::atomic::AtomicU64,
    per_connection: u64,
    global_limit: u64,
    stats: Arc<Stats>,
}

impl QueueBudget {
    pub fn new(per_connection: usize, global_limit: usize, stats: Arc<Stats>) -> Self {
        Self {
            used: std::sync::atomic::AtomicU64::new(0),
            per_connection: per_connection as u64,
            global_limit: global_limit as u64,
            stats,
        }
    }

    /// Reserves `bytes` against both the connection and process budgets.
    pub fn try_reserve(&self, bytes: u64) -> bool {
        if bytes == 0 {
            return true;
        }
        if !reserve_under(&self.used, self.per_connection, bytes) {
            return false;
        }
        if !reserve_under(&self.stats.queue_bytes, self.global_limit, bytes) {
            self.used.fetch_sub(bytes, Ordering::Relaxed);
            return false;
        }
        self.stats.queue_bytes_peak.fetch_max(
            self.stats.queue_bytes.load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
        true
    }

    pub fn release(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        self.used.fetch_sub(bytes, Ordering::Relaxed);
        self.stats.queue_bytes.fetch_sub(bytes, Ordering::Relaxed);
    }
}

impl Drop for QueueBudget {
    fn drop(&mut self) {
        let used = self.used.swap(0, Ordering::Relaxed);
        if used > 0 {
            self.stats.queue_bytes.fetch_sub(used, Ordering::Relaxed);
        }
    }
}

/// CAS-reserves against a per-owner counter; the process-wide counter is
/// advisory and always admits the reservation. If the global ceiling is
/// exceeded the caller should treat the connection as slow instead of
/// allowing unbounded aggregate growth; the per-connection cap remains the
/// hard bound.
fn reserve_under(counter: &std::sync::atomic::AtomicU64, limit: u64, bytes: u64) -> bool {
    let mut current = counter.load(Ordering::Relaxed);
    loop {
        if current.saturating_add(bytes) > limit {
            return false;
        }
        match counter.compare_exchange_weak(
            current,
            current + bytes,
            Ordering::AcqRel,
            Ordering::Relaxed,
        ) {
            Ok(_) => return true,
            Err(actual) => current = actual,
        }
    }
}

/// Runs one WebSocket session until the client, the service or a limit closes it.
pub async fn run(
    mut session: Session,
    mut stream: MessageStream,
    mut ctx: SessionCtx,
    _guard: ConnectionGuard,
) {
    let (out_tx, mut out_rx) = mpsc::channel::<Outbound>(ctx.config.queue.max(1));
    let forward_capacity = ctx
        .profile
        .max_streams(&ctx.config)
        .saturating_mul(2)
        .max(64);
    let (forward_tx, forward_rx) = mpsc::channel::<ForwardCommand>(forward_capacity);
    ctx.forward_tx = Some(forward_tx);
    let forward_task = tokio::spawn(forward_mux(
        forward_rx,
        out_tx.clone(),
        ctx.combined,
        ctx.stats.clone(),
        ctx.queue_budget.clone(),
        ctx.config.queue.max(1),
    ));
    let mut subscriptions: HashSet<String> = HashSet::new();
    let mut limiter = RateLimiter::new(5);
    let mut close: Option<CloseReason> = None;
    let mut last_pong = Instant::now();
    let mut stop = ctx.stop.clone();

    // Subscribe to streams requested at connect time (raw/combined URL forms).
    // Validate the whole set first, then apply it, so a bad name cannot leave a
    // partially established connection.
    let mut validated: Vec<ValidatedStream> = Vec::with_capacity(ctx.initial.len());
    for name in &ctx.initial {
        match validate_stream(&ctx, name) {
            Ok(stream) => validated.push(stream),
            Err(error) => {
                close = Some(CloseReason {
                    code: CloseCode::Policy,
                    description: Some(error.message),
                });
                break;
            }
        }
    }
    if close.is_none() {
        let mut new_keys = std::collections::BTreeSet::new();
        for stream in &validated {
            if !subscriptions.contains(&stream.spec.key) {
                new_keys.insert(stream.spec.key.clone());
            }
        }
        if subscriptions.len() + new_keys.len() > ctx.profile.max_streams(&ctx.config) {
            close = Some(CloseReason {
                code: CloseCode::Policy,
                description: Some("subscription limit exceeded".to_string()),
            });
        } else {
            for stream in &validated {
                if subscribe(&ctx, stream, &out_tx, &mut subscriptions).is_err() {
                    close = Some(CloseReason {
                        code: CloseCode::Policy,
                        description: Some("global subscription limit reached".to_string()),
                    });
                    break;
                }
            }
        }
    }

    let ping_period = ctx.config.ping_interval;
    let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + ping_period, ping_period);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let rotate_at = tokio::time::Instant::now() + ctx.config.connection_lifetime;
    let pong_timeout = ctx.config.pong_timeout;
    let write_timeout = ctx.config.write_timeout;
    let mut rate_violations = 0_u32;

    while close.is_none() {
        tokio::select! {
            _ = stop.changed() => {
                close = Some(CloseReason { code: CloseCode::Away, description: Some("service stopping".into()) });
            }
            _ = ping.tick() => {
                if !matches!(
                    tokio::time::timeout(write_timeout, session.ping(b"")).await,
                    Ok(Ok(()))
                ) {
                    break;
                }
            }
            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(last_pong + pong_timeout)) => {
                ctx.stats.close_code_policy.fetch_add(1, Ordering::Relaxed);
                close = Some(CloseReason { code: CloseCode::Policy, description: Some("pong timeout".into()) });
            }
            _ = tokio::time::sleep_until(rotate_at) => {
                close = Some(CloseReason { code: CloseCode::Normal, description: Some("24h limit".into()) });
            }
            message = stream.next() => match message {
                Some(Ok(message)) => {
                    if !limiter.allow() {
                        ctx.stats.frame_rate_limited.fetch_add(1, Ordering::Relaxed);
                        rate_violations = rate_violations.saturating_add(1);
                        send_control(
                            &ctx,
                            &out_tx,
                            protocol::control_error(
                                &ProtocolError {
                                    code: 3,
                                    message: "too many messages".to_string(),
                                },
                                None,
                            ),
                        );
                        if rate_violations >= 5 {
                            close = Some(CloseReason {
                                code: CloseCode::Policy,
                                description: Some("message rate limit exceeded".into()),
                            });
                        }
                        continue;
                    }
                    rate_violations = 0;
                    match message {
                        Message::Text(text) => {
                            handle_control(&ctx, &text, &out_tx, &mut subscriptions);
                        }
                        Message::Pong(_) => last_pong = Instant::now(),
                        Message::Ping(payload) => {
                            let sent = tokio::time::timeout(write_timeout, session.pong(&payload)).await;
                            if !matches!(sent, Ok(Ok(()))) {
                                break;
                            }
                        }
                        Message::Close(_) => break,
                        Message::Continuation(_) | Message::Binary(_) => {
                            close = Some(CloseReason {
                                code: CloseCode::from(1003),
                                description: Some("unsupported frame".into()),
                            });
                        }
                        _ => {}
                    }
                }
                None => break,
                Some(Err(_)) => break,
            },
            out = out_rx.recv() => match out {
                Some(Outbound::Frame(frame)) => {
                    ctx.queue_budget.release(frame.len() as u64);
                    let text = String::from_utf8(frame.to_vec()).expect("JSON payload is UTF-8");
                    match tokio::time::timeout(write_timeout, session.text(text)).await {
                        Ok(Ok(())) => {}
                        _ => {
                            close = Some(CloseReason {
                                code: CloseCode::from(1013),
                                description: Some("write timeout".into()),
                            });
                            break;
                        }
                    }
                }
                Some(Outbound::Close(code, reason)) => {
                    close = Some(CloseReason { code: CloseCode::from(code), description: Some(reason) });
                }
                None => break,
            },
        }
    }

    forward_task.abort();
    subscriptions.clear();
    let reason = close.unwrap_or(CloseReason {
        code: CloseCode::Normal,
        description: None,
    });
    let _ = tokio::time::timeout(write_timeout, session.close(Some(reason))).await;
}

fn handle_control(
    ctx: &SessionCtx,
    text: &str,
    out_tx: &mpsc::Sender<Outbound>,
    subscriptions: &mut HashSet<String>,
) {
    let control = match serde_json::from_str::<ControlMessage>(text) {
        Ok(control) => control,
        Err(_) => {
            send_control(
                ctx,
                out_tx,
                protocol::control_error(
                    &ProtocolError {
                        code: 1,
                        message: "invalid request".to_string(),
                    },
                    None,
                ),
            );
            return;
        }
    };
    match control {
        ControlMessage::Subscribe { params, id } => {
            // Validate every name (parse, fast-symbol restriction and runtime)
            // before touching any subscription. A mixed-symbol request on a
            // fast connection must not leave earlier streams subscribed.
            let validated: Vec<ValidatedStream> = match params
                .iter()
                .map(|name| validate_stream(ctx, name))
                .collect()
            {
                Ok(streams) => streams,
                Err(error) => {
                    send_control(ctx, out_tx, protocol::control_error(&error, Some(&id)));
                    return;
                }
            };
            let mut new_keys = std::collections::BTreeSet::new();
            for stream in &validated {
                if !subscriptions.contains(&stream.spec.key) {
                    new_keys.insert(stream.spec.key.clone());
                }
            }
            if subscriptions.len().saturating_add(new_keys.len())
                > ctx.profile.max_streams(&ctx.config)
            {
                send_control(
                    ctx,
                    out_tx,
                    protocol::control_error(
                        &ProtocolError {
                            code: 2,
                            message: "subscription limit exceeded".to_string(),
                        },
                        Some(&id),
                    ),
                );
                return;
            }
            let mut added = Vec::new();
            for stream in &validated {
                match subscribe(ctx, stream, out_tx, subscriptions) {
                    Ok(true) => added.push(stream.spec.key.clone()),
                    Ok(false) => {}
                    Err(()) => {
                        // Roll back only the keys added by this request.
                        for key in added {
                            remove_subscription(ctx, &key, subscriptions);
                        }
                        send_control(
                            ctx,
                            out_tx,
                            protocol::control_error(
                                &ProtocolError {
                                    code: 2,
                                    message: "global subscription limit reached".to_string(),
                                },
                                Some(&id),
                            ),
                        );
                        return;
                    }
                }
            }
            send_control(ctx, out_tx, protocol::control_result(&id));
        }
        ControlMessage::Unsubscribe { params, id } => {
            for name in &params {
                let key = protocol::parse_stream(ctx.config.as_ref(), name)
                    .map(|spec| spec.key)
                    .unwrap_or_else(|_| name.clone());
                remove_subscription(ctx, &key, subscriptions);
            }
            send_control(ctx, out_tx, protocol::control_result(&id));
        }
        ControlMessage::List { id } => {
            let mut keys: Vec<String> = subscriptions.iter().cloned().collect();
            keys.sort();
            send_control(ctx, out_tx, protocol::control_list(&id, &keys));
        }
    }
}

/// Removes a registry subscription and tells the multiplexed forwarder to drop
/// its receiver. A full command queue is left for session close to clean up.
fn remove_subscription(ctx: &SessionCtx, key: &str, subscriptions: &mut HashSet<String>) {
    if subscriptions.remove(key)
        && let Some(tx) = &ctx.forward_tx
    {
        let _ = tx.try_send(ForwardCommand::Remove {
            key: key.to_string(),
        });
    }
}

/// Parses and validates one stream name without mutating any subscription.
fn validate_stream(ctx: &SessionCtx, name: &str) -> Result<ValidatedStream, ProtocolError> {
    let spec = protocol::parse_stream(&ctx.config, name)?;
    if let Some(restrict) = &ctx.restrict_symbol
        && &spec.symbol != restrict
    {
        return Err(ProtocolError {
            code: 2,
            message: "fast feed is single-symbol; use /stream for multi-symbol subscriptions"
                .to_string(),
        });
    }
    let runtime = ctx
        .symbols
        .get(&spec.symbol.to_lowercase())
        .ok_or_else(|| ProtocolError {
            code: 0,
            message: "unknown symbol".to_string(),
        })?;
    Ok(ValidatedStream {
        spec,
        runtime: runtime.clone(),
    })
}

/// Applies a pre-validated stream. The stream/connection limits are enforced
/// by the caller before any of these mutations happen, so this cannot fail.
fn subscribe(
    ctx: &SessionCtx,
    stream: &ValidatedStream,
    out_tx: &mpsc::Sender<Outbound>,
    subscriptions: &mut HashSet<String>,
) -> Result<bool, ()> {
    let spec = &stream.spec;
    let runtime = &stream.runtime;
    if subscriptions.contains(&spec.key) {
        return Ok(false);
    }

    // Subscribe to the broadcast before reading the cache so a delta published
    // during snapshot construction is queued, not lost. The client's U/u rules
    // drop the duplicate if the snapshot already included it.
    let Some(receiver) = ctx.registry.lock().expect("registry lock").try_subscribe(
        &spec.key,
        ctx.config.broadcast_capacity,
        ctx.config.max_subscriptions,
    ) else {
        ctx.stats
            .subscription_rejections
            .fetch_add(1, Ordering::Relaxed);
        return Err(());
    };
    // Own the receiver from here on, so every early return (including a full
    // session queue) also prunes an entry this subscribe may have created.
    let guard = SubscriptionGuard {
        key: spec.key.clone(),
        registry: ctx.registry.clone(),
        receiver: None,
    };

    // A late joiner with no cached/stale depth asks the engine for an immediate
    // snapshot on stream 2010 instead of waiting for the periodic broadcast.
    let needs_snapshot = {
        let state = runtime.shared.lock().expect("state lock");
        match spec.kind {
            StreamKind::DepthDiff(_) | StreamKind::DepthPartial { .. } => !state.ready(),
            StreamKind::BookTicker => state.bbo.is_none(),
            _ => false,
        }
    };
    if needs_snapshot && let Some(requester) = &runtime.snapshot_requester {
        let depth = ctx.config.snapshot_levels.clamp(1, usize::from(u16::MAX)) as u16;
        if requester.request_coalesced(depth) {
            ctx.stats.snapshot_requests.fetch_add(1, Ordering::Relaxed);
        }
    }

    // Push the cached snapshot(s) for stateful streams. Kline subscriptions get
    // the recent bar history so a freshly loaded chart is not blank.
    let snapshots = {
        let state = runtime.shared.lock().expect("state lock");
        snapshot_payload(
            &runtime.spec,
            &state,
            spec.kind,
            ctx.config.snapshot_levels,
            ctx.config.history.snapshot_bars,
        )
    };
    for payload in snapshots {
        // Best-effort: a long history never fails the subscription, it just
        // stops seeding once the session queue/byte budget is full and live
        // frames follow.
        let frame = frame_vec(ctx.combined, &spec.key, payload);
        let bytes = frame.len() as u64;
        if !ctx.queue_budget.try_reserve(bytes) {
            break;
        }
        if out_tx.try_send(Outbound::Frame(frame)).is_err() {
            ctx.queue_budget.release(bytes);
            break;
        }
    }

    let latest_value = spec.is_latest_value();
    // Terminal display conflates latest-value streams; the fast profile stays exact.
    let conflation = ctx
        .profile
        .is_terminal()
        .then(|| Duration::from_millis(ctx.config.terminal_conflation_ms))
        .filter(|interval| !interval.is_zero());
    let Some(forward_tx) = &ctx.forward_tx else {
        return Err(());
    };
    if forward_tx
        .try_send(ForwardCommand::Add {
            key: spec.key.clone(),
            receiver,
            guard,
            latest_value,
            conflation,
            budget: ctx.frame_budget.clone(),
        })
        .is_err()
    {
        return Err(());
    }
    subscriptions.insert(spec.key.clone());
    Ok(true)
}

/// Releases one registry receiver reservation when a subscription is removed
/// or the connection ends. The actual broadcast receiver lives in the
/// multiplexed `StreamMap`.
pub(crate) struct SubscriptionGuard {
    key: String,
    registry: Arc<Mutex<Registry>>,
    receiver: Option<broadcast::Receiver<Bytes>>,
}

impl Drop for SubscriptionGuard {
    fn drop(&mut self) {
        drop(self.receiver.take());
        self.registry
            .lock()
            .expect("registry lock")
            .release(&self.key);
    }
}

#[allow(clippy::too_many_arguments)]
struct SubMeta {
    _guard: SubscriptionGuard,
    latest_value: bool,
    conflation: Option<Duration>,
    last_sent: Option<Instant>,
    budget: Option<Arc<FrameBudget>>,
}

/// One forward task per connection. It multiplexes every subscribed broadcast
/// receiver with `StreamMap`, so 4,096 connections create 4,096 tasks rather
/// than one per `(connection, stream)`.
async fn forward_mux(
    mut commands: mpsc::Receiver<ForwardCommand>,
    out: mpsc::Sender<Outbound>,
    combined: bool,
    stats: Arc<Stats>,
    queue_budget: Arc<QueueBudget>,
    queue_capacity: usize,
) {
    let mut meta: HashMap<String, SubMeta> = HashMap::new();
    let mut streams = tokio_stream::StreamMap::new();
    loop {
        tokio::select! {
            command = commands.recv() => match command {
                Some(ForwardCommand::Add {
                    key,
                    receiver,
                    guard,
                    latest_value,
                    conflation,
                    budget,
                }) => {
                    streams.insert(key.clone(), tokio_stream::wrappers::BroadcastStream::new(receiver));
                    meta.insert(
                        key,
                        SubMeta {
                            _guard: guard,
                            latest_value,
                            conflation,
                            last_sent: None,
                            budget,
                        },
                    );
                }
                Some(ForwardCommand::Remove { key }) => {
                    streams.remove(&key);
                    meta.remove(&key);
                }
                None => break,
            },
            item = streams.next(), if !streams.is_empty() => match item {
                Some((key, Ok(payload))) => {
                    let Some(entry) = meta.get_mut(&key) else {
                        continue;
                    };
                    if entry.latest_value && let Some(interval) = entry.conflation {
                        let now = Instant::now();
                        if entry
                            .last_sent
                            .is_some_and(|last| now.duration_since(last) < interval)
                        {
                            stats.terminal_conflated.fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                        entry.last_sent = Some(now);
                    }
                    if entry.latest_value
                        && let Some(budget) = &entry.budget
                        && !budget.allow()
                    {
                        stats.terminal_throttled.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    let framed_at = Instant::now();
                    let frame = frame_bytes(combined, &key, payload);
                    stats
                        .encode_ns_total
                        .fetch_add(framed_at.elapsed().as_nanos() as u64, Ordering::Relaxed);
                    stats.frames_encoded.fetch_add(1, Ordering::Relaxed);
                    let used = queue_capacity.saturating_sub(out.capacity()) as u64;
                    stats.queue_depth.store(used, Ordering::Relaxed);
                    stats.queue_peak.fetch_max(used, Ordering::Relaxed);
                    let bytes = frame.len() as u64;
                    if !queue_budget.try_reserve(bytes) {
                        stats.slow_closes.fetch_add(1, Ordering::Relaxed);
                        stats.close_code_1013.fetch_add(1, Ordering::Relaxed);
                        send_close(&out, "queue byte limit").await;
                        return;
                    }
                    if out.try_send(Outbound::Frame(frame)).is_err() {
                        queue_budget.release(bytes);
                        stats.slow_closes.fetch_add(1, Ordering::Relaxed);
                        stats.close_code_1013.fetch_add(1, Ordering::Relaxed);
                        send_close(&out, "slow consumer").await;
                        return;
                    }
                }
                Some((key, Err(_))) => {
                    let latest = meta.get(&key).is_some_and(|entry| entry.latest_value);
                    stats.broadcast_lag.fetch_add(1, Ordering::Relaxed);
                    if latest {
                        continue;
                    }
                    stats.slow_closes.fetch_add(1, Ordering::Relaxed);
                    stats.close_code_1013.fetch_add(1, Ordering::Relaxed);
                    send_close(&out, "slow consumer").await;
                    return;
                }
                None => {}
            },
        }
    }
}

fn frame_bytes(combined: bool, key: &str, payload: Bytes) -> Bytes {
    if combined {
        wrap(key, &payload)
    } else {
        payload
    }
}

fn frame_vec(combined: bool, key: &str, payload: Vec<u8>) -> Bytes {
    if combined {
        wrap(key, &payload)
    } else {
        Bytes::from(payload)
    }
}

fn wrap(key: &str, payload: &[u8]) -> Bytes {
    let mut buffer = Vec::with_capacity(payload.len() + key.len() + 24);
    buffer.extend_from_slice(b"{\"stream\":\"");
    buffer.extend_from_slice(key.as_bytes());
    buffer.extend_from_slice(b"\",\"data\":");
    buffer.extend_from_slice(payload);
    buffer.push(b'}');
    Bytes::from(buffer)
}

/// Frames to push when a stream is subscribed: at most one for depth/BBO, one
/// per retained bar for klines, none for pure event streams.
fn snapshot_payload(
    symbol: &SymbolSpec,
    state: &SharedState,
    kind: StreamKind,
    snapshot_levels: usize,
    history_snapshot_bars: usize,
) -> Vec<Vec<u8>> {
    if state.depth_stale && !matches!(kind, StreamKind::BookTicker) {
        return vec![protocol::resync_payload(symbol, "awaiting_snapshot", 0)];
    }
    match kind {
        StreamKind::BookTicker => state
            .bbo
            .as_ref()
            .map(|bbo| protocol::book_ticker_payload(symbol, bbo, state.bbo_update_id))
            .into_iter()
            .collect(),
        StreamKind::DepthDiff(_) => {
            let bids = state.depth.top(OrderSide::Buy, snapshot_levels);
            let asks = state.depth.top(OrderSide::Sell, snapshot_levels);
            vec![protocol::depth_snapshot_payload(
                symbol,
                state.last_update_id,
                &bids,
                &asks,
                state.last_ts_ms,
            )]
        }
        StreamKind::DepthPartial { levels, .. } => {
            let bids = state.depth.top(OrderSide::Buy, levels);
            let asks = state.depth.top(OrderSide::Sell, levels);
            vec![protocol::depth_partial_payload(
                symbol,
                state.last_update_id,
                &bids,
                &asks,
            )]
        }
        StreamKind::Kline { interval_ms } => state
            .bar_history
            .get(&interval_ms)
            .map(|history| {
                // Replay the most recent configured number of bars. The feed's
                // ring is capped at MAX_HISTORY_SNAPSHOT_BARS; the config can
                // only lower the replay depth.
                let cap = history_snapshot_bars.clamp(1, MAX_HISTORY_SNAPSHOT_BARS);
                let start = history.len().saturating_sub(cap);
                history[start..]
                    .iter()
                    .map(|(bar, closed)| {
                        let quote = state
                            .bar_quote
                            .get(&(bar.interval_ms, bar.window_start_ms))
                            .copied()
                            .unwrap_or(Fixed::ZERO);
                        let rev = state
                            .bar_rev
                            .get(&(bar.interval_ms, bar.window_start_ms))
                            .copied()
                            .unwrap_or(0);
                        // A replayed kline is labelled with the bar's own last
                        // trade time, never with the last frame the service saw
                        // (a reset snapshot or heartbeat must not leak in).
                        protocol::kline_payload(
                            symbol,
                            bar,
                            quote,
                            bar.last_ts_ms,
                            *closed,
                            bar.bar_seq,
                            rev,
                        )
                    })
                    .collect()
            })
            .unwrap_or_default(),
        StreamKind::Trade | StreamKind::Sweep | StreamKind::Status | StreamKind::Lifecycle => {
            Vec::new()
        }
    }
}

fn send_control(ctx: &SessionCtx, out: &mpsc::Sender<Outbound>, payload: Vec<u8>) {
    let bytes = payload.len() as u64;
    if !ctx.queue_budget.try_reserve(bytes) {
        return;
    }
    if out.try_send(Outbound::Frame(Bytes::from(payload))).is_err() {
        ctx.queue_budget.release(bytes);
    }
}

/// Enqueues a policy close even when the outbound queue is full. The bounded
/// wait lets the writer drain one slot; the session's write timeout bounds the
/// whole operation.
async fn send_close(out: &mpsc::Sender<Outbound>, reason: &str) {
    let _ = tokio::time::timeout(
        Duration::from_secs(30),
        out.send(Outbound::Close(1013, reason.to_string())),
    )
    .await;
}

struct RateLimiter {
    limit: u32,
    window: Instant,
    used: u32,
}

impl RateLimiter {
    fn new(limit: u32) -> Self {
        Self {
            limit,
            window: Instant::now(),
            used: 0,
        }
    }

    fn allow(&mut self) -> bool {
        if self.window.elapsed() >= Duration::from_secs(1) {
            self.window = Instant::now();
            self.used = 0;
        }
        self.used = self.used.saturating_add(1);
        self.used <= self.limit
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;
    use std::time::Duration;

    #[test]
    fn connection_slots_are_atomic_at_the_last_slot() {
        let stats = Arc::new(Stats::default());
        let start = Arc::new(Barrier::new(33));
        let mut threads = Vec::new();
        for _ in 0..32 {
            let stats = stats.clone();
            let start = start.clone();
            threads.push(std::thread::spawn(move || {
                start.wait();
                if let Some(guard) = ConnectionGuard::try_acquire(stats, FeedProfile::Fast, 4) {
                    std::thread::sleep(Duration::from_millis(100));
                    drop(guard);
                }
            }));
        }
        start.wait();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(4, stats.connections.load(Ordering::Relaxed));
        assert_eq!(28, stats.connection_rejections.load(Ordering::Relaxed));
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(0, stats.connections.load(Ordering::Relaxed));
    }

    #[test]
    fn queue_budget_counts_bytes_per_connection_and_globally() {
        let stats = Arc::new(Stats::default());
        let first = QueueBudget::new(10, 15, stats.clone());
        assert!(first.try_reserve(10));
        assert!(!first.try_reserve(1));
        assert_eq!(10, stats.queue_bytes.load(Ordering::Relaxed));

        let second = QueueBudget::new(10, 15, stats.clone());
        assert!(!second.try_reserve(6), "global ceiling must reject");
        first.release(10);
        assert!(second.try_reserve(6));
        assert_eq!(6, stats.queue_bytes.load(Ordering::Relaxed));
    }

    #[test]
    fn the_inbound_limiter_counts_every_frame() {
        let mut limiter = RateLimiter::new(5);
        for _ in 0..5 {
            assert!(limiter.allow());
        }
        assert!(!limiter.allow());
        std::thread::sleep(Duration::from_millis(1_010));
        assert!(limiter.allow());
    }
}
