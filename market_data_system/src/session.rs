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

use matchengine_raft::market_data::BarRecord;
use matchengine_raft::market_data::BboRecord;
use matchengine_raft::market_data::TradeRecord;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::OrderSide;

use crate::config::Config;
use crate::config::FeedProfile;
use crate::config::MAX_HISTORY_SNAPSHOT_BARS;
use crate::config::SymbolSpec;
use crate::feed::Registry;
use crate::feed::SharedState;
use crate::feed::Stats;
use crate::feed::SymbolMap;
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
        /// Client-facing stream name for the combined wrapper.
        display: String,
        receiver: broadcast::Receiver<Bytes>,
        guard: SubscriptionGuard,
        latest_value: bool,
        conflation: Option<Duration>,
        budget: Option<Arc<FrameBudget>>,
    },
    Remove {
        key: String,
        /// Confirms the forwarder dropped the subscriber (and any held latest
        /// value) before the control acknowledgement is sent.
        ack: Option<tokio::sync::oneshot::Sender<()>>,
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
    pub symbols: SymbolMap,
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

    /// Attempts to admit one frame now. Returns false when the current
    /// one-second window is exhausted.
    pub fn allow(&self) -> bool {
        self.allow_at(Instant::now())
    }

    fn allow_at(&self, now: Instant) -> bool {
        if self.limit == 0 {
            return true;
        }
        let mut window = self.window.lock().expect("frame budget lock");
        if now.saturating_duration_since(window.0) >= Duration::from_secs(1) {
            *window = (now, 0);
        }
        window.1 = window.1.saturating_add(1);
        window.1 <= self.limit
    }

    /// Earliest instant at which a frame denied by [`Self::allow_at`] can be
    /// retried. The next call either resets the current window or opens the
    /// following one.
    fn retry_at(&self, now: Instant) -> Instant {
        let window = self.window.lock().expect("frame budget lock");
        if now.saturating_duration_since(window.0) >= Duration::from_secs(1) {
            return now;
        }
        window.0 + Duration::from_secs(1)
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
                            handle_control(&ctx, &text, &out_tx, &mut subscriptions).await;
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
                    // `Bytes` is already UTF-8 JSON; validate it without copying
                    // so every connection reuses the broadcast payload.
                    let text = bytestring::ByteString::try_from(frame)
                        .expect("JSON payload is UTF-8");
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

async fn handle_control(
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
                            remove_subscription(ctx, &key, subscriptions).await;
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
                let normalized = protocol::normalize_stream_name(name);
                let key = protocol::parse_stream(ctx.config.as_ref(), &normalized)
                    .map(|spec| spec.key)
                    .unwrap_or(normalized);
                remove_subscription(ctx, &key, subscriptions).await;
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
/// its receiver and any held latest value. The acknowledgement is bounded: a
/// wedged forwarder must not stall control handling, and session close releases
/// whatever is left.
async fn remove_subscription(ctx: &SessionCtx, key: &str, subscriptions: &mut HashSet<String>) {
    if !subscriptions.remove(key) {
        return;
    }
    let Some(tx) = &ctx.forward_tx else {
        return;
    };
    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    let command = ForwardCommand::Remove {
        key: key.to_string(),
        ack: Some(ack_tx),
    };
    let queued = tokio::time::timeout(Duration::from_secs(1), tx.send(command)).await;
    if matches!(queued, Ok(Ok(()))) {
        let _ = tokio::time::timeout(Duration::from_secs(1), ack_rx).await;
    }
}

/// Parses and validates one stream name without mutating any subscription.
fn validate_stream(ctx: &SessionCtx, name: &str) -> Result<ValidatedStream, ProtocolError> {
    if name.eq_ignore_ascii_case("!optionSymbol") {
        let runtime = ctx
            .symbols
            .read()
            .expect("symbol map lock")
            .get("!optionsymbol")
            .cloned()
            .ok_or_else(|| ProtocolError {
                code: 0,
                message: "option symbol stream is not enabled".to_string(),
            })?;
        return Ok(ValidatedStream {
            spec: protocol::StreamSpec {
                key: "!optionSymbol".to_string(),
                display: "!optionSymbol".to_string(),
                symbol: "!optionSymbol".to_string(),
                kind: protocol::StreamKind::OptionSymbol,
            },
            runtime,
        });
    }
    let normalized = protocol::normalize_stream_name(name);
    let (raw_symbol, _) = normalized
        .split_once('@')
        .ok_or_else(ProtocolError::unknown_stream)?;
    // The live map includes discovered symbols, which are not in the static
    // `Config::symbols` catalogue.
    let runtime = ctx
        .symbols
        .read()
        .expect("symbol map lock")
        .get(raw_symbol)
        .cloned()
        .ok_or_else(|| ProtocolError {
            code: 0,
            message: "unknown symbol".to_string(),
        })?;
    let mut spec =
        protocol::parse_stream_with_symbol(&ctx.config, &runtime.spec.symbol, &normalized)?;
    if let Some((_, original)) = name.split_once('@') {
        spec.display = format!("{}@{original}", spec.symbol);
    }
    if let Some(restrict) = &ctx.restrict_symbol
        && &spec.symbol != restrict
    {
        return Err(ProtocolError {
            code: 2,
            message: "fast feed is single-symbol; use /stream for multi-symbol subscriptions"
                .to_string(),
        });
    }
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
    // Collect the compact snapshot inputs under one state lock, then encode
    // them after releasing it: JSON encoding can be large (up to 1,000 bars)
    // and must not block the feed or other subscribers for this symbol.
    let (needs_snapshot, snapshot) = {
        let state = runtime.shared.lock().expect("state lock");
        let needs_snapshot = match spec.kind {
            StreamKind::DepthDiff(_) | StreamKind::DepthPartial { .. } => !state.ready(),
            StreamKind::BookTicker => state.bbo.is_none(),
            _ => false,
        };
        let snapshot = snapshot_input(
            &state,
            spec.kind,
            ctx.config.snapshot_levels,
            ctx.config.history.snapshot_bars,
            ctx.profile.is_terminal(),
        );
        (needs_snapshot, snapshot)
    };
    if needs_snapshot && let Some(requester) = &runtime.snapshot_requester {
        let depth = ctx.config.snapshot_levels.clamp(1, usize::from(u16::MAX)) as u16;
        if requester.request_coalesced(depth) {
            ctx.stats.snapshot_requests.fetch_add(1, Ordering::Relaxed);
        }
    }

    // Push the cached snapshot(s) for stateful streams. Kline subscriptions get
    // the recent bar history so a freshly loaded chart is not blank. Cached
    // latest batches (option open interest, batched option marks) replay the
    // most recent published frame so a late subscriber does not wait a full
    // poll interval for the first update.
    let mut snapshots = render_snapshot(&runtime.spec, snapshot);
    if matches!(
        spec.kind,
        StreamKind::OptionOpenInterest
            | StreamKind::OptionMark
            | StreamKind::OptionMarkBatch
            | StreamKind::IndexArray
    ) {
        let cached = ctx
            .registry
            .lock()
            .expect("registry lock")
            .cached_latest_frames(&spec.key);
        snapshots.extend(cached.into_iter().map(|payload| payload.to_vec()));
    }
    for payload in snapshots {
        // Best-effort: a long history never fails the subscription, it just
        // stops seeding once the session queue/byte budget is full and live
        // frames follow.
        let frame = frame_vec(ctx.combined, &spec.display, payload);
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
            display: spec.display.clone(),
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

struct PendingValue {
    payload: Bytes,
    deadline: Instant,
    /// Creation order of this held value. Older pending values win a
    /// refilled budget so one busy stream cannot starve the others.
    sequence: u64,
    /// Payload bytes reserved against the connection `QueueBudget`. Zero when
    /// the queue was already at its byte ceiling: final-value correctness wins
    /// over accounting for the one held frame, and the payload is the shared
    /// broadcast `Bytes` rather than a copy.
    reserved: u64,
}

struct SubMeta {
    /// Client-facing stream name used by the combined wrapper.
    display: String,
    _guard: SubscriptionGuard,
    latest_value: bool,
    conflation: Option<Duration>,
    last_sent: Option<Instant>,
    budget: Option<Arc<FrameBudget>>,
    /// Connection queue budget, shared with the held-value reservation so an
    /// aborted or replaced subscription returns its bytes on drop.
    queue_budget: Arc<QueueBudget>,
    /// Newest latest-value frame held back by conflation or the frame budget.
    /// A newer frame replaces the payload but keeps the earliest deadline, so
    /// the terminal sees the final value at the deadline instead of losing it.
    pending: Option<PendingValue>,
}

impl SubMeta {
    fn next_deadline(&self) -> Option<Instant> {
        self.pending.as_ref().map(|pending| pending.deadline)
    }

    fn hold(&mut self, payload: Bytes, deadline: Instant, sequence: u64) {
        let bytes = payload.len() as u64;
        match &mut self.pending {
            Some(pending) => {
                // Same-size replacements are the common terminal case; keep the
                // existing reservation instead of churning two atomics.
                if pending.reserved != bytes {
                    self.queue_budget.release(pending.reserved);
                    pending.reserved = if self.queue_budget.try_reserve(bytes) {
                        bytes
                    } else {
                        0
                    };
                }
                pending.payload = payload;
                pending.deadline = pending.deadline.min(deadline);
            }
            None => {
                let reserved = if self.queue_budget.try_reserve(bytes) {
                    bytes
                } else {
                    0
                };
                self.pending = Some(PendingValue {
                    payload,
                    deadline,
                    sequence,
                    reserved,
                });
            }
        }
    }

    /// Takes a due value and its budget reservation for the emit path.
    fn take_pending(&mut self) -> Option<PendingValue> {
        self.pending.take()
    }

    /// Drops a superseded or unsubscribed value and returns its reservation.
    fn release_pending(&mut self) {
        if let Some(pending) = self.pending.take() {
            self.queue_budget.release(pending.reserved);
        }
    }
}

impl Drop for SubMeta {
    fn drop(&mut self) {
        self.release_pending();
    }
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
    // Earliest pending deadline. Kept at or before the true minimum: an early
    // wake is harmless, a late one would delay the final value.
    let mut next_wake: Option<Instant> = None;
    let mut pending_seq: u64 = 0;
    loop {
        if next_wake.is_none() {
            next_wake = meta.values().filter_map(SubMeta::next_deadline).min();
        }
        tokio::select! {
            command = commands.recv() => match command {
                Some(ForwardCommand::Add {
                    key,
                    display,
                    receiver,
                    guard,
                    latest_value,
                    conflation,
                    budget,
                }) => {
                    streams.insert(key.clone(), tokio_stream::wrappers::BroadcastStream::new(receiver));
                    // A replacing entry (for example after a timed-out remove)
                    // must return its held reservation on drop.
                    meta.insert(
                        key,
                        SubMeta {
                            display,
                            _guard: guard,
                            latest_value,
                            conflation,
                            last_sent: None,
                            budget,
                            queue_budget: queue_budget.clone(),
                            pending: None,
                        },
                    );
                }
                Some(ForwardCommand::Remove { key, ack }) => {
                    streams.remove(&key);
                    // Dropping the entry releases any held latest value.
                    meta.remove(&key);
                    if let Some(ack) = ack {
                        let _ = ack.send(());
                    }
                }
                None => break,
            },
            item = streams.next(), if !streams.is_empty() => match item {
                Some((key, Ok(payload))) => {
                    let Some(entry) = meta.get_mut(&key) else {
                        continue;
                    };
                    let now = Instant::now();
                    if entry.latest_value {
                        if let Some(interval) = entry.conflation
                            && let Some(deadline) = entry.last_sent.map(|last| last + interval)
                            && deadline > now
                        {
                            stats.terminal_conflated.fetch_add(1, Ordering::Relaxed);
                            pending_seq = pending_seq.wrapping_add(1);
                            entry.hold(payload, deadline, pending_seq);
                            next_wake =
                                Some(next_wake.map_or(deadline, |wake| wake.min(deadline)));
                            continue;
                        }
                        if let Some(budget) = &entry.budget
                            && !budget.allow_at(now)
                        {
                            stats.terminal_throttled.fetch_add(1, Ordering::Relaxed);
                            let deadline = budget.retry_at(now);
                            pending_seq = pending_seq.wrapping_add(1);
                            entry.hold(payload, deadline, pending_seq);
                            next_wake =
                                Some(next_wake.map_or(deadline, |wake| wake.min(deadline)));
                            continue;
                        }
                        // A fresh value supersedes any value held earlier.
                        entry.last_sent = Some(now);
                        entry.release_pending();
                    }
                    if !emit_frame(
                        &out,
                        combined,
                        &entry.display,
                        payload,
                        0,
                        &stats,
                        &queue_budget,
                        queue_capacity,
                    )
                    .await
                    {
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
            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(
                next_wake.unwrap_or_else(Instant::now),
            )), if next_wake.is_some() => {
                let now = Instant::now();
                let mut due: Vec<(Instant, u64, String)> = meta
                    .iter()
                    .filter_map(|(key, entry)| {
                        entry.pending.as_ref().and_then(|pending| {
                            (pending.deadline <= now).then(|| {
                                (pending.deadline, pending.sequence, key.clone())
                            })
                        })
                    })
                    .collect();
                // Oldest held value first, so a shared budget cannot starve a
                // stream that has been waiting while others were flushed.
                due.sort_unstable();
                for (_, _, key) in due {
                    let Some(entry) = meta.get_mut(&key) else {
                        continue;
                    };
                    let Some(pending) = entry.pending.as_ref() else {
                        continue;
                    };
                    if pending.deadline > now {
                        continue;
                    }
                    // Conflation is already satisfied; only the shared
                    // per-connection budget can still hold the value back.
                    if let Some(budget) = &entry.budget
                        && !budget.allow_at(now)
                    {
                        stats.terminal_throttled.fetch_add(1, Ordering::Relaxed);
                        let deadline = budget.retry_at(now);
                        if let Some(pending) = entry.pending.as_mut() {
                            pending.deadline = deadline;
                        }
                        continue;
                    }
                    let pending = entry.take_pending().expect("pending checked");
                    entry.last_sent = Some(now);
                    if !emit_frame(
                        &out,
                        combined,
                        &entry.display,
                        pending.payload,
                        pending.reserved,
                        &stats,
                        &queue_budget,
                        queue_capacity,
                    )
                    .await
                    {
                        return;
                    }
                }
                next_wake = meta.values().filter_map(SubMeta::next_deadline).min();
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn emit_frame(
    out: &mpsc::Sender<Outbound>,
    combined: bool,
    stream: &str,
    payload: Bytes,
    held: u64,
    stats: &Stats,
    queue_budget: &QueueBudget,
    queue_capacity: usize,
) -> bool {
    let framed_at = Instant::now();
    let frame = frame_bytes(combined, stream, payload);
    stats
        .encode_ns_total
        .fetch_add(framed_at.elapsed().as_nanos() as u64, Ordering::Relaxed);
    stats.frames_encoded.fetch_add(1, Ordering::Relaxed);
    let used = queue_capacity.saturating_sub(out.capacity()) as u64;
    stats.queue_depth.store(used, Ordering::Relaxed);
    stats.queue_peak.fetch_max(used, Ordering::Relaxed);
    let bytes = frame.len() as u64;
    // The held payload is already reserved; only the wrapper (if any) is new.
    let extra = bytes.saturating_sub(held);
    if !queue_budget.try_reserve(extra) {
        queue_budget.release(held);
        stats.slow_closes.fetch_add(1, Ordering::Relaxed);
        stats.close_code_1013.fetch_add(1, Ordering::Relaxed);
        send_close(out, "queue byte limit").await;
        return false;
    }
    if out.try_send(Outbound::Frame(frame)).is_err() {
        queue_budget.release(bytes);
        stats.slow_closes.fetch_add(1, Ordering::Relaxed);
        stats.close_code_1013.fetch_add(1, Ordering::Relaxed);
        send_close(out, "slow consumer").await;
        return false;
    }
    true
}

fn frame_bytes(combined: bool, stream: &str, payload: Bytes) -> Bytes {
    if combined {
        wrap(stream, &payload)
    } else {
        payload
    }
}

fn frame_vec(combined: bool, stream: &str, payload: Vec<u8>) -> Bytes {
    if combined {
        wrap(stream, &payload)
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

/// Compact, owned snapshot inputs captured under the shared-state lock.
///
/// Building these values only clones levels/records; JSON encoding happens in
/// [`render_snapshot`] after the lock is released.
enum SnapshotBatch {
    Resync(&'static str),
    MarkPrice(crate::protocol::MarkPriceView),
    ResyncTrades(Vec<TradeRecord>),
    BookTicker {
        bbo: BboRecord,
        update_id: u64,
    },
    DepthDiff {
        last_update_id: u64,
        bids: Vec<(Fixed, Fixed, u32)>,
        asks: Vec<(Fixed, Fixed, u32)>,
        ts_ms: u64,
    },
    DepthPartial {
        last_update_id: u64,
        bids: Vec<(Fixed, Fixed, u32)>,
        asks: Vec<(Fixed, Fixed, u32)>,
    },
    Klines(Vec<KlineSnapshot>),
    Trades(Vec<TradeRecord>),
    OptionTicker {
        stats: protocol::RollingTradeStats,
        bbo: Option<BboRecord>,
    },
    Raw(Vec<u8>),
    Empty,
}

struct KlineSnapshot {
    bar: BarRecord,
    quote: Fixed,
    closed: bool,
    rev: u32,
}

/// Captures the frames a new subscription needs while holding `state` briefly.
/// At most one frame for depth/BBO, one per retained bar for klines, up to 50
/// terminal trade prints, none for the other pure event streams.
fn snapshot_input(
    state: &SharedState,
    kind: StreamKind,
    snapshot_levels: usize,
    history_snapshot_bars: usize,
    include_trades: bool,
) -> SnapshotBatch {
    if state.depth_stale
        && !matches!(
            kind,
            StreamKind::BookTicker
                | StreamKind::MarkPrice
                | StreamKind::OptionMark
                | StreamKind::OptionMarkBatch
                | StreamKind::IndexArray
                | StreamKind::OptionSymbol
                | StreamKind::OptionTicker
                | StreamKind::OptionOpenInterest
                | StreamKind::AllMiniTicker
                | StreamKind::AllTicker
        )
    {
        if matches!(kind, StreamKind::Trade) && include_trades {
            return SnapshotBatch::ResyncTrades(state.recent_trades.iter().cloned().collect());
        }
        return SnapshotBatch::Resync("awaiting_snapshot");
    }
    match kind {
        StreamKind::BookTicker => state
            .bbo
            .clone()
            .map(|bbo| SnapshotBatch::BookTicker {
                bbo,
                update_id: state.bbo_update_id,
            })
            .unwrap_or(SnapshotBatch::Empty),
        StreamKind::DepthDiff(_) => SnapshotBatch::DepthDiff {
            last_update_id: state.last_update_id,
            bids: state.depth.top(OrderSide::Buy, snapshot_levels),
            asks: state.depth.top(OrderSide::Sell, snapshot_levels),
            ts_ms: state.last_ts_ms,
        },
        StreamKind::DepthPartial { levels, .. } => SnapshotBatch::DepthPartial {
            last_update_id: state.last_update_id,
            bids: state.depth.top(OrderSide::Buy, levels),
            asks: state.depth.top(OrderSide::Sell, levels),
        },
        StreamKind::MarkPrice => state
            .mark_price
            .clone()
            .map(SnapshotBatch::MarkPrice)
            .unwrap_or(SnapshotBatch::Empty),
        StreamKind::Kline { interval_ms } => state
            .bar_history
            .get(&interval_ms)
            .map(|history| {
                // Replay the most recent configured number of bars. The feed's
                // ring is capped at MAX_HISTORY_SNAPSHOT_BARS; the config can
                // only lower the replay depth.
                let cap = history_snapshot_bars.clamp(1, MAX_HISTORY_SNAPSHOT_BARS);
                let start = history.len().saturating_sub(cap);
                SnapshotBatch::Klines(
                    history[start..]
                        .iter()
                        .map(|(bar, closed)| KlineSnapshot {
                            bar: bar.clone(),
                            quote: state
                                .bar_quote
                                .get(&(bar.interval_ms, bar.window_start_ms))
                                .copied()
                                .unwrap_or(Fixed::ZERO),
                            rev: state
                                .bar_rev
                                .get(&(bar.interval_ms, bar.window_start_ms))
                                .copied()
                                .unwrap_or(0),
                            closed: *closed,
                        })
                        .collect(),
                )
            })
            .unwrap_or(SnapshotBatch::Empty),
        StreamKind::OptionTicker => SnapshotBatch::OptionTicker {
            stats: state.rolling,
            bbo: state.bbo.clone(),
        },
        StreamKind::Trade if include_trades => {
            SnapshotBatch::Trades(state.recent_trades.iter().cloned().collect())
        }
        StreamKind::AllMiniTicker | StreamKind::AllTicker => state
            .all_market_frame
            .clone()
            .map(SnapshotBatch::Raw)
            .unwrap_or(SnapshotBatch::Empty),
        StreamKind::Trade
        | StreamKind::Sweep
        | StreamKind::Status
        | StreamKind::Lifecycle
        | StreamKind::OptionMark
        | StreamKind::OptionMarkBatch
        | StreamKind::IndexArray
        | StreamKind::OptionSymbol
        | StreamKind::OptionOpenInterest => SnapshotBatch::Empty,
    }
}

/// Encodes captured snapshot inputs after the shared-state lock is released.
fn render_snapshot(symbol: &SymbolSpec, batch: SnapshotBatch) -> Vec<Vec<u8>> {
    match batch {
        SnapshotBatch::Resync(reason) => vec![protocol::resync_payload(symbol, reason, 0)],
        SnapshotBatch::ResyncTrades(trades) => {
            let mut frames = Vec::with_capacity(trades.len() + 1);
            frames.push(protocol::resync_payload(symbol, "awaiting_snapshot", 0));
            frames.extend(
                trades
                    .iter()
                    .map(|trade| protocol::trade_snapshot_payload(symbol, trade)),
            );
            frames
        }
        SnapshotBatch::BookTicker { bbo, update_id } => {
            vec![protocol::book_ticker_payload(symbol, &bbo, update_id)]
        }
        SnapshotBatch::DepthDiff {
            last_update_id,
            bids,
            asks,
            ts_ms,
        } => vec![protocol::depth_snapshot_payload(
            symbol,
            last_update_id,
            &bids,
            &asks,
            ts_ms,
        )],
        SnapshotBatch::DepthPartial {
            last_update_id,
            bids,
            asks,
        } => vec![protocol::depth_partial_payload(
            symbol,
            last_update_id,
            &bids,
            &asks,
        )],
        SnapshotBatch::MarkPrice(view) => {
            vec![protocol::mark_price_payload(symbol, &view)]
        }
        SnapshotBatch::Klines(bars) => bars
            .into_iter()
            .map(|snapshot| {
                // A replayed kline is labelled with the bar's own last trade
                // time, never with the last frame the service saw (a reset
                // snapshot or heartbeat must not leak in).
                protocol::kline_payload(
                    symbol,
                    &snapshot.bar,
                    snapshot.quote,
                    snapshot.bar.last_ts_ms,
                    snapshot.closed,
                    snapshot.bar.bar_seq,
                    snapshot.rev,
                )
            })
            .collect(),
        SnapshotBatch::Trades(trades) => trades
            .iter()
            .map(|trade| protocol::trade_snapshot_payload(symbol, trade))
            .collect(),
        SnapshotBatch::OptionTicker { stats, bbo } => {
            vec![protocol::option_ticker_payload(
                symbol,
                &stats,
                bbo.as_ref(),
                stats.window_start_ms.max(1),
            )]
        }
        SnapshotBatch::Raw(frame) => vec![frame],
        SnapshotBatch::Empty => Vec::new(),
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
    fn a_superseded_held_value_returns_its_queue_reservation() {
        let stats = Arc::new(Stats::default());
        let budget = Arc::new(QueueBudget::new(64, 128, stats.clone()));
        let mut meta = SubMeta {
            display: "eurusd@bookTicker".to_string(),
            _guard: SubscriptionGuard {
                key: "eurusd@bookTicker".to_string(),
                registry: Arc::new(Mutex::new(Registry::default())),
                receiver: None,
            },
            latest_value: true,
            conflation: None,
            last_sent: None,
            budget: None,
            queue_budget: budget.clone(),
            pending: None,
        };
        let now = Instant::now();
        meta.hold(Bytes::from_static(b"old"), now, 1);
        assert_eq!(3, stats.queue_bytes.load(Ordering::Relaxed));
        meta.hold(Bytes::from_static(b"newer"), now, 2);
        assert_eq!(5, stats.queue_bytes.load(Ordering::Relaxed));
        meta.release_pending();
        assert_eq!(0, stats.queue_bytes.load(Ordering::Relaxed));

        // Taking a value transfers the reservation to the emit path.
        meta.hold(Bytes::from_static(b"due"), now, 3);
        let pending = meta.take_pending().expect("held value");
        assert_eq!(3, pending.reserved);
        budget.release(pending.reserved);
        assert_eq!(0, stats.queue_bytes.load(Ordering::Relaxed));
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
