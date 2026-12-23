//! Feed assembly, depth conflation and fan-out.
//!
//! One task consumes [`MarketMessage`]s, maintains the derived book/BBO/bars,
//! conflates depth deltas at 100 ms and 1000 ms, serializes each stream payload
//! once and broadcasts it to the per-stream `tokio::sync::broadcast` channels.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::RwLock;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Instant;

use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::json;
use tokio::sync::broadcast;
use tokio::sync::mpsc;
use tokio::sync::watch;
use tokio::time::Duration;
use tokio::time::MissedTickBehavior;

use matchengine_raft::market_data::HEARTBEAT_SUB_SEQ;
use matchengine_raft::market_data::MarketMessage;
use matchengine_raft::market_data::MessageBody;
use matchengine_raft::market_data::STREAM_BAR;
use matchengine_raft::market_data::STREAM_BBO;
use matchengine_raft::market_data::STREAM_DEPTH_DELTA;
use matchengine_raft::market_data::STREAM_DEPTH_SNAPSHOT;
use matchengine_raft::market_data::STREAM_LIFECYCLE;
use matchengine_raft::market_data::STREAM_STATUS;
use matchengine_raft::market_data::STREAM_TRADE;
use matchengine_raft::market_data::TradeRecord;
use matchengine_raft::market_data::flags;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::OrderSide;

use crate::config::MAX_HISTORY_SNAPSHOT_BARS;
use crate::config::SymbolSpec;
use crate::history::HistoryEvent;
use crate::history::HistoryTrade;
use crate::protocol;
use crate::protocol::MarkPriceView;
use crate::protocol::Speed;
use crate::source::BoxedSource;
use crate::source::SnapshotRequester;
use crate::source::SourceError;
use crate::source::SourceErrorKind;
use crate::task::TaskHealth;

/// One aggregated price level.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Level {
    pub volume: Fixed,
    pub orders: u32,
}

/// Visible depth maintained from snapshots and post-entry deltas.
#[derive(Clone, Debug, Default)]
pub struct DepthBook {
    pub bids: BTreeMap<Fixed, Level>,
    pub asks: BTreeMap<Fixed, Level>,
}

impl DepthBook {
    fn clear(&mut self) {
        self.bids.clear();
        self.asks.clear();
    }

    fn apply(&mut self, side: OrderSide, price: Fixed, volume: Fixed, orders: u32) {
        let levels = match side {
            OrderSide::Buy => &mut self.bids,
            OrderSide::Sell => &mut self.asks,
        };
        if volume <= Fixed::ZERO {
            levels.remove(&price);
        } else {
            levels.insert(price, Level { volume, orders });
        }
    }

    fn total(&self, side: OrderSide, price: Fixed) -> Fixed {
        let levels = match side {
            OrderSide::Buy => &self.bids,
            OrderSide::Sell => &self.asks,
        };
        levels.get(&price).map_or(Fixed::ZERO, |level| level.volume)
    }

    /// Best-first `(price, volume, orders)` levels.
    pub fn top(&self, side: OrderSide, limit: usize) -> Vec<(Fixed, Fixed, u32)> {
        match side {
            OrderSide::Buy => self
                .bids
                .iter()
                .rev()
                .take(limit)
                .map(|(price, level)| (*price, level.volume, level.orders))
                .collect(),
            OrderSide::Sell => self
                .asks
                .iter()
                .take(limit)
                .map(|(price, level)| (*price, level.volume, level.orders))
                .collect(),
        }
    }

    /// Best-first `(price, volume)` levels for a diff payload.
    pub fn touched(&self, side: OrderSide, prices: &BTreeSet<Fixed>) -> Vec<(Fixed, Fixed)> {
        let mut levels: Vec<(Fixed, Fixed)> = prices
            .iter()
            .map(|price| (*price, self.total(side, *price)))
            .collect();
        match side {
            OrderSide::Buy => levels.sort_by_key(|level| Reverse(level.0)),
            OrderSide::Sell => levels.sort_by_key(|level| level.0),
        }
        levels
    }
}

/// Number of recent trades replayed to a terminal `trade` subscriber.
///
/// Binance's `<symbol>@trade` stream is live-only; its `trades.recent`
/// request/REST recent-trades list is the equivalent snapshot. The terminal
/// service keeps the same public trade shape and chronological order, with a
/// fixed 50-trade cache rather than a client-selected limit.
pub const RECENT_TRADE_SNAPSHOT: usize = 50;

/// State shared with WebSocket sessions for subscribe-time snapshots.
#[derive(Debug, Default)]
pub struct SharedState {
    pub depth: DepthBook,
    pub bbo: Option<matchengine_raft::market_data::BboRecord>,
    pub bbo_update_id: u64,
    pub bars: HashMap<u64, matchengine_raft::market_data::BarRecord>,
    /// Recent bars per interval, oldest first, replayed to a late subscriber so
    /// a freshly loaded chart starts with the session's candles instead of one.
    pub bar_history: HashMap<u64, Vec<(matchengine_raft::market_data::BarRecord, bool)>>,
    /// Most recent fills, oldest first, replayed to a terminal `trade`
    /// subscriber so the tape is populated before the next print.
    pub recent_trades: VecDeque<TradeRecord>,
    /// Quote volume per `(interval_ms, window_start_ms)`, accumulated from fills.
    pub bar_quote: HashMap<(u64, u64), Fixed>,
    /// History revision per `(interval_ms, window_start_ms)`; 0 until a bar is
    /// revised or when history is disabled.
    pub bar_rev: HashMap<(u64, u64), u32>,
    pub status: Option<matchengine_raft::market_data::StatusRecord>,
    /// Current 24 h rolling trade window for `<symbol>@optionTicker`.
    pub rolling: protocol::RollingTradeStats,
    /// Latest public mark/index observation from an optional mark source.
    pub mark_price: Option<MarkPriceView>,
    /// Latest all-market array for the synthetic `!miniTicker`/`!ticker`
    /// stream owners, hydrated on subscribe.
    pub all_market_frame: Option<Vec<u8>>,
    /// Update id (= `market_seq + 1`) of the last applied diff depth.
    pub last_update_id: u64,
    pub last_ts_ms: u64,
    /// Highest deterministic feed event time. Unlike `last_ts_ms`, this never
    /// advances from an idle heartbeat or a reset snapshot's wall-clock stamp.
    pub event_watermark_ms: u64,
    pub snapshot_seen: bool,
    pub depth_stale: bool,
    /// Sticky feed-contract violation. A symbol with a semantic error is not
    /// ready until the process is restarted with a corrected configuration.
    pub semantic_error: Option<String>,
    /// Local deadline refreshed by every frame (including the idle heartbeat).
    pub heartbeat_deadline: Option<std::time::Instant>,
    pub epoch: u64,
    pub leader_id: u64,
    /// Service-side source generation. It increments whenever continuity is
    /// lost or the engine starts a new reset/epoch generation.
    pub source_generation: u64,
    /// False until a snapshot for `source_generation` has been accepted.
    pub source_ready: bool,
}

impl SharedState {
    /// Records one fill in the bounded tape replayed to terminal `trade`
    /// subscribers. Fills arrive in deterministic log order.
    pub fn record_trade(&mut self, trade: &TradeRecord) {
        if self.recent_trades.len() == RECENT_TRADE_SNAPSHOT {
            self.recent_trades.pop_front();
        }
        self.recent_trades.push_back(trade.clone());
        self.rolling.record(trade);
    }

    /// Records a bar in the per-interval history a late subscriber replays.
    ///
    /// Bars arrive in window order from one leader; a repeated window replaces
    /// the stored copy (the engine re-sends the open bar as it grows), and an
    /// older window is ignored so a delayed frame cannot rewrite history.
    pub fn record_bar(&mut self, bar: &matchengine_raft::market_data::BarRecord, closed: bool) {
        let history = self.bar_history.entry(bar.interval_ms).or_default();
        if let Some(last) = history.last_mut() {
            if last.0.window_start_ms == bar.window_start_ms {
                last.0 = bar.clone();
                last.1 = closed;
                return;
            }
            if last.0.window_start_ms > bar.window_start_ms {
                return;
            }
        }
        history.push((bar.clone(), closed));
        if history.len() > MAX_HISTORY_SNAPSHOT_BARS {
            let interval = bar.interval_ms;
            let excess = history.len() - MAX_HISTORY_SNAPSHOT_BARS;
            let dropped: Vec<u64> = history
                .drain(..excess)
                .map(|(old, _)| old.window_start_ms)
                .collect();
            for window in dropped {
                let key = (interval, window);
                self.bar_quote.remove(&key);
                self.bar_rev.remove(&key);
            }
        }
    }

    pub fn ready(&self) -> bool {
        self.snapshot_seen
            && self.source_ready
            && !self.depth_stale
            && self.semantic_error.is_none()
            && self
                .heartbeat_deadline
                .is_some_and(|deadline| std::time::Instant::now() <= deadline)
    }
}

/// One symbol's feed state, shared with WebSocket sessions.
pub struct SymbolRuntime {
    pub spec: SymbolSpec,
    pub shared: Arc<Mutex<SharedState>>,
    /// Optional stream-2010 snapshot request channel.
    pub snapshot_requester: Option<crate::source::SnapshotRequester>,
    /// Discovery registration metadata; `None` for a static `--symbol`.
    pub registration: Option<crate::discovery::RegistrationMeta>,
    /// A synthetic owner for a global/derived stream (options underlying,
    /// `!index`). It has no engine feed and never gates `/ready`.
    pub synthetic: bool,
}

/// Live symbol map shared by the server, sessions and the discovery admin.
pub type SymbolMap = Arc<RwLock<HashMap<String, Arc<SymbolRuntime>>>>;

/// Per-stream broadcast senders, created lazily on first subscribe.
#[derive(Debug, Default)]
pub struct Registry {
    streams: HashMap<String, broadcast::Sender<Bytes>>,
    receivers: usize,
    /// Latest batch frames for streams whose publishers emit complete snapshots
    /// on a slow cadence (option open interest, batched option marks). Replayed
    /// once to a late subscriber.
    latest_frames: HashMap<String, Vec<Bytes>>,
}

