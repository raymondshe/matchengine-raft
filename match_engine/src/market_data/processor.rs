//! Shadow book, OHLC bars and the deterministic market-data processor.

use super::*;
use matchengine_service::Hop;

// ---------------------------------------------------------------------------
// Shadow book
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct LevelState {
    price: Fixed,
    volume: Fixed,
    orders: u32,
}

/// Visible book per instrument, fed by the depth journal.
#[derive(Debug, Default)]
struct ShadowBook {
    bids: BTreeMap<Fixed, LevelState>,
    asks: BTreeMap<Fixed, LevelState>,
    last_trade: Option<Fixed>,
}

impl ShadowBook {
    fn apply(&mut self, change: DepthChange) {
        let map = match change.side {
            OrderSide::Buy => &mut self.bids,
            OrderSide::Sell => &mut self.asks,
        };
        let key = change.price;
        let level = map.entry(key).or_insert(LevelState {
            price: change.price,
            volume: Fixed::ZERO,
            orders: 0,
        });
        level.volume += change.delta_volume;
        let orders = i64::from(level.orders) + i64::from(change.delta_orders);
        level.orders = orders.max(0) as u32;
        if level.volume <= Fixed::ZERO && level.orders == 0 {
            map.remove(&key);
        }
    }

    fn reset(&mut self, bids: &[DepthLevel], asks: &[DepthLevel], last_trade: Option<Fixed>) {
        self.bids = bids
            .iter()
            .map(|level| {
                (
                    level.price,
                    LevelState {
                        price: level.price,
                        volume: level.volume,
                        orders: level.orders,
                    },
                )
            })
            .collect();
        self.asks = asks
            .iter()
            .map(|level| {
                (
                    level.price,
                    LevelState {
                        price: level.price,
                        volume: level.volume,
                        orders: level.orders,
                    },
                )
            })
            .collect();
        self.last_trade = last_trade;
    }

    fn best_bid(&self) -> Option<LevelState> {
        self.bids.values().next_back().copied()
    }

    fn best_ask(&self) -> Option<LevelState> {
        self.asks.values().next().copied()
    }

    fn level(&self, side: OrderSide, price: Fixed) -> Option<LevelState> {
        match side {
            OrderSide::Buy => self.bids.get(&price).copied(),
            OrderSide::Sell => self.asks.get(&price).copied(),
        }
    }