impl Registry {
    /// Reserves one receiver under the process-wide subscription budget.
    /// Returns `None` when the budget is exhausted.
    pub fn try_subscribe(
        &mut self,
        key: &str,
        capacity: usize,
        max_receivers: usize,
    ) -> Option<broadcast::Receiver<Bytes>> {
        if self.receivers >= max_receivers {
            return None;
        }
        // Drop senders left behind by a receiver whose guard/stream drop order
        // observed it before its own receiver disappeared.
        self.streams.retain(|_, sender| sender.receiver_count() > 0);
        let receiver = self
            .streams
            .entry(key.to_string())
            .or_insert_with(|| broadcast::channel(capacity).0)
            .subscribe();
        self.receivers += 1;
        Some(receiver)
    }

    /// Releases one receiver reservation and prunes the key when empty.
    pub fn release(&mut self, key: &str) {
        self.receivers = self.receivers.saturating_sub(1);
        self.remove_if_unused(key);
    }

    /// Number of live receivers across all stream keys.
    pub fn receivers(&self) -> usize {
        self.receivers
    }

    /// Sends a payload; returns false when nobody is subscribed.
    pub fn publish(&mut self, key: &str, payload: Bytes) -> bool {
        self.streams
            .get(key)
            .is_some_and(|sender| sender.send(payload).is_ok())
    }

    /// Publishes a complete latest-value batch for one stream key and caches
    /// it for replay to late subscribers. Returns true when at least one live
    /// subscriber received a frame.
    pub fn publish_latest_frames(&mut self, key: &str, payloads: Vec<Bytes>) -> bool {
        if payloads.is_empty() {
            return false;
        }
        self.latest_frames.insert(key.to_string(), payloads.clone());
        let mut published = false;
        for payload in payloads {
            published |= self.publish(key, payload);
        }
        published
    }

    /// Replaces the cached replay batch for one stream key without publishing.
    pub fn cache_latest_frames(&mut self, key: &str, payloads: Vec<Bytes>) {
        if payloads.is_empty() {
            self.latest_frames.remove(key);
        } else {
            self.latest_frames.insert(key.to_string(), payloads);
        }
    }

    /// Drops cached replay batches under `prefix` that no longer belong to the
    /// current publisher set. Option expiries roll, so their replay caches
    /// must not accumulate one entry per historical chain.
    pub fn retain_latest_frames_prefix(
        &mut self,
        prefix: &str,
        mut keep: impl FnMut(&str) -> bool,
    ) {
        self.latest_frames
            .retain(|key, _| !key.starts_with(prefix) || keep(key));
    }

    /// Most recently published complete batch for a stream key, if any.
    pub fn cached_latest_frames(&self, key: &str) -> Vec<Bytes> {
        self.latest_frames.get(key).cloned().unwrap_or_default()
    }

    pub fn has_subscribers(&self, key: &str) -> bool {
        self.streams
            .get(key)
            .is_some_and(|sender| sender.receiver_count() > 0)
    }

    /// Number of active stream subscriptions for one symbol.
    pub fn symbol_subscriptions(&self, symbol: &str) -> u64 {
        let prefix = format!("{symbol}@");
        self.streams
            .iter()
            .filter(|(key, _)| key.starts_with(&prefix))
            .map(|(_, sender)| sender.receiver_count() as u64)
            .sum()
    }

    /// Number of live stream keys for one symbol.
    pub fn symbol_streams(&self, symbol: &str) -> u64 {
        let prefix = format!("{symbol}@");
        self.streams
            .keys()
            .filter(|key| key.starts_with(&prefix))
            .count() as u64
    }

    /// Drops the sender when the last subscriber left.
    pub fn remove_if_unused(&mut self, key: &str) {
        if self
            .streams
            .get(key)
            .is_some_and(|sender| sender.receiver_count() == 0)
        {
            self.streams.remove(key);
        }
    }

    /// All stream keys that carry depth; used to broadcast reset snapshots.
    pub fn depth_keys(&self) -> Vec<String> {
        self.streams
            .keys()
            .filter(|key| key.contains("@depth"))
            .cloned()
            .collect()
    }

    /// Streams whose clients must be told about a tape discontinuity. Partial
    /// depth is latest-value but still becomes stale; bookTicker is the only
    /// catalogue stream that can safely ignore the continuity notice.
    pub fn resync_keys(&self) -> Vec<String> {
        self.streams
            .keys()
            .filter(|key| !key.ends_with("@bookTicker"))
            .cloned()
            .collect()
    }
}

/// Service counters exposed at `/metrics`.
#[derive(Debug, Default)]
pub struct Stats {
    pub connections: AtomicU64,
    pub fast_connections: AtomicU64,
    pub terminal_connections: AtomicU64,
    pub connection_rejections: AtomicU64,
    pub fast_connections_rejected: AtomicU64,
    pub terminal_connections_rejected: AtomicU64,
    /// Latest-value frames deferred by the terminal conflation window. These
    /// are held and delivered at the deadline, not dropped.
    pub terminal_conflated: AtomicU64,
    /// Latest-value frames deferred by the terminal frame budget. These are
    /// held and delivered when the budget refills, not dropped.
    pub terminal_throttled: AtomicU64,
    pub messages: AtomicU64,
    pub published: AtomicU64,
    pub resyncs: AtomicU64,
    pub gaps: AtomicU64,
    /// Source errors that may have lost a frame (including decode failures).
    pub source_losses: AtomicU64,
    /// Disconnect/drain signals from a transport.
    pub source_reconnects: AtomicU64,
    /// Successful transport reconnects that still require a snapshot.
    pub source_reconnect_successes: AtomicU64,
    /// Malformed source items whose stream position could not be decoded.
    pub decode_errors: AtomicU64,
    /// Frames carrying an id that is neither this symbol nor another
    /// configured symbol; the symbol is quarantined.
    pub identity_rejections: AtomicU64,
    /// Frames whose stream id disagrees with their decoded body.
    pub stream_mismatches: AtomicU64,
    /// Frames for another configured symbol sharing the same transport.
    pub foreign_frames: AtomicU64,
    /// Repeated loss signals coalesced while the symbol was already stale.
    pub source_loss_coalesced: AtomicU64,
    /// Fresh snapshots accepted after a loss/gap.
    pub source_recoveries: AtomicU64,
    /// Source/engine generations started.
    pub source_generations: AtomicU64,
    /// Frames held because no snapshot has established the current generation.
    pub source_gated_frames: AtomicU64,
    /// Frames discarded because they belong to an older engine epoch.
    pub source_stale_frames: AtomicU64,
    /// Source watchdog stall episodes that requested one restart.
    pub source_watchdog_trips: AtomicU64,
    pub snapshot_requests: AtomicU64,
    pub slow_closes: AtomicU64,
    /// Subscription attempts rejected by the process-wide receiver budget.
    pub subscription_rejections: AtomicU64,
    /// Inbound frames rejected by the per-connection all-frame limiter.
    pub frame_rate_limited: AtomicU64,
    /// Current and peak queued outbound bytes across all connections.
    pub queue_bytes: AtomicU64,
    pub queue_bytes_peak: AtomicU64,
    /// Broadcast receivers that lagged and had to skip or close.
    pub broadcast_lag: AtomicU64,
    /// Current/peak used slots of per-connection outbound queues.
    pub queue_depth: AtomicU64,
    pub queue_peak: AtomicU64,
    /// Time spent framing payloads per connection, and frames framed.
    pub encode_ns_total: AtomicU64,
    pub frames_encoded: AtomicU64,
    /// Close reasons from the soak's injected slow consumers and policy gates.
    pub close_code_1013: AtomicU64,
    pub close_code_policy: AtomicU64,
    /// Trades dropped by the best-effort history tap when its queue is full.
    pub history_dropped_events: AtomicU64,
    /// The same drops attributed to the symbol whose tap failed. The writer
    /// marks only that symbol incomplete; a global counter would hold every
    /// symbol's finality after one symbol's queue filled.
    pub history_dropped_by_symbol: Mutex<HashMap<String, u64>>,
    /// Advisory watermark sends coalesced/dropped when the writer channel was
    /// busy. Watermarks carry no trades and must never mark input loss.
    pub history_watermark_drops: AtomicU64,
    /// Bar rows dropped when a failed upsert cannot be requeued.
    pub history_dropped_rows: AtomicU64,
    /// Pending bar rows retained across outage ticks (gauge, refreshed by the
    /// writer's checkpoint).
    pub history_pending_rows: AtomicU64,
    /// Blocked windows successfully re-derived from the trade spool after an
    /// outage.
    pub history_recovered_windows: AtomicU64,
    /// Flushes skipped because the per-symbol Lease was held by another writer.
    pub history_lease_skipped_flushes: AtomicU64,
    /// Feed-position discontinuities recorded in `bar_gaps`.
    pub history_gaps_detected: AtomicU64,
    /// Rows recovered from the REST tail.
    pub history_rest_rows: AtomicU64,
    /// Poison DECIMAL rows rejected before they can block a later valid batch.
    pub history_decimal_rejected: AtomicU64,
    /// Current independent late windows protected from partial overwrite.
    pub history_blocked_windows: AtomicU64,
    /// Current symbols whose durable history frontier is behind observation.
    pub history_lagging_symbols: AtomicU64,
    pub last_ts_ms: AtomicU64,
}

impl Stats {
    /// Count one history-tap drop for `symbol`, both globally and per symbol.
    pub fn note_history_drop(&self, symbol: &str) {
        self.history_dropped_events.fetch_add(1, Ordering::Relaxed);
        *self
            .history_dropped_by_symbol
            .lock()
            .expect("history drop lock")
            .entry(symbol.to_string())
            .or_default() += 1;
    }

    /// Drops observed for one symbol. The writer compares this with the value
    /// it last acted on so only the affected symbol loses authoritative
    /// finality.
    pub fn history_dropped_for(&self, symbol: &str) -> u64 {
        self.history_dropped_by_symbol
            .lock()
            .expect("history drop lock")
            .get(symbol)
            .copied()
            .unwrap_or(0)
    }

    /// Drops the per-symbol tap-loss attribution when a symbol is retired.
    pub fn forget_history_drops(&self, symbol: &str) {
        self.history_dropped_by_symbol
            .lock()
            .expect("history drop lock")
            .remove(symbol);
    }

    pub fn metrics_json(&self, registry: &Registry) -> serde_json::Value {
        json!({
            "connections": self.connections.load(Ordering::Relaxed),
            "fast_connections": self.fast_connections.load(Ordering::Relaxed),
            "terminal_connections": self.terminal_connections.load(Ordering::Relaxed),
            "connection_rejections": self.connection_rejections.load(Ordering::Relaxed),
            "fast_connections_rejected": self.fast_connections_rejected.load(Ordering::Relaxed),
            "terminal_connections_rejected": self
                .terminal_connections_rejected
                .load(Ordering::Relaxed),
            "terminal_conflated": self.terminal_conflated.load(Ordering::Relaxed),
            "terminal_throttled": self.terminal_throttled.load(Ordering::Relaxed),
            "streams": registry.streams.len(),
            "subscriptions": registry.receivers(),
            "messages": self.messages.load(Ordering::Relaxed),
            "published": self.published.load(Ordering::Relaxed),
            "resyncs": self.resyncs.load(Ordering::Relaxed),
            "gaps": self.gaps.load(Ordering::Relaxed),
            "source_losses": self.source_losses.load(Ordering::Relaxed),
            "source_reconnects": self.source_reconnects.load(Ordering::Relaxed),
            "source_reconnect_successes": self.source_reconnect_successes.load(Ordering::Relaxed),
            "decode_errors": self.decode_errors.load(Ordering::Relaxed),
            "feed_identity_rejections": self.identity_rejections.load(Ordering::Relaxed),
            "feed_stream_mismatches": self.stream_mismatches.load(Ordering::Relaxed),
            "feed_foreign_frames": self.foreign_frames.load(Ordering::Relaxed),
            "source_loss_coalesced": self.source_loss_coalesced.load(Ordering::Relaxed),
            "source_recoveries": self.source_recoveries.load(Ordering::Relaxed),
            "source_generations": self.source_generations.load(Ordering::Relaxed),
            "source_gated_frames": self.source_gated_frames.load(Ordering::Relaxed),
            "source_stale_frames": self.source_stale_frames.load(Ordering::Relaxed),
            "source_watchdog_trips": self.source_watchdog_trips.load(Ordering::Relaxed),
            "snapshot_requests": self.snapshot_requests.load(Ordering::Relaxed),
            "slow_closes": self.slow_closes.load(Ordering::Relaxed),
            "subscription_rejections": self.subscription_rejections.load(Ordering::Relaxed),
            "frame_rate_limited": self.frame_rate_limited.load(Ordering::Relaxed),
            "queue_bytes": self.queue_bytes.load(Ordering::Relaxed),
            "queue_bytes_peak": self.queue_bytes_peak.load(Ordering::Relaxed),
            "broadcast_lag": self.broadcast_lag.load(Ordering::Relaxed),
            "queue_depth": self.queue_depth.load(Ordering::Relaxed),
            "queue_peak": self.queue_peak.load(Ordering::Relaxed),
            "encode_ns_total": self.encode_ns_total.load(Ordering::Relaxed),
            "frames_encoded": self.frames_encoded.load(Ordering::Relaxed),
            "close_code_1013": self.close_code_1013.load(Ordering::Relaxed),
            "close_code_policy": self.close_code_policy.load(Ordering::Relaxed),
            "history_dropped_events": self.history_dropped_events.load(Ordering::Relaxed),
            "history_watermark_drops": self.history_watermark_drops.load(Ordering::Relaxed),
            "history_dropped_rows": self.history_dropped_rows.load(Ordering::Relaxed),
            "history_pending_rows": self.history_pending_rows.load(Ordering::Relaxed),
            "history_recovered_windows": self.history_recovered_windows.load(Ordering::Relaxed),
            "history_lease_skipped_flushes": self
                .history_lease_skipped_flushes
                .load(Ordering::Relaxed),
            "history_gaps_detected": self.history_gaps_detected.load(Ordering::Relaxed),
            "history_rest_rows": self.history_rest_rows.load(Ordering::Relaxed),
            "bar_decimal_rejected_total": self.history_decimal_rejected.load(Ordering::Relaxed),
            "history_blocked_windows": self.history_blocked_windows.load(Ordering::Relaxed),
            "history_lagging_symbols": self.history_lagging_symbols.load(Ordering::Relaxed),
            "last_ts_ms": self.last_ts_ms.load(Ordering::Relaxed),
        })
    }
}

#[derive(Debug, Default)]
struct DepthWindow {
    bids: BTreeSet<Fixed>,
    asks: BTreeSet<Fixed>,
    first_seq: Option<u64>,
    last_seq: Option<u64>,
    ts_ms: u64,
    changed: bool,
    /// Last `lastUpdateId` emitted for this speed; each depth stream has its
    /// own contiguous update sequence.
    last_update_id: Option<u64>,
}

impl DepthWindow {
    fn add(&mut self, msg: &MarketMessage, updates: &[matchengine_raft::market_data::LevelUpdate]) {
        for update in updates {
            match update.side {
                OrderSide::Buy => {
                    self.bids.insert(update.level.price);
                }
                OrderSide::Sell => {
                    self.asks.insert(update.level.price);
                }
            }
        }
        self.first_seq = Some(
            self.first_seq
                .map_or(msg.market_seq, |seq| seq.min(msg.market_seq)),
        );
        self.last_seq = Some(
            self.last_seq
                .map_or(msg.market_seq, |seq| seq.max(msg.market_seq)),
        );
        // The engine publishes one depth message per entry, including entries
        // that changed no visible level. Keep the sequence range contiguous
        // for the next real update, but do not turn a no-op into a WS frame.
        if updates.is_empty() {
            return;
        }
        self.ts_ms = msg.ts_ms;
        self.changed = true;
    }

    fn reset(&mut self) {
        self.bids.clear();
        self.asks.clear();
        self.first_seq = None;
        self.last_seq = None;
        self.changed = false;
    }
}

/// Coalesce reconnect/decode bursts per symbol. The five-second retry tick is
/// the outer bound when the first request could not be published.
const RESYNC_REQUEST_DEBOUNCE: Duration = Duration::from_secs(5);

/// The stream a decoded body must travel on.
fn expected_stream(body: &MessageBody) -> u16 {
    match body {
        MessageBody::Trade(_) => STREAM_TRADE,
        MessageBody::Bbo(_) => STREAM_BBO,
        MessageBody::DepthSnapshot(_) => STREAM_DEPTH_SNAPSHOT,
        MessageBody::DepthDelta(_) => STREAM_DEPTH_DELTA,
        MessageBody::Lifecycle(_) => STREAM_LIFECYCLE,
        MessageBody::Status(_) | MessageBody::Gap(_) => STREAM_STATUS,
        MessageBody::Bar(_) => STREAM_BAR,
    }
}

/// The feed task's owned state.
pub struct Feed {
    symbol: SymbolSpec,
    bar_intervals_ms: Vec<u64>,
    lifecycle: bool,
    extensions: bool,
    snapshot_levels: usize,
    heartbeat_timeout: Duration,
    snapshot_requester: Option<SnapshotRequester>,
    shared: Arc<Mutex<SharedState>>,
    registry: Arc<Mutex<Registry>>,
    stats: Arc<Stats>,
    /// Last seen `(market_seq, sub_seq)` per stream id, for replay dedupe.
    seen: HashMap<u16, (u64, u16)>,
    /// Last depth position incorporated into the book. A recovery snapshot must
    /// reach this frontier before it can clear `depth_stale`.
    depth_frontier: u64,
    /// Highest non-snapshot source position observed since the last accepted
    /// snapshot. Snapshot BBO frames use the snapshot boundary and are excluded.
    last_observed_seq: Option<u64>,
    /// Frontier captured when loss was detected; older snapshots are delayed
    /// pre-loss images and cannot prove recovery.
    recovery_min_seq: Option<u64>,
    /// Boundary of the last accepted snapshot. Frames below it are already in
    /// the snapshot; the boundary itself is the next sequence and remains valid.
    recovered_boundary: Option<u64>,
    /// Per-symbol debounce for automatic loss/reconnect snapshot requests.
    last_resync_request: Option<Instant>,
    /// True when the next accepted snapshot closes a loss/gap (not merely a
    /// startup/leader RESET snapshot). Drives the recovery metric.
    loss_recovery_pending: bool,
    /// Typed tap into the historical writer, enabled by `--history`.
    history_tx: Option<mpsc::Sender<HistoryEvent>>,
    /// Supervises this feed's task.
    task_health: Option<Arc<TaskHealth>>,
    /// Every configured symbol id on this process. Frames for another
    /// configured symbol share the transport in a multicast group and are
    /// ignored; an unconfigured id is a contract violation. Discovery adds ids
    /// at runtime, so the set is read under a short lock.
    configured_symbol_ids: Option<Arc<RwLock<HashSet<u32>>>>,
    fast: DepthWindow,
    slow: DepthWindow,
    /// Service-side source generation; starts at 1 and increments on a
    /// reconnect/loss or an engine reset/epoch change.
    source_generation: u64,
}