    fn depth(&self, side: OrderSide, levels: usize) -> Vec<DepthLevel> {
        let iter: Box<dyn Iterator<Item = &LevelState>> = match side {
            OrderSide::Buy => Box::new(self.bids.values().rev()),
            OrderSide::Sell => Box::new(self.asks.values()),
        };
        iter.take(levels)
            .map(|level| DepthLevel {
                price: level.price,
                volume: level.volume,
                orders: level.orders,
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Bars
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct BarAgg {
    interval_ms: u64,
    window_start_ms: u64,
    last_ts_ms: u64,
    open: Fixed,
    high: Fixed,
    low: Fixed,
    close: Fixed,
    volume: Fixed,
    trade_count: u32,
    last_live_ms: u64,
}

impl BarAgg {
    fn new(interval_ms: u64, window_start_ms: u64, ts_ms: u64, first_price: Fixed) -> Self {
        Self {
            interval_ms,
            window_start_ms,
            last_ts_ms: ts_ms,
            open: first_price,
            high: first_price,
            low: first_price,
            close: first_price,
            volume: Fixed::ZERO,
            trade_count: 0,
            // Zero, not `ts_ms`: the first fill of a window must publish a
            // live bar immediately. Seeding with the trade time made the
            // 1 Hz gate suppress that first emit, so a window with a single
            // fill stayed invisible until a later fill closed it.
            last_live_ms: 0,
        }
    }

    fn update(&mut self, ts_ms: u64, price: Fixed, volume: Fixed) {
        self.high = self.high.max(price);
        self.low = self.low.min(price);
        self.close = price;
        self.volume += volume;
        self.trade_count += 1;
        self.last_ts_ms = ts_ms;
    }

    fn record(&self, bar_seq: u64) -> BarRecord {
        BarRecord {
            interval_ms: self.interval_ms,
            window_start_ms: self.window_start_ms,
            last_ts_ms: self.last_ts_ms,
            open: self.open,
            high: self.high,
            low: self.low,
            close: self.close,
            volume: self.volume,
            trade_count: self.trade_count,
            bar_seq,
        }
    }
}

// ---------------------------------------------------------------------------
// Processor
// ---------------------------------------------------------------------------

pub(super) struct MarketDataProcessor {
    config: MarketDataConfig,
    sink: Box<dyn MarketDataSink>,
    stats: Arc<MarketDataStats>,
    leader: Arc<AtomicBool>,
    epoch: Arc<AtomicU64>,
    leader_id: Arc<AtomicU64>,
    resetting: Arc<AtomicBool>,
    pending: Arc<Mutex<Option<SnapshotFrame>>>,
    shadow: BTreeMap<u32, ShadowBook>,
    bars: BTreeMap<(u32, u64), BarAgg>,
    bar_seq: BTreeMap<(u32, u64), u64>,
    active_market_seq: Option<u64>,
    book_sequence: u64,
    pending_stops: u32,
    dropped: Arc<AtomicU64>,
    dropped_seen: u64,
    gap_pending: Arc<AtomicBool>,
    last_position: (u64, u32),
    /// Frames applied after a takeover snapshot was captured but before it was
    /// installed; they are replayed once the snapshot is the active boundary.
    pre_snapshot: Vec<TapFrame>,
    /// Last local clock read for the idle heartbeat; diagnostic only.
    last_activity: std::time::Instant,
    /// Symbol of the last snapshot/frame, used to label heartbeat messages.
    last_symbol: Option<u32>,
    /// Optional per-hop latency histograms for process/publish attribution.
    latency: Option<Arc<LatencyMetrics>>,
}

impl MarketDataProcessor {
    // One argument per shared handle keeps ownership obvious at the single
    // construction site; this is not a hot-path call.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        config: MarketDataConfig,
        sink: Box<dyn MarketDataSink>,
        stats: Arc<MarketDataStats>,
        leader: Arc<AtomicBool>,
        epoch: Arc<AtomicU64>,
        leader_id: Arc<AtomicU64>,
        resetting: Arc<AtomicBool>,
        pending: Arc<Mutex<Option<SnapshotFrame>>>,
        dropped: Arc<AtomicU64>,
        gap_pending: Arc<AtomicBool>,
        latency: Option<Arc<LatencyMetrics>>,
    ) -> Self {
        Self {
            config,
            sink,
            stats,
            leader,
            epoch,
            leader_id,
            resetting,
            pending,
            shadow: BTreeMap::new(),
            bars: BTreeMap::new(),
            bar_seq: BTreeMap::new(),
            active_market_seq: None,
            book_sequence: 0,
            pending_stops: 0,
            dropped,
            dropped_seen: 0,
            gap_pending,
            last_position: (0, 0),
            pre_snapshot: Vec::new(),
            last_activity: std::time::Instant::now(),
            last_symbol: None,
            latency,
        }
    }

    /// Runs the processor loop until `stop` is set.
    pub(super) async fn run(
        &mut self,
        mut receiver: Receiver<Ingest>,
        mut stop: watch::Receiver<bool>,
        wake: Arc<Notify>,
    ) {
        let mut heartbeat = (self.config.heartbeat_ms > 0).then(|| {
            let period = std::time::Duration::from_millis(self.config.heartbeat_ms);
            let mut interval =
                tokio::time::interval_at(tokio::time::Instant::now() + period, period);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            interval
        });
        loop {
            if *stop.borrow() {
                break;
            }
            if let Some(snapshot) = self.take_pending() {
                self.apply_snapshot(snapshot);
            }
            // Followers in a leader-only feed never publish an idle heartbeat.
            // Leaving the interval unarmed until this node can publish avoids a
            // per-process timer wake every second on every replica.
            let heartbeat_enabled =
                heartbeat.is_some() && self.last_symbol.is_some() && self.publishing();
            tokio::select! {
                message = receiver.recv() => match message {
                    Some(Ingest::Frame(frame)) => {
                        self.stats.queued_frames.fetch_sub(1, Ordering::Relaxed);
                        self.ingest(frame);
                    }
                    None => break,
                },
                _ = async {
                    match heartbeat.as_mut() {
                        Some(interval) if heartbeat_enabled => {
                            interval.tick().await;
                        }
                        _ => std::future::pending::<()>().await,
                    }
                } => self.emit_idle_heartbeat(),
                _ = wake.notified() => {}
                changed = stop.changed() => {
                    if changed.is_err() || *stop.borrow() {
                        break;
                    }
                }
            }
        }
    }

    fn take_pending(&self) -> Option<SnapshotFrame> {
        self.pending
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
    }

    fn publishing(&self) -> bool {
        let gate_open = !self.config.leader_only || self.leader.load(Ordering::Relaxed);
        gate_open && !self.resetting.load(Ordering::Relaxed)
    }

    /// Publishes a diagnostic `STATUS` when no frame was applied for one
    /// heartbeat period. Node-local: the reserved `sub_seq` keeps it out of the
    /// deterministic key space.
    pub(super) fn emit_idle_heartbeat(&mut self) {
        if !self.publishing() {
            return;
        }
        let Some(symbol) = self.last_symbol else {
            return;
        };
        let period = std::time::Duration::from_millis(self.config.heartbeat_ms);
        if period.is_zero() || self.last_activity.elapsed() < period {
            return;
        }
        self.last_activity = std::time::Instant::now();

        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as u64)
            .unwrap_or_default();
        let last_log_index = self.stats.last_log_index.load(Ordering::Relaxed);
        let last_market_seq = self.stats.last_market_seq.load(Ordering::Relaxed);
        let last_ordinal = self.last_position.1;
        self.emit(
            STREAM_STATUS,
            0,
            last_market_seq,
            HEARTBEAT_SUB_SEQ,
            last_log_index,
            last_ordinal,
            now_ms,
            symbol,
            MessageBody::Status(StatusRecord {
                last_log_index,
                last_ordinal,
                last_market_seq,
                last_sub_seq: 0,
                applied_index: last_log_index,
                book_sequence: self.book_sequence,
                pending_stops: self.pending_stops,
            }),
        );
        self.stats.status.fetch_add(1, Ordering::Relaxed);
        self.stats.heartbeats.fetch_add(1, Ordering::Relaxed);
    }

    /// Installs a reset point: new shadow, cleared bars, new active sequence.
    pub(super) fn apply_snapshot(&mut self, snapshot: SnapshotFrame) {
        self.stats.snapshots.fetch_add(1, Ordering::Relaxed);
        let symbol = snapshot.symbol_id;
        self.last_symbol = Some(symbol);
        self.last_activity = std::time::Instant::now();
        self.shadow.entry(symbol).or_default().reset(
            &snapshot.bids,
            &snapshot.asks,
            snapshot.last_trade,
        );
        self.bars.clear();
        self.bar_seq.clear();
        self.active_market_seq = Some(snapshot.market_seq);
        self.book_sequence = snapshot.book_sequence;
        self.pending_stops = snapshot.pending_stops;
        self.stats
            .last_market_seq
            .store(snapshot.market_seq, Ordering::Relaxed);
        self.stats
            .last_log_index
            .store(snapshot.log_index, Ordering::Relaxed);
        self.stats
            .last_ts_ms
            .store(snapshot.ts_ms, Ordering::Relaxed);
        self.dropped_seen = self.dropped.load(Ordering::Relaxed);
        self.last_position = (snapshot.log_index, 0);
        self.resetting.store(false, Ordering::Relaxed);
        self.stats
            .publishing
            .store(self.publishing(), Ordering::Relaxed);

        let body = DepthSnapshotRecord {
            bids: self.shadow.get(&symbol).map_or_else(Vec::new, |book| {
                book.depth(OrderSide::Buy, self.config.depth_levels)
            }),
            asks: self.shadow.get(&symbol).map_or_else(Vec::new, |book| {
                book.depth(OrderSide::Sell, self.config.depth_levels)
            }),
        };
        self.emit(
            STREAM_DEPTH_SNAPSHOT,
            flags::SNAPSHOT | flags::RESET,
            snapshot.market_seq,
            0,
            snapshot.log_index,
            0,
            snapshot.ts_ms,
            symbol,
            MessageBody::DepthSnapshot(body),
        );
        self.stats.depth_snapshots.fetch_add(1, Ordering::Relaxed);
        self.emit_bbo(
            symbol,
            snapshot.market_seq,
            snapshot.log_index,
            0,
            snapshot.ts_ms,
            SNAPSHOT_BBO_SUB_SEQ,
        );

        // Replay frames applied between the capture and the snapshot install.
        // Anything below the boundary is already in the snapshot.
        let buffered = std::mem::take(&mut self.pre_snapshot);
        for frame in buffered {
            self.ingest(frame);
        }
    }

    // `is_multiple_of` would raise the crate's MSRV above 1.85.
    #[allow(clippy::manual_is_multiple_of)]
    pub(super) fn ingest(&mut self, frame: TapFrame) {
        let started = self.latency.as_ref().map(|_| std::time::Instant::now());
        self.ingest_inner(frame);
        if let (Some(latency), Some(started)) = (&self.latency, started) {
            latency.record(Hop::MarketDataProcess, started.elapsed());
        }
    }

    // `is_multiple_of` would raise the crate's MSRV above 1.85.
    #[allow(clippy::manual_is_multiple_of)]
    fn ingest_inner(&mut self, frame: TapFrame) {
        self.last_activity = std::time::Instant::now();
        self.last_symbol = Some(frame.symbol_id);
        // A takeover snapshot was captured at an earlier log position; frames
        // applied after the capture but before the snapshot is installed carry
        // a sequence at or above its boundary and must not be lost.
        if self.resetting.load(Ordering::Relaxed) {
            if self.pre_snapshot.len() < 4_096 {
                self.pre_snapshot.push(frame);
            } else {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                self.gap_pending.store(true, Ordering::Relaxed);
                self.stats.dropped_frames.fetch_add(1, Ordering::Relaxed);
            }
            return;
        }
        self.stats.frames.fetch_add(1, Ordering::Relaxed);
        self.stats
            .last_market_seq
            .store(frame.market_seq, Ordering::Relaxed);
        self.stats
            .last_log_index
            .store(frame.log_index, Ordering::Relaxed);
        self.stats.last_ts_ms.store(frame.ts_ms, Ordering::Relaxed);
        let publishing = self.publishing();
        self.stats.publishing.store(publishing, Ordering::Relaxed);
        if !publishing {
            return;
        }
        if self
            .active_market_seq
            .is_some_and(|active| frame.market_seq < active)
        {
            return;
        }

        if self.gap_pending.swap(false, Ordering::Relaxed) {
            let dropped = self.dropped.load(Ordering::Relaxed);
            let delta = dropped.saturating_sub(self.dropped_seen);
            self.dropped_seen = dropped;
            self.emit(
                STREAM_STATUS,
                flags::GAP,
                frame.market_seq,
                GAP_SUB_SEQ,
                frame.log_index,
                0,
                frame.ts_ms,
                frame.symbol_id,
                MessageBody::Gap(GapRecord {
                    last_good_log_index: self.last_position.0,
                    last_good_ordinal: self.last_position.1,
                    dropped: delta.min(u64::from(u32::MAX)) as u32,
                }),
            );
            self.stats.gaps.fetch_add(1, Ordering::Relaxed);
        }

        let symbol = frame.symbol_id;
        let ordinal = frame
            .events
            .last()
            .map_or(0, |event| event.event_id.ordinal);

        // Visible depth: apply the journal, then publish post-batch totals.
        let mut touched: BTreeSet<(u8, Fixed)> = BTreeSet::new();
        for change in &frame.depth {
            let side = match change.side {
                OrderSide::Buy => 0u8,
                OrderSide::Sell => 1u8,
            };
            self.shadow.entry(symbol).or_default().apply(*change);
            touched.insert((side, change.price));
        }

        // Fills: all of them go into one TRADE message (no chunking).
        let mut trades = Vec::new();
        for event in &frame.events {
            if event.kind != MatchEventKind::Fill {
                continue;
            }
            let Some(maker_sequence) = event.counterparty_sequence else {
                continue;
            };
            self.shadow.entry(symbol).or_default().last_trade = Some(event.price);
            trades.push(TradeRecord {
                log_index: event.event_id.log_index,
                ordinal: event.event_id.ordinal,
                ts_ms: frame.ts_ms,
                price: event.price,
                volume: event.volume,
                quote_volume: event.quote_volume,
                taker_side: event.side,
                taker_sequence: event.order_sequence,
                maker_sequence,
                taker_fee: event.taker_fee,
                taker_fee_asset: event.taker_fee_asset,
                maker_fee: event.maker_fee,
                maker_fee_asset: event.maker_fee_asset,
                error: event.error,
            });
        }

        // Every frame publishes exactly one depth message, even when the
        // entry changed no visible level (a rejection, a parked stop or an
        // amendment that only changed hidden state). Consumers use the frame
        // for per-entry `(U, u)` contiguity; an empty update list means the
        // book is unchanged, not that the sequence was skipped.
        let mut updates = Vec::new();
        if let Some(book) = self.shadow.get(&symbol) {
            for (side, price) in &touched {
                let side = if *side == 0 {
                    OrderSide::Buy
                } else {
                    OrderSide::Sell
                };
                // A level disappears from the shadow book when its last
                // order is filled or cancelled. Consumers apply absolute
                // levels, so publish the removal explicitly instead of
                // dropping the update: otherwise their books keep the
                // stale level forever.
                let level = book.level(side, *price).unwrap_or(LevelState {
                    price: *price,
                    volume: Fixed::ZERO,
                    orders: 0,
                });
                updates.push(LevelUpdate {
                    side,
                    level: DepthLevel {
                        price: level.price,
                        volume: level.volume,
                        orders: level.orders,
                    },
                });
            }
        }
        self.emit(
            STREAM_DEPTH_DELTA,
            flags::END_OF_BATCH,
            frame.market_seq,
            0,
            frame.log_index,
            ordinal,
            frame.ts_ms,
            symbol,
            MessageBody::DepthDelta(updates),
        );
        self.stats.depth_deltas.fetch_add(1, Ordering::Relaxed);

        if !touched.is_empty() || !trades.is_empty() {
            self.emit_bbo(
                symbol,
                frame.market_seq,
                frame.log_index,
                ordinal,
                frame.ts_ms,
                0,
            );
        }

        if !trades.is_empty() {
            self.stats
                .trades
                .fetch_add(trades.len() as u64, Ordering::Relaxed);
            self.emit(
                STREAM_TRADE,
                flags::END_OF_BATCH,
                frame.market_seq,
                0,
                frame.log_index,
                ordinal,
                frame.ts_ms,
                symbol,
                MessageBody::Trade(trades),
            );
            self.stats.trade_messages.fetch_add(1, Ordering::Relaxed);
        }

        if !frame.events.is_empty() {
            let mut records: Vec<LifecycleRecord> = frame
                .events
                .iter()
                .map(|event| LifecycleRecord {
                    log_index: event.event_id.log_index,
                    ordinal: event.event_id.ordinal,
                    ts_ms: frame.ts_ms,
                    kind: event.kind,
                    order_sequence: event.order_sequence,
                    side: event.side,
                    counterparty_sequence: event.counterparty_sequence,
                    price: event.price,
                    volume: event.volume,
                    quote_volume: event.quote_volume,
                    volume_unit: event.volume_unit,
                    taker_fee: event.taker_fee,
                    taker_fee_asset: event.taker_fee_asset,
                    maker_fee: event.maker_fee,
                    maker_fee_asset: event.maker_fee_asset,
                    error: event.error,
                    reason: event.reason,
                })
                .collect();
            let max = self.config.lifecycle_batch_max.max(1);
            if records.len() > max {
                let overflow = records.len() - max;
                let mut shed = 0usize;
                records.retain(|record| {
                    if shed < overflow && record.kind == MatchEventKind::Rested {
                        shed += 1;
                        false
                    } else {
                        true
                    }
                });
                self.stats
                    .lifecycle_shed
                    .fetch_add(shed as u64, Ordering::Relaxed);
            }
            self.emit(
                STREAM_LIFECYCLE,
                flags::END_OF_BATCH,
                frame.market_seq,
                0,
                frame.log_index,
                ordinal,
                frame.ts_ms,
                symbol,
                MessageBody::Lifecycle(records),
            );
            self.stats
                .lifecycle_messages
                .fetch_add(1, Ordering::Relaxed);
        }

        self.update_bars(
            symbol,
            frame.market_seq,
            frame.log_index,
            ordinal,
            frame.ts_ms,
            &frame.events,
        );

        if self.config.status_every > 0 && frame.market_seq % self.config.status_every == 0 {
            self.emit(
                STREAM_STATUS,
                0,
                frame.market_seq,
                0,
                frame.log_index,
                ordinal,
                frame.ts_ms,
                symbol,
                MessageBody::Status(StatusRecord {
                    last_market_seq: frame.market_seq,
                    last_sub_seq: 0,
                    last_log_index: frame.log_index,
                    last_ordinal: ordinal,
                    applied_index: self.stats.last_log_index.load(Ordering::Relaxed),
                    book_sequence: self.book_sequence,
                    pending_stops: self.pending_stops,
                }),
            );
            self.stats.status.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn emit_bbo(
        &mut self,
        symbol: u32,
        market_seq: u64,
        log_index: u64,
        ordinal: u32,
        ts_ms: u64,
        sub_seq: u16,
    ) {
        let Some(book) = self.shadow.get(&symbol) else {
            return;
        };
        let bid = book.best_bid();
        let ask = book.best_ask();
        // Emit even when both sides are empty. Consumers keep the latest BBO
        // as their cached top of book, so a cancel/fill that clears the book
        // must publish zero bid/ask to clear that cache instead of leaving the
        // last resting quote visible forever.
        let (bid_price, bid_volume) = bid.map_or((Fixed::ZERO, Fixed::ZERO), |level| {
            (level.price, level.volume)
        });
        let (ask_price, ask_volume) = ask.map_or((Fixed::ZERO, Fixed::ZERO), |level| {
            (level.price, level.volume)
        });
        let mid = if bid.is_some() && ask.is_some() {
            bid_price.midpoint(ask_price)
        } else {
            None
        };
        let spread = if bid.is_some() && ask.is_some() {
            Some(ask_price - bid_price)
        } else {
            None
        };
        self.emit(
            STREAM_BBO,
            flags::END_OF_BATCH,
            market_seq,
            sub_seq,
            log_index,
            ordinal,
            ts_ms,
            symbol,
            MessageBody::Bbo(BboRecord {
                last_trade: book.last_trade,
                bid: bid_price,
                bid_volume,
                ask: ask_price,
                ask_volume,
                mid,
                spread,
            }),
        );
        self.stats.bbo.fetch_add(1, Ordering::Relaxed);
    }

    fn update_bars(
        &mut self,
        symbol: u32,
        market_seq: u64,
        log_index: u64,
        ordinal: u32,
        ts_ms: u64,
        events: &[MatchEvent],
    ) {
        let fills: Vec<(Fixed, Fixed)> = events
            .iter()
            .filter(|event| event.kind == MatchEventKind::Fill)
            .map(|event| (event.price, event.volume))
            .collect();
        if fills.is_empty() {
            return;
        }

        let mut outgoing: Vec<(BarAgg, bool)> = Vec::new();
        let intervals = self.config.bar_intervals_ms.clone();
        for interval in &intervals {
            let interval = *interval;
            // A zero interval has no defined window and would panic the modulo below.
            // The binary rejects it at startup; skip it for library callers too.
            if interval == 0 {
                continue;
            }
            let key = (symbol, interval);
            let window = ts_ms - (ts_ms % interval);

            match self.bars.get_mut(&key) {
                Some(bar) if bar.window_start_ms == window => {
                    for (price, volume) in &fills {
                        bar.update(ts_ms, *price, *volume);
                    }
                }
                Some(bar) => {
                    let old =
                        std::mem::replace(bar, BarAgg::new(interval, window, ts_ms, fills[0].0));
                    for (price, volume) in &fills {
                        bar.update(ts_ms, *price, *volume);
                    }
                    if old.trade_count > 0 {
                        outgoing.push((old, true));
                    }
                }
                None => {
                    let mut bar = BarAgg::new(interval, window, ts_ms, fills[0].0);
                    for (price, volume) in &fills {
                        bar.update(ts_ms, *price, *volume);
                    }
                    self.bars.insert(key, bar);
                }
            }
        }

        for interval in &intervals {
            let key = (symbol, *interval);
            if let Some(bar) = self.bars.get_mut(&key)
                && bar.last_ts_ms > bar.last_live_ms
                && bar.last_ts_ms.saturating_sub(bar.last_live_ms) >= 1_000
            {
                bar.last_live_ms = bar.last_ts_ms;
                outgoing.push((bar.clone(), false));
            }
        }

        for (sub_seq, (bar, closed)) in outgoing.into_iter().enumerate() {
            let seq = {
                let entry = self.bar_seq.entry((symbol, bar.interval_ms)).or_insert(0);
                *entry += 1;
                *entry
            };
            let ts = if closed {
                bar.window_start_ms + bar.interval_ms
            } else {
                bar.last_ts_ms
            };
            self.emit(
                STREAM_BAR,
                if closed {
                    flags::BAR_CLOSE
                } else {
                    flags::PARTIAL_BAR
                },
                market_seq,
                sub_seq.min(usize::from(u16::MAX)) as u16,
                log_index,
                ordinal,
                ts,
                symbol,
                MessageBody::Bar(bar.record(seq)),
            );
            self.stats.bars.fetch_add(1, Ordering::Relaxed);
        }
    }

    // One argument per wire-header field keeps every call site explicit.
    #[allow(clippy::too_many_arguments)]
    fn emit(
        &mut self,
        stream: u16,
        message_flags: u16,
        market_seq: u64,
        sub_seq: u16,
        log_index: u64,
        ordinal: u32,
        ts_ms: u64,
        symbol_id: u32,
        body: MessageBody,
    ) {
        let message = MarketMessage {
            stream,
            flags: message_flags,
            market_seq,
            sub_seq,
            log_index,
            ordinal,
            epoch: self.epoch.load(Ordering::Relaxed),
            leader_id: self.leader_id.load(Ordering::Relaxed),
            ts_ms,
            symbol_id,
            body,
        };
        let publish_started = self.latency.as_ref().map(|_| std::time::Instant::now());
        if let Err(error) = self.sink.publish(&message) {
            tracing::warn!(sink = self.sink.name(), %error, "market-data sink failed");
        }
        if let (Some(latency), Some(started)) = (&self.latency, publish_started) {
            latency.record(Hop::MarketDataPublish, started.elapsed());
        }
        self.last_position = (log_index, ordinal);
    }
}