impl Feed {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        symbol: SymbolSpec,
        bar_intervals_ms: Vec<u64>,
        lifecycle: bool,
        extensions: bool,
        snapshot_levels: usize,
        heartbeat_timeout: Duration,
        shared: Arc<Mutex<SharedState>>,
        registry: Arc<Mutex<Registry>>,
        stats: Arc<Stats>,
        snapshot_requester: Option<SnapshotRequester>,
    ) -> Self {
        {
            let mut state = shared.lock().expect("state lock");
            state.source_generation = 1;
            state.source_ready = false;
        }
        Self {
            symbol,
            bar_intervals_ms,
            lifecycle,
            extensions,
            snapshot_levels,
            heartbeat_timeout,
            snapshot_requester,
            shared,
            registry,
            stats,
            seen: HashMap::new(),
            depth_frontier: 0,
            last_observed_seq: None,
            recovery_min_seq: None,
            recovered_boundary: None,
            last_resync_request: None,
            loss_recovery_pending: false,
            history_tx: None,
            task_health: None,
            configured_symbol_ids: None,
            fast: DepthWindow::default(),
            slow: DepthWindow::default(),
            source_generation: 1,
        }
    }

    /// Attaches the optional historical writer tap.
    pub fn with_history(mut self, tx: Option<mpsc::Sender<HistoryEvent>>) -> Self {
        self.history_tx = tx;
        self
    }

    /// Attaches the shared critical-task health registry.
    pub fn with_task_health(mut self, health: Arc<TaskHealth>) -> Self {
        self.task_health = Some(health);
        self
    }

    /// Tells the feed which other symbol ids are configured on this process.
    /// Their frames are expected on a shared multicast channel and ignored.
    pub fn with_configured_symbol_ids(mut self, ids: Arc<RwLock<HashSet<u32>>>) -> Self {
        self.configured_symbol_ids = Some(ids);
        self
    }

    fn mark_history_incomplete(&self) {
        if let Some(tx) = &self.history_tx
            && tx
                .try_send(HistoryEvent::Incomplete {
                    symbol: self.symbol.symbol.clone(),
                })
                .is_err()
        {
            self.stats.note_history_drop(&self.symbol.symbol);
        }
    }

    fn reject_identity(&mut self, message: &MarketMessage) {
        let count = self
            .stats
            .identity_rejections
            .fetch_add(1, Ordering::Relaxed)
            + 1;
        if count == 1 || count.is_multiple_of(1_000) {
            tracing::warn!(
                symbol = %self.symbol.symbol,
                expected = self.symbol.symbol_id,
                got = message.symbol_id,
                rejections = count,
                "discarding frame with an unconfigured symbol id"
            );
        }
        self.quarantine(format!(
            "unconfigured symbol_id {} (expected {}); {} rejection(s)",
            message.symbol_id, self.symbol.symbol_id, count
        ));
    }

    fn reject_stream(&mut self, message: &MarketMessage, expected: u16) {
        let count = self.stats.stream_mismatches.fetch_add(1, Ordering::Relaxed) + 1;
        if count == 1 || count.is_multiple_of(1_000) {
            tracing::warn!(
                symbol = %self.symbol.symbol,
                stream = message.stream,
                expected,
                mismatches = count,
                "discarding frame whose stream id disagrees with its body"
            );
        }
        self.quarantine(format!(
            "stream {} does not match decoded body stream {expected}; {} mismatch(es)",
            message.stream, count
        ));
    }

    /// Marks the symbol unready on the first contract violation. The state is
    /// sticky: a later valid frame cannot prove the contaminated feed is gone.
    fn quarantine(&mut self, reason: String) {
        let first = {
            let mut state = self.shared.lock().expect("state lock");
            if state.semantic_error.is_none() {
                state.semantic_error = Some(reason.clone());
                true
            } else {
                false
            }
        };
        if !first {
            return;
        }
        tracing::error!(
            symbol = %self.symbol.symbol,
            %reason,
            "feed semantic identity violated; symbol quarantined"
        );
        self.mark_history_incomplete();
        self.mark_depth_stale("semantic_mismatch", 0);
    }

    /// Asks the engine for a fresh snapshot when the optional transport
    /// requester exists. Returns false when no requester is configured or the
    /// request queue is full.
    pub fn request_snapshot(&self, reason: &str) -> bool {
        let Some(requester) = &self.snapshot_requester else {
            return false;
        };
        let depth = self.snapshot_levels.clamp(1, usize::from(u16::MAX)) as u16;
        let sent = requester.request(depth);
        if sent {
            self.stats.snapshot_requests.fetch_add(1, Ordering::Relaxed);
            tracing::debug!(%reason, depth, "requested fresh market-data snapshot");
        } else {
            tracing::warn!(%reason, "snapshot request queue full or transport stopped");
        }
        sent
    }

    /// Requests a loss-recovery snapshot at most once per debounce window for
    /// this symbol. The first transition to stale bypasses the debounce so a
    /// reconnect is acted on immediately.
    fn request_resync_snapshot(&mut self, reason: &str, first_loss: bool) -> bool {
        let now = Instant::now();
        if !first_loss
            && self
                .last_resync_request
                .is_some_and(|last| now.duration_since(last) < RESYNC_REQUEST_DEBOUNCE)
        {
            return false;
        }
        self.last_resync_request = Some(now);
        self.request_snapshot(reason)
    }

    fn handle_source_error(&mut self, error: &std::io::Error) {
        let signal = error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<SourceError>());
        let kind = signal.map_or(SourceErrorKind::Loss, SourceError::kind);
        if let Some(symbol_id) = signal.and_then(SourceError::symbol_id)
            && symbol_id != self.symbol.symbol_id
        {
            tracing::warn!(
                %error,
                expected_symbol_id = self.symbol.symbol_id,
                "ignoring source-loss signal for another symbol"
            );
            return;
        }

        if matches!(kind, SourceErrorKind::Semantic) {
            self.stats.stream_mismatches.fetch_add(1, Ordering::Relaxed);
            self.quarantine(error.to_string());
            return;
        }
        if matches!(kind, SourceErrorKind::Reconnected) {
            // A successful reconnect is a liveness event, not a new
            // generation. The preceding `Reconnect` owns the invalidation and
            // already requested the snapshot; marking again here would hold
            // finality on a benign reconnect notification.
            self.stats
                .source_reconnect_successes
                .fetch_add(1, Ordering::Relaxed);
            let needs_snapshot = !self.shared.lock().expect("state lock").source_ready;
            tracing::info!(
                source = signal.map_or("unknown", SourceError::source),
                stream_id = signal.and_then(SourceError::stream_id),
                needs_snapshot,
                "market-data source reconnected; continuity retained"
            );
            if needs_snapshot {
                // The reconnect gate opened at the preceding Reconnect; its
                // request may have raced the disconnected transport. Retry
                // through the debounce so immediate signal pairs coalesce.
                self.request_resync_snapshot("source_reconnected", false);
            }
            return;
        }

        self.stats.source_losses.fetch_add(1, Ordering::Relaxed);
        self.mark_history_incomplete();
        match kind {
            SourceErrorKind::Decode => {
                self.stats.decode_errors.fetch_add(1, Ordering::Relaxed);
            }
            SourceErrorKind::Reconnect => {
                self.stats.source_reconnects.fetch_add(1, Ordering::Relaxed);
            }
            SourceErrorKind::Stalled => {
                self.stats
                    .source_watchdog_trips
                    .fetch_add(1, Ordering::Relaxed);
            }
            SourceErrorKind::Loss => {}
            SourceErrorKind::Reconnected | SourceErrorKind::Semantic => {}
        }
        tracing::warn!(
            source = signal.map_or("unknown", SourceError::source),
            stream_id = signal.and_then(SourceError::stream_id),
            %error,
            "market-data source continuity is uncertain; resync required"
        );
        let first_loss = self.mark_depth_stale(kind.reason(), 0);
        if !first_loss {
            self.stats
                .source_loss_coalesced
                .fetch_add(1, Ordering::Relaxed);
        }
        // A transport loss/restart starts a new readiness gate: frames from
        // the source must not become publishable until a snapshot for this
        // generation arrives.
        if first_loss {
            self.begin_source_generation(kind.reason());
        }
    }

    /// Tracks the highest depth position observed for this generation,
    /// including deltas held by the readiness gate. A recovery snapshot must
    /// include every observed depth mutation; trades/BBO can be applied after
    /// the snapshot and do not raise this boundary.
    fn note_depth_position(&mut self, message: &MarketMessage, recovering: bool) {
        if !matches!(&message.body, MessageBody::DepthDelta(_)) {
            return;
        }
        self.last_observed_seq = Some(
            self.last_observed_seq
                .map_or(message.market_seq, |seq| seq.max(message.market_seq)),
        );
        if recovering {
            let required = message.market_seq.saturating_add(1);
            self.recovery_min_seq = Some(
                self.recovery_min_seq
                    .map_or(required, |seq| seq.max(required)),
            );
        }
    }

    /// Invalidates the current source generation without assuming the engine's
    /// sequence space restarted. Old snapshots below the loss frontier remain
    /// unusable; every non-snapshot frame is held until a fresh snapshot for
    /// this generation is accepted.
    fn begin_source_generation(&mut self, reason: &str) {
        self.source_generation = self.source_generation.saturating_add(1);
        self.stats
            .source_generations
            .fetch_add(1, Ordering::Relaxed);
        {
            let mut state = self.shared.lock().expect("state lock");
            state.source_generation = self.source_generation;
            state.source_ready = false;
            state.snapshot_seen = false;
        }
        tracing::warn!(
            generation = self.source_generation,
            reason,
            "market-data source generation invalidated; holding frames for a fresh snapshot"
        );
    }

    /// Starts an engine reset/epoch generation. A RESET snapshot (or a frame
    /// with a newer Raft term) may restart the sequence space, so the old
    /// sequence comparisons are cleared before the snapshot is accepted.
    fn begin_engine_generation(&mut self, epoch: u64, reason: &str, request_snapshot: bool) {
        self.source_generation = self.source_generation.saturating_add(1);
        self.stats
            .source_generations
            .fetch_add(1, Ordering::Relaxed);
        self.seen.clear();
        self.depth_frontier = 0;
        self.last_observed_seq = None;
        self.recovery_min_seq = None;
        self.recovered_boundary = None;
        self.last_resync_request = None;
        self.fast.reset();
        self.slow.reset();
        {
            let mut state = self.shared.lock().expect("state lock");
            state.epoch = epoch;
            state.source_generation = self.source_generation;
            state.source_ready = false;
            state.snapshot_seen = false;
            state.depth_stale = true;
        }
        if request_snapshot {
            self.request_snapshot(reason);
        }
        tracing::warn!(
            generation = self.source_generation,
            epoch,
            reason,
            "market-data engine generation changed; holding frames for a fresh snapshot"
        );
    }

    /// Marks the symbol incomplete and starts one coalesced resync. Returns true
    /// only for the first stale transition, which owns the client notification.
    fn mark_depth_stale(&mut self, reason: &str, dropped: u32) -> bool {
        self.loss_recovery_pending = true;
        // Snapshot boundaries are next-sequence values. If we observed frame N,
        // only a snapshot with boundary >= N + 1 includes that frame.
        let frontier = self.last_observed_seq.map_or(self.depth_frontier, |seq| {
            seq.saturating_add(1).max(self.depth_frontier)
        });
        let first_loss = {
            let mut state = self.shared.lock().expect("state lock");
            let first_loss = !state.depth_stale;
            state.depth_stale = true;
            if self.recovery_min_seq.is_none() {
                self.recovery_min_seq = Some(frontier);
            }
            first_loss
        };
        if first_loss {
            // Deltas already applied to the shadow book but not flushed must not
            // leak after the resync notice. The fresh snapshot replaces them.
            self.fast.reset();
            self.slow.reset();
            self.broadcast_resync(reason, dropped);
        }
        self.request_resync_snapshot(reason, first_loss);
        first_loss
    }

    /// Runs until the source ends or the service stops.
    pub async fn run(mut self, mut source: BoxedSource, mut stop: watch::Receiver<bool>) {
        let mut guard = self
            .task_health
            .as_ref()
            .map(|health| health.guard(format!("feed:{}", self.symbol.symbol)));
        let mut fast = tokio::time::interval(Duration::from_millis(Speed::Ms100.millis()));
        let mut slow = tokio::time::interval(Duration::from_millis(Speed::Ms1000.millis()));
        let mut snapshot_retry = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(5),
            Duration::from_secs(5),
        );
        fast.set_missed_tick_behavior(MissedTickBehavior::Skip);
        slow.set_missed_tick_behavior(MissedTickBehavior::Skip);
        snapshot_retry.set_missed_tick_behavior(MissedTickBehavior::Skip);
        // A fresh process has no cached book. Ask for a snapshot immediately,
        // even before the first WebSocket subscriber, so readiness does not
        // depend on a client joining.
        self.request_snapshot("startup");
        loop {
            tokio::select! {
                _ = stop.changed() => break,
                _ = fast.tick() => self.flush(Speed::Ms100),
                _ = slow.tick() => self.flush(Speed::Ms1000),
                _ = snapshot_retry.tick() => {
                    let (seen, stale) = {
                        let state = self.shared.lock().expect("state lock");
                        (state.snapshot_seen, state.depth_stale)
                    };
                    if stale {
                        self.request_resync_snapshot("resync-retry", false);
                    } else if !seen {
                        self.request_snapshot("startup-retry");
                    }
                }
                item = source.next() => match item {
                    Some(Ok(message)) => self.apply(message),
                    Some(Err(error)) => self.handle_source_error(&error),
                    None => {
                        self.handle_source_error(&std::io::Error::other("source ended"));
                        break;
                    }
                },
            }
        }
        // A per-symbol stop (dynamic discovery removal or rotation) is a
        // controlled drain, not a critical task failure.
        if *stop.borrow()
            && let Some(guard) = guard.as_mut()
        {
            guard.disarm();
        }
    }

    fn apply(&mut self, message: MarketMessage) {
        if message.symbol_id == 0
            && self.symbol.symbol_id != 0
            && message.flags & flags::RESET != 0
            && matches!(message.body, MessageBody::DepthSnapshot(_))
        {
            // The engine can publish its start-up reset before ConfigureSymbol
            // assigns a non-zero id. It is an empty pre-config snapshot, not a
            // misrouted instrument frame; ignore it and wait for the config
            // reset instead of quarantining the feed.
            self.stats.foreign_frames.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if message.symbol_id != self.symbol.symbol_id {
            let foreign = self.configured_symbol_ids.as_ref().is_some_and(|ids| {
                ids.read()
                    .expect("configured symbol id lock")
                    .contains(&message.symbol_id)
            });
            if foreign {
                // A multicast group can carry several configured instruments;
                // each feed only applies its own id.
                self.stats.foreign_frames.fetch_add(1, Ordering::Relaxed);
                return;
            }
            self.reject_identity(&message);
            return;
        }
        let expected = expected_stream(&message.body);
        if message.stream != expected {
            self.reject_stream(&message, expected);
            return;
        }
        // Idle heartbeats intentionally repeat the same `(market_seq, sub_seq)`
        // key while the book is quiet; they are liveness/diagnostic frames, not
        // deterministic tape entries, so let every one through.
        let heartbeat = message.stream == STREAM_STATUS && message.sub_seq == HEARTBEAT_SUB_SEQ;
        let is_snapshot = matches!(&message.body, MessageBody::DepthSnapshot(_));
        let reset = message.flags & flags::RESET != 0;
        let current_epoch = self.shared.lock().expect("state lock").epoch;
        if reset && is_snapshot && (current_epoch == 0 || message.epoch > current_epoch) {
            // A RESET snapshot from a new engine generation is authoritative
            // even when the book was healthy: the engine may have restarted
            // its sequence space. A same-epoch RESET can be a delayed
            // pre-loss image and remains subject to the loss frontier below.
            self.begin_engine_generation(message.epoch, "reset_snapshot", false);
        } else if message.epoch != 0 && current_epoch != 0 && message.epoch < current_epoch {
            self.stats
                .source_stale_frames
                .fetch_add(1, Ordering::Relaxed);
            return;
        } else if message.epoch != 0 && message.epoch > current_epoch {
            // A newer Raft term is a new engine generation. Do not publish any
            // payload from it until its snapshot establishes the book.
            self.begin_engine_generation(message.epoch, "epoch_change", !is_snapshot);
            if !is_snapshot {
                // The generation-opening frame is current, so the recovery
                // snapshot must cover it even though it is not published.
                self.note_depth_position(&message, true);
                return;
            }
        } else if message.epoch == 0 && current_epoch != 0 {
            // A pre-generation/unknown epoch frame cannot be ordered after the
            // current engine generation.
            self.stats
                .source_stale_frames
                .fetch_add(1, Ordering::Relaxed);
            return;
        }
        let source_ready = self.shared.lock().expect("state lock").source_ready;
        if !is_snapshot && !source_ready {
            // Readiness-gated startup/reconnect: heartbeats and market data
            // from this source are held until a fresh snapshot is accepted.
            // Still track the position so the snapshot must cover it.
            self.note_depth_position(&message, true);
            self.stats
                .source_gated_frames
                .fetch_add(1, Ordering::Relaxed);
            return;
        }
        if is_snapshot
            && self
                .recovery_min_seq
                .is_some_and(|frontier| message.market_seq < frontier)
        {
            // A snapshot captured before the last known delta cannot repair the
            // hole, even if it arrives later on the reconnected source.
            return;
        }
        let stale = self.shared.lock().expect("state lock").depth_stale;
        if !heartbeat && !is_snapshot {
            if self
                .recovered_boundary
                .is_some_and(|boundary| message.market_seq < boundary)
            {
                return;
            }
            // Dedupe replayed JSONL lines and duplicate feeds by stream position.
            let position = (message.market_seq, message.sub_seq);
            if let Some(previous) = self.seen.get(&message.stream)
                && position <= *previous
            {
                return;
            }
            if !(stale && matches!(&message.body, MessageBody::DepthDelta(_))) {
                self.seen.insert(message.stream, position);
            }
        }
        self.note_depth_position(&message, stale);
        if stale && matches!(&message.body, MessageBody::DepthDelta(_)) {
            // Do not apply a delta until a fresh snapshot establishes the book
            // boundary. It was not inserted into `seen`, so a valid retransmit
            // after an earlier snapshot is not mistaken for an applied frame.
            return;
        }
        self.stats.messages.fetch_add(1, Ordering::Relaxed);
        self.stats
            .last_ts_ms
            .store(message.ts_ms, Ordering::Relaxed);

        let snapshot_bbo = matches!(&message.body, MessageBody::Bbo(_)) && message.sub_seq != 0;
        let deterministic_event = !heartbeat
            && !is_snapshot
            && !snapshot_bbo
            && message.flags & flags::GAP == 0
            && !matches!(&message.body, MessageBody::Gap(_));
        {
            let mut state = self.shared.lock().expect("state lock");
            state.last_ts_ms = message.ts_ms;
            state.epoch = message.epoch;
            state.leader_id = message.leader_id;
            state.heartbeat_deadline = Some(std::time::Instant::now() + self.heartbeat_timeout);
            if deterministic_event {
                state.event_watermark_ms = state.event_watermark_ms.max(message.ts_ms);
            }
        }

        match &message.body {
            MessageBody::DepthSnapshot(snapshot) => self.apply_snapshot(&message, snapshot),
            MessageBody::DepthDelta(updates) => self.apply_delta(&message, updates),
            MessageBody::Bbo(bbo) => {
                let update_id = message.market_seq + 1;
                {
                    let mut state = self.shared.lock().expect("state lock");
                    state.bbo = Some(bbo.clone());
                    state.bbo_update_id = update_id;
                }
                let payload = protocol::book_ticker_payload(&self.symbol, bbo, update_id);
                self.publish("bookTicker", payload);
                let ticker = {
                    let state = self.shared.lock().expect("state lock");
                    protocol::option_ticker_payload(
                        &self.symbol,
                        &state.rolling,
                        state.bbo.as_ref(),
                        message.ts_ms,
                    )
                };
                self.publish("optionTicker", ticker);
            }
            MessageBody::Trade(fills) => {
                self.accumulate_quotes(fills);
                for fill in fills {
                    let payload = protocol::trade_payload(&self.symbol, fill);
                    self.publish("trade", payload);
                    if let Some(tx) = &self.history_tx {
                        let event = HistoryEvent::Trade(HistoryTrade {
                            symbol: self.symbol.symbol.clone(),
                            symbol_id: u64::from(self.symbol.symbol_id),
                            ts_ms: fill.ts_ms,
                            price: fill.price,
                            volume: fill.volume,
                            quote_volume: fill.quote_volume,
                            taker_buy: fill.taker_side == OrderSide::Buy,
                            log_index: fill.log_index,
                            ordinal: fill.ordinal,
                            market_seq: message.market_seq,
                        });
                        // Never back-pressure the match/feed path: the tap is
                        // best-effort and a gap is surfaced by the DB-backed
                        // query rather than by blocking the tape. Count every
                        // rejection so /metrics exposes the loss instead of
                        // silently dropping trades.
                        if tx.try_send(event).is_err() {
                            self.stats.note_history_drop(&self.symbol.symbol);
                        }
                    }
                }
                let ticker_ts = fills.last().map_or(message.ts_ms, |fill| fill.ts_ms);
                let ticker = {
                    let state = self.shared.lock().expect("state lock");
                    protocol::option_ticker_payload(
                        &self.symbol,
                        &state.rolling,
                        state.bbo.as_ref(),
                        ticker_ts,
                    )
                };
                self.publish("optionTicker", ticker);
                if self.extensions {
                    let payload = protocol::sweep_payload(&self.symbol, &message);
                    if !payload.is_empty() {
                        self.publish("sweep", payload);
                    }
                }
            }
            MessageBody::Lifecycle(records) => {
                if self.lifecycle {
                    let payload = protocol::lifecycle_payload(&self.symbol, records, message.ts_ms);
                    self.publish("lifecycle", payload);
                }
            }
            MessageBody::Bar(bar) => {
                // With history enabled the kline path is derived from trades by
                // the writer task; engine bars stay as a diagnostic frame only.
                if self.history_tx.is_none() {
                    let closed = message.flags & flags::BAR_CLOSE != 0;
                    let quote = {
                        let mut state = self.shared.lock().expect("state lock");
                        state.bars.insert(bar.interval_ms, bar.clone());
                        state.record_bar(bar, closed);
                        state
                            .bar_quote
                            .get(&(bar.interval_ms, bar.window_start_ms))
                            .copied()
                            .unwrap_or(Fixed::ZERO)
                    };
                    let payload = protocol::kline_payload(
                        &self.symbol,
                        bar,
                        quote,
                        message.ts_ms,
                        closed,
                        message.market_seq,
                        0,
                    );
                    let key = format!("kline_{}", protocol::kline_label(bar.interval_ms));
                    self.publish(&key, payload);
                }
            }
            MessageBody::Status(status) => {
                if message.flags & flags::GAP != 0 {
                    self.mark_history_incomplete();
                }
                {
                    let mut state = self.shared.lock().expect("state lock");
                    state.status = Some(status.clone());
                }
                if self.extensions {
                    let (last_update_id, ready) = {
                        let state = self.shared.lock().expect("state lock");
                        (state.last_update_id, state.ready())
                    };
                    let payload = protocol::status_payload(
                        &self.symbol,
                        status,
                        last_update_id,
                        message.epoch,
                        message.leader_id,
                        ready,
                        message.ts_ms,
                    );
                    self.publish("status", payload);
                }
            }
            MessageBody::Gap(gap) => {
                self.stats.gaps.fetch_add(1, Ordering::Relaxed);
                self.mark_history_incomplete();
                if self.mark_depth_stale("gap", gap.dropped) {
                    self.begin_source_generation("gap");
                }
            }
        }
        if deterministic_event
            && let Some(tx) = &self.history_tx
            && tx
                .try_send(HistoryEvent::Watermark {
                    symbol: self.symbol.symbol.clone(),
                    ts_ms: message.ts_ms,
                })
                .is_err()
        {
            // A watermark is an advisory event-time hint, not a trade. Dropping
            // it must not fabricate an input-loss gap; the next frame carries a
            // newer watermark. Expose the drop separately.
            self.stats
                .history_watermark_drops
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    fn apply_snapshot(
        &mut self,
        message: &MarketMessage,
        snapshot: &matchengine_raft::market_data::DepthSnapshotRecord,
    ) {
        // Periodic reset snapshots refresh the book for late joiners. A
        // continuous consumer already has the same state and must keep its
        // update-id stream contiguous, so healthy streams ignore them. After a
        // loss/gap, only a snapshot at or beyond the lost frontier is accepted.
        let (seen, stale) = {
            let state = self.shared.lock().expect("state lock");
            (state.snapshot_seen, state.depth_stale)
        };
        tracing::debug!(
            symbol = %self.symbol.symbol,
            seen,
            stale,
            market_seq = message.market_seq,
            epoch = message.epoch,
            flags = message.flags,
            "depth snapshot candidate"
        );
        if seen && !stale {
            let reset = message.flags & flags::RESET != 0;
            if !reset || message.market_seq < self.depth_frontier {
                return;
            }
        }
        if self
            .recovery_min_seq
            .is_some_and(|frontier| message.market_seq < frontier)
        {
            return;
        }
        let recovering = self.loss_recovery_pending || self.recovery_min_seq.is_some();

        let mut state = self.shared.lock().expect("state lock");
        state.depth.clear();
        for level in &snapshot.bids {
            state
                .depth
                .apply(OrderSide::Buy, level.price, level.volume, level.orders);
        }
        for level in &snapshot.asks {
            state
                .depth
                .apply(OrderSide::Sell, level.price, level.volume, level.orders);
        }
        // The snapshot is authoritative for the current top of book too.
        // Reconcile the cached BBO so a snapshot of an emptied book cannot
        // leave a stale resting bid/ask visible to `bookTicker` snapshots or
        // the option mark projection (which merges `state.bbo`).
        if let Some(bbo) = state.bbo.as_mut() {
            let best_bid = snapshot.bids.first();
            let best_ask = snapshot.asks.first();
            bbo.bid = best_bid.map_or(Fixed::ZERO, |level| level.price);
            bbo.bid_volume = best_bid.map_or(Fixed::ZERO, |level| level.volume);
            bbo.ask = best_ask.map_or(Fixed::ZERO, |level| level.price);
            bbo.ask_volume = best_ask.map_or(Fixed::ZERO, |level| level.volume);
            bbo.mid = if bbo.bid > Fixed::ZERO && bbo.ask > Fixed::ZERO {
                bbo.bid.midpoint(bbo.ask)
            } else {
                None
            };
            bbo.spread = if bbo.bid > Fixed::ZERO && bbo.ask > Fixed::ZERO {
                Some(bbo.ask - bbo.bid)
            } else {
                None
            };
        }
        // The snapshot is anchored at the next market sequence; its last
        // included update id is therefore `market_seq` itself in 1-based form.
        state.last_update_id = message.market_seq;
        state.snapshot_seen = true;
        state.source_ready = true;
        state.depth_stale = false;
        drop(state);

        self.depth_frontier = message.market_seq;
        self.last_observed_seq = None;
        self.recovery_min_seq = None;
        self.recovered_boundary = Some(message.market_seq);
        self.last_resync_request = None;
        self.loss_recovery_pending = false;
        // Positions at/below the old frontier may have been observed while the
        // symbol was stale. The snapshot is now authoritative for everything
        // below its next-sequence boundary.
        self.seen.clear();
        if recovering {
            self.stats.source_recoveries.fetch_add(1, Ordering::Relaxed);
        }
        self.fast.last_update_id = Some(message.market_seq);
        self.slow.last_update_id = Some(message.market_seq);
        self.fast.reset();
        self.slow.reset();

        if message.flags & flags::RESET != 0 || recovering {
            self.broadcast_depth_resync("reset", 0);
            // Give every depth subscriber a fresh snapshot frame.
            // Copy the levels under the lock, then encode outside it: JSON
            // building must not hold a std mutex that WebSocket sessions need.
            let (bids, asks, last_update_id, last_ts_ms) = {
                let state = self.shared.lock().expect("state lock");
                (
                    state.depth.top(OrderSide::Buy, self.snapshot_levels),
                    state.depth.top(OrderSide::Sell, self.snapshot_levels),
                    state.last_update_id,
                    state.last_ts_ms,
                )
            };
            let payload = protocol::depth_snapshot_payload(
                &self.symbol,
                last_update_id,
                &bids,
                &asks,
                last_ts_ms,
            );
            let prefix = format!("{}@", self.symbol.symbol);
            let keys: Vec<String> = self
                .registry
                .lock()
                .expect("registry lock")
                .depth_keys()
                .into_iter()
                .filter(|key| key.starts_with(&prefix) && key.contains("@depth@"))
                .collect();
            for key in keys {
                self.publish_key(&key, payload.clone());
            }
            // Partial-depth subscribers are latest-value consumers, but their
            // value still came from the stale book. Seed every active partial
            // stream from the accepted snapshot as part of the same recovery.
            for levels in [5usize, 10, 20] {
                let key = format!("{}@depth{levels}@100ms", self.symbol.symbol);
                let subscribed = self
                    .registry
                    .lock()
                    .expect("registry lock")
                    .has_subscribers(&key);
                let slow_key = format!("{}@depth{levels}@1000ms", self.symbol.symbol);
                let slow_subscribed = self
                    .registry
                    .lock()
                    .expect("registry lock")
                    .has_subscribers(&slow_key);
                if !subscribed && !slow_subscribed {
                    continue;
                }
                let (bids, asks, last_update_id) = {
                    let state = self.shared.lock().expect("state lock");
                    (
                        state.depth.top(OrderSide::Buy, levels),
                        state.depth.top(OrderSide::Sell, levels),
                        state.last_update_id,
                    )
                };
                let payload =
                    protocol::depth_partial_payload(&self.symbol, last_update_id, &bids, &asks);
                if subscribed {
                    self.publish_key(&key, payload.clone());
                }
                if slow_subscribed {
                    self.publish_key(&slow_key, payload);
                }
            }
        }
    }

    fn apply_delta(
        &mut self,
        message: &MarketMessage,
        updates: &[matchengine_raft::market_data::LevelUpdate],
    ) {
        let stale = {
            let state = self.shared.lock().expect("state lock");
            !state.snapshot_seen || state.depth_stale
        };
        if stale {
            return;
        }
        self.depth_frontier = self.depth_frontier.max(message.market_seq);
        {
            let mut state = self.shared.lock().expect("state lock");
            for update in updates {
                state.depth.apply(
                    update.side,
                    update.level.price,
                    update.level.volume,
                    update.level.orders,
                );
            }
        }
        self.fast.add(message, updates);
        self.slow.add(message, updates);
    }

    fn flush(&mut self, speed: Speed) {
        let (first_seq, last_seq, previous_update_id, ts_ms, bid_prices, ask_prices) = {
            let window = match speed {
                Speed::Ms100 => &self.fast,
                Speed::Ms1000 => &self.slow,
            };
            if !window.changed {
                return;
            }
            (
                window.first_seq.expect("changed window has a sequence"),
                window.last_seq.expect("changed window has a sequence"),
                window.last_update_id,
                window.ts_ms,
                window.bids.clone(),
                window.asks.clone(),
            )
        };

        // Each speed is its own diff stream: its `U` continues from the
        // previous frame on the same speed, never from the other speed's
        // flush. Sharing one boundary skipped ids between frames and made an
        // otherwise contiguous client see a gap.
        let (first_update_id, last_update_id) =
            update_range(first_seq, last_seq, previous_update_id);
        match speed {
            Speed::Ms100 => self.fast.last_update_id = Some(last_update_id),
            Speed::Ms1000 => self.slow.last_update_id = Some(last_update_id),
        }

        let (bids, asks) = {
            let mut state = self.shared.lock().expect("state lock");
            // Advance the cached snapshot boundary before publishing. A new
            // subscriber can otherwise read the old lastUpdateId while a later
            // update is already on the wire, which looks like a gap.
            state.last_update_id = state.last_update_id.max(last_update_id);
            (
                state.depth.touched(OrderSide::Buy, &bid_prices),
                state.depth.touched(OrderSide::Sell, &ask_prices),
            )
        };
        let payload = protocol::depth_update_payload(
            &self.symbol,
            first_update_id,
            last_update_id,
            &bids,
            &asks,
            ts_ms,
        );
        self.publish(&format!("depth@{}", speed.label()), payload);

        // Partial book depth: emit the current top N on the same cadence.
        for levels in [5usize, 10, 20] {
            let key = format!("{}@depth{levels}@{}", self.symbol.symbol, speed.label());
            if !self
                .registry
                .lock()
                .expect("registry lock")
                .has_subscribers(&key)
            {
                continue;
            }
            let (bids, asks) = {
                let state = self.shared.lock().expect("state lock");
                (
                    state.depth.top(OrderSide::Buy, levels),
                    state.depth.top(OrderSide::Sell, levels),
                )
            };
            let payload =
                protocol::depth_partial_payload(&self.symbol, last_update_id, &bids, &asks);
            self.publish_key(&key, payload);
        }

        match speed {
            Speed::Ms100 => self.fast.reset(),
            Speed::Ms1000 => self.slow.reset(),
        }
    }

    fn accumulate_quotes(&mut self, fills: &[matchengine_raft::market_data::TradeRecord]) {
        let mut state = self.shared.lock().expect("state lock");
        for fill in fills {
            for interval in &self.bar_intervals_ms {
                let window = (fill.ts_ms / interval) * interval;
                let entry = state
                    .bar_quote
                    .entry((*interval, window))
                    .or_insert(Fixed::ZERO);
                *entry = entry.saturating_add(fill.quote_volume);
            }
        }
        for fill in fills {
            state.record_trade(fill);
        }
        // Bound the accumulator to the recent windows of each interval.
        let newest = state.last_ts_ms;
        state
            .bar_quote
            .retain(|key, _| key.1.saturating_add(key.0 * 2) >= newest);
    }

    fn publish(&mut self, suffix: &str, payload: Vec<u8>) {
        let key = format!("{}@{}", self.symbol.symbol, suffix);
        self.publish_key(&key, payload);
    }

    fn publish_key(&mut self, key: &str, payload: Vec<u8>) {
        let published = self
            .registry
            .lock()
            .expect("registry lock")
            .publish(key, Bytes::from(payload));
        if published {
            self.stats.published.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn broadcast_resync(&mut self, reason: &str, dropped: u32) {
        let prefix = format!("{}@", self.symbol.symbol);
        let keys: Vec<String> = self
            .registry
            .lock()
            .expect("registry lock")
            .resync_keys()
            .into_iter()
            .filter(|key| key.starts_with(&prefix))
            .collect();
        self.broadcast_resync_keys(&keys, reason, dropped);
    }

    fn broadcast_depth_resync(&mut self, reason: &str, dropped: u32) {
        let prefix = format!("{}@", self.symbol.symbol);
        let keys: Vec<String> = self
            .registry
            .lock()
            .expect("registry lock")
            .depth_keys()
            .into_iter()
            .filter(|key| key.starts_with(&prefix))
            .collect();
        self.broadcast_resync_keys(&keys, reason, dropped);
    }

    fn broadcast_resync_keys(&mut self, keys: &[String], reason: &str, dropped: u32) {
        let payload = Bytes::from(protocol::resync_payload(&self.symbol, reason, dropped));
        self.stats.resyncs.fetch_add(1, Ordering::Relaxed);
        for key in keys {
            self.publish_key(key, payload.to_vec());
        }
    }
}

/// Contiguous `(U, u)` range for one speed's next depth frame.
///
/// `first_seq`/`last_seq` are the market sequences covered by the window and
/// `previous` is the boundary emitted on the same speed last time. The range
/// always starts right after that boundary so one speed's flush cannot create
/// a hole in another speed's stream.
fn update_range(first_seq: u64, last_seq: u64, previous: Option<u64>) -> (u64, u64) {
    let last_update_id = last_seq + 1;
    let first_update_id = match previous {
        Some(previous) if previous < last_update_id => previous + 1,
        _ => first_seq + 1,
    }
    .min(last_update_id);
    (first_update_id, last_update_id)
}

#[cfg(test)]
mod tests {
    use super::DepthWindow;
    use super::Feed;
    use super::Registry;
    use super::SharedState;
    use super::Stats;
    use super::update_range;
    use crate::config::SymbolSpec;
    use crate::source::SourceError;
    use matchengine_raft::market_data::BboRecord;
    use matchengine_raft::market_data::DepthSnapshotRecord;
    use matchengine_raft::market_data::LevelUpdate;
    use matchengine_raft::market_data::MarketMessage;
    use matchengine_raft::market_data::MessageBody;
    use matchengine_raft::market_data::STREAM_BBO;
    use matchengine_raft::market_data::STREAM_DEPTH_DELTA;
    use matchengine_raft::market_data::STREAM_DEPTH_SNAPSHOT;
    use matchengine_raft::market_data::flags;
    use matchengine_raft::order_book::DepthLevel;
    use matchengine_raft::order_book::Fixed;
    use matchengine_raft::order_book::OrderSide;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    fn test_feed(symbol_id: u32) -> Feed {
        Feed::new(
            SymbolSpec {
                symbol: "btcusdt".to_string(),
                symbol_id,
                base_asset: "BTC".to_string(),
                quote_asset: "USDT".to_string(),
            },
            Vec::new(),
            true,
            true,
            10,
            Duration::from_secs(30),
            Arc::new(Mutex::new(SharedState::default())),
            Arc::new(Mutex::new(Registry::default())),
            Arc::new(Stats::default()),
            None,
        )
    }

    fn snapshot_message(symbol_id: u32, epoch: u64, flags: u16, market_seq: u64) -> MarketMessage {
        MarketMessage {
            stream: STREAM_DEPTH_SNAPSHOT,
            flags,
            market_seq,
            sub_seq: 0,
            log_index: market_seq + 1,
            ordinal: 0,
            epoch,
            leader_id: 1,
            ts_ms: 1_100,
            symbol_id,
            body: MessageBody::DepthSnapshot(DepthSnapshotRecord {
                bids: Vec::new(),
                asks: Vec::new(),
            }),
        }
    }

    fn reset_snapshot(symbol_id: u32) -> MarketMessage {
        snapshot_message(symbol_id, 0, flags::RESET, 0)
    }

    fn bbo_message(epoch: u64, market_seq: u64, ts_ms: u64) -> MarketMessage {
        MarketMessage {
            stream: STREAM_BBO,
            flags: 0,
            market_seq,
            sub_seq: 0,
            log_index: market_seq + 1,
            ordinal: 0,
            epoch,
            leader_id: 1,
            ts_ms,
            symbol_id: 1,
            body: MessageBody::Bbo(BboRecord {
                last_trade: None,
                bid: Fixed::ZERO,
                bid_volume: Fixed::ZERO,
                ask: Fixed::ZERO,
                ask_volume: Fixed::ZERO,
                mid: None,
                spread: None,
            }),
        }
    }

    fn depth_message(market_seq: u64) -> MarketMessage {
        MarketMessage {
            stream: STREAM_DEPTH_DELTA,
            flags: 0,
            market_seq,
            sub_seq: 0,
            log_index: market_seq + 1,
            ordinal: 0,
            epoch: 1,
            leader_id: 1,
            ts_ms: 1_200,
            symbol_id: 0,
            body: MessageBody::DepthDelta(Vec::new()),
        }
    }

    fn level(price: &str, volume: &str) -> LevelUpdate {
        LevelUpdate {
            side: OrderSide::Buy,
            level: DepthLevel {
                price: price.parse::<Fixed>().unwrap(),
                volume: volume.parse::<Fixed>().unwrap(),
                orders: 1,
            },
        }
    }

    #[test]
    fn pre_configuration_reset_with_symbol_zero_is_ignored() {
        let mut feed = test_feed(1);
        feed.apply(reset_snapshot(0));
        assert!(
            feed.shared.lock().unwrap().semantic_error.is_none(),
            "the engine's start-up reset is not a misrouted frame"
        );
        assert_eq!(1, feed.stats.foreign_frames.load(Ordering::Relaxed));
        assert_eq!(0, feed.stats.identity_rejections.load(Ordering::Relaxed));
    }

    #[test]
    fn symbol_zero_without_the_reset_flag_still_quarantines() {
        let mut feed = test_feed(1);
        let mut message = reset_snapshot(0);
        message.flags = 0;
        feed.apply(message);
        assert!(feed.shared.lock().unwrap().semantic_error.is_some());
        assert_eq!(1, feed.stats.identity_rejections.load(Ordering::Relaxed));
    }

    #[test]
    fn empty_reset_snapshot_clears_cached_bbo() {
        let mut feed = test_feed(1);
        feed.apply(snapshot_message(1, 1, flags::RESET, 0));
        let mut quote = bbo_message(1, 2, 1_200);
        quote.body = MessageBody::Bbo(BboRecord {
            last_trade: None,
            bid: Fixed::from_units(99),
            bid_volume: Fixed::from_units(3),
            ask: Fixed::from_units(101),
            ask_volume: Fixed::from_units(2),
            mid: None,
            spread: None,
        });
        feed.apply(quote);
        assert_eq!(
            Fixed::from_units(99),
            feed.shared.lock().unwrap().bbo.as_ref().unwrap().bid
        );

        feed.apply(snapshot_message(1, 1, flags::RESET, 3));
        let state = feed.shared.lock().unwrap();
        let bbo = state.bbo.as_ref().expect("cached bbo");
        assert_eq!(Fixed::ZERO, bbo.bid);
        assert_eq!(Fixed::ZERO, bbo.bid_volume);
        assert_eq!(Fixed::ZERO, bbo.ask);
        assert_eq!(Fixed::ZERO, bbo.ask_volume);
        assert_eq!(None, bbo.mid);
        assert_eq!(None, bbo.spread);
    }

    #[test]
    fn startup_holds_frames_until_a_snapshot() {
        let mut feed = test_feed(1);
        feed.apply(bbo_message(1, 1, 1_200));
        {
            let state = feed.shared.lock().unwrap();
            assert!(state.bbo.is_none(), "no market data before readiness");
            assert_eq!(0, state.last_ts_ms);
            assert!(!state.ready());
        }

        feed.apply(snapshot_message(1, 1, flags::RESET, 0));
        {
            let state = feed.shared.lock().unwrap();
            assert!(state.ready(), "reset snapshot opens the gate");
            assert!(state.source_generation > 1);
        }

        feed.apply(bbo_message(1, 2, 1_200));
        let state = feed.shared.lock().unwrap();
        assert!(
            state.bbo.is_some(),
            "pending frame is publishable after the snapshot"
        );
        assert_eq!(1_200, state.last_ts_ms);
    }

    #[test]
    fn reconnect_holds_frames_until_a_new_snapshot() {
        let mut feed = test_feed(1);
        feed.apply(snapshot_message(1, 1, flags::RESET, 0));
        feed.apply(bbo_message(1, 1, 1_100));
        assert!(feed.shared.lock().unwrap().ready());

        let error = SourceError::reconnect("test", "transport restarted")
            .with_symbol_id(1)
            .into_io_error();
        feed.handle_source_error(&error);
        {
            let state = feed.shared.lock().unwrap();
            assert!(!state.source_ready);
            assert!(!state.ready());
            assert!(state.source_generation > 2);
        }

        feed.apply(bbo_message(1, 2, 1_300));
        assert_eq!(
            1_100,
            feed.shared.lock().unwrap().last_ts_ms,
            "a frame after reconnect must not publish before the snapshot"
        );

        feed.apply(snapshot_message(1, 1, 0, 3));
        assert!(feed.shared.lock().unwrap().source_ready);
        feed.apply(bbo_message(1, 4, 1_400));
        let state = feed.shared.lock().unwrap();
        assert_eq!(1_400, state.last_ts_ms);
        assert_eq!(1, state.epoch);
    }

    #[test]
    fn watchdog_stall_gates_frames_and_trips_once() {
        let mut feed = test_feed(1);
        feed.apply(snapshot_message(1, 1, flags::RESET, 0));
        feed.apply(bbo_message(1, 1, 1_100));
        let error = SourceError::stalled("aeron", "no frames within the watchdog window")
            .with_symbol_id(1)
            .into_io_error();
        feed.handle_source_error(&error);
        {
            let state = feed.shared.lock().unwrap();
            assert!(!state.source_ready);
            assert!(!state.ready());
        }
        assert_eq!(
            1,
            feed.stats
                .source_watchdog_trips
                .load(std::sync::atomic::Ordering::Relaxed)
        );

        feed.apply(bbo_message(1, 2, 1_300));
        assert_eq!(
            1_100,
            feed.shared.lock().unwrap().last_ts_ms,
            "a stalled generation must not publish"
        );
        feed.apply(snapshot_message(1, 1, 0, 3));
        assert!(feed.shared.lock().unwrap().ready());
    }

    #[test]
    fn reset_epoch_drops_old_generation_frames() {
        let mut feed = test_feed(1);
        feed.apply(snapshot_message(1, 1, flags::RESET, 0));
        feed.apply(bbo_message(1, 1, 1_100));
        assert_eq!(1_100, feed.shared.lock().unwrap().last_ts_ms);

        // A lower sequence is valid after an engine reset; the RESET snapshot
        // must clear the old sequence boundary before accepting it.
        feed.apply(snapshot_message(1, 2, flags::RESET, 0));
        {
            let state = feed.shared.lock().unwrap();
            assert_eq!(2, state.epoch);
            assert!(state.source_ready);
            assert_eq!(1_100, state.last_ts_ms);
        }

        feed.apply(bbo_message(1, 5, 1_500));
        assert_eq!(
            1_100,
            feed.shared.lock().unwrap().last_ts_ms,
            "old-epoch frames are discarded"
        );
        assert_eq!(
            1,
            feed.stats
                .source_stale_frames
                .load(std::sync::atomic::Ordering::Relaxed)
        );

        feed.apply(bbo_message(2, 1, 1_600));
        let state = feed.shared.lock().unwrap();
        assert_eq!(2, state.epoch);
        assert_eq!(1_600, state.last_ts_ms);
    }

    #[test]
    fn empty_depth_updates_keep_the_range_without_a_frame() {
        let mut window = DepthWindow::default();
        window.add(&depth_message(3), &[]);
        assert!(!window.changed, "a no-op is not a frame");
        assert_eq!(Some(3), window.first_seq);
        assert_eq!(Some(3), window.last_seq);
        assert_eq!(0, window.ts_ms, "no-op timestamps do not win");

        window.add(&depth_message(4), &[level("1.084", "3")]);
        assert!(window.changed);
        assert_eq!(Some(3), window.first_seq);
        assert_eq!(Some(4), window.last_seq);
        assert_eq!(1_200, window.ts_ms);
    }

    #[test]
    fn history_drops_are_attributed_per_symbol() {
        let stats = Stats::default();
        stats.note_history_drop("eurusd");
        stats.note_history_drop("eurusd");
        stats.note_history_drop("btcusd");
        assert_eq!(
            stats
                .history_dropped_events
                .load(std::sync::atomic::Ordering::Relaxed),
            3
        );
        assert_eq!(stats.history_dropped_for("eurusd"), 2);
        assert_eq!(stats.history_dropped_for("btcusd"), 1);
        assert_eq!(stats.history_dropped_for("ethusd"), 0);
    }

    #[test]
    fn registry_enforces_one_global_receiver_budget() {
        let mut registry = Registry::default();
        let first = registry.try_subscribe("eurusd@trade", 4, 2).unwrap();
        let second = registry.try_subscribe("eurusd@bookTicker", 4, 2).unwrap();
        assert_eq!(2, registry.receivers());
        assert!(registry.try_subscribe("eurusd@depth@100ms", 4, 2).is_none());

        drop(first);
        registry.release("eurusd@trade");
        assert_eq!(1, registry.receivers());
        assert!(registry.try_subscribe("eurusd@depth@100ms", 4, 2).is_some());
        assert_eq!(2, registry.receivers());
        drop(second);
    }

    #[test]
    fn update_range_continues_from_the_same_speed_boundary() {
        // First frame after a snapshot anchored at 10.
        assert_eq!((11, 12), update_range(10, 11, Some(10)));
        // The next frame starts where the previous one ended, even when the
        // window also covers sequences another (slower) speed already emitted.
        assert_eq!((13, 15), update_range(12, 14, Some(12)));
    }

    #[test]
    fn update_range_skips_ids_already_emitted_by_this_speed() {
        // A flush after the peer speed advanced the shared state must not
        // reopen ids this speed already published.
        assert_eq!((15, 17), update_range(10, 16, Some(14)));
    }

    #[test]
    fn update_range_without_a_previous_boundary_starts_at_the_window() {
        assert_eq!((41, 43), update_range(40, 42, None));
    }

    #[test]
    fn dropped_watermarks_do_not_count_as_lost_trades_or_input_gaps() {
        use matchengine_raft::market_data::STREAM_STATUS;
        use matchengine_raft::market_data::StatusRecord;
        let mut feed = test_feed(0);
        {
            let mut shared = feed.shared.lock().unwrap();
            shared.source_ready = true;
            shared.snapshot_seen = true;
            shared.epoch = 1;
        }
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        feed.history_tx = Some(tx);
        let message = |seq, ts_ms| MarketMessage {
            stream: STREAM_STATUS,
            flags: 0,
            market_seq: seq,
            sub_seq: 0,
            log_index: seq,
            ordinal: 0,
            epoch: 1,
            leader_id: 1,
            ts_ms,
            symbol_id: 0,
            body: MessageBody::Status(StatusRecord {
                last_log_index: seq,
                last_ordinal: 0,
                last_market_seq: seq,
                last_sub_seq: 0,
                applied_index: seq,
                book_sequence: seq,
                pending_stops: 0,
            }),
        };
        feed.apply(message(1, 1_000));
        feed.apply(message(2, 1_001));
        assert_eq!(
            feed.stats
                .history_watermark_drops
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        assert_eq!(
            feed.stats
                .history_dropped_events
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        assert_eq!(feed.stats.history_dropped_for("btcusdt"), 0);
    }
}
