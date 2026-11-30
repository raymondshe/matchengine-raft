//! The single historical writer task and the REST query handle.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::io;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

use bytes::Bytes;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Duration;
use tokio::time::MissedTickBehavior;

use matchengine_raft::market_data::BarRecord;

use crate::config::HistoryConfig;
use crate::config::SymbolSpec;
use crate::feed::Registry;
use crate::feed::SharedState;
use crate::feed::Stats;
use crate::protocol;

use super::BarRow;
use super::FIVE_MIN_MS;
use super::HistoryEvent;
use super::HistoryTrade;
use super::MIN_MS;
use super::MIN_US;
use super::SEC_MS;
use super::SEC_US;
use super::builder::Builder;
use super::lease::LeaseConfig;
use super::lease::LeaseManager;
use super::query;
use super::rest;
use super::rest::RestTail;
use super::rest::RestTailConfig;
use super::spool::SpoolCommand;
use super::spool::TradeSpool;
use super::state;
use super::tdengine::HistoryStore;

const INTERVALS: [u64; 3] = [SEC_MS, MIN_MS, FIVE_MIN_MS];
const FIVE_MIN_US: u64 = 5 * MIN_US;
const MAX_PENDING_ROWS: usize = 10_000;

type Cursor = (u64, u32);
type PendingKey = (String, u64);
type PendingRows = BTreeMap<u64, BarRow>;

pub struct HistoryRuntime {
    pub tx: mpsc::Sender<HistoryEvent>,
    pub store: Arc<HistoryStore>,
    handle: JoinHandle<()>,
    spool: JoinHandle<()>,
    lease: Option<LeaseManager>,
    rest: Option<JoinHandle<()>>,
    rest_stop: Option<watch::Sender<bool>>,
}

impl HistoryRuntime {
    pub async fn shutdown(self) {
        // Dropping the sender closes the event channel; the task flushes its
        // pending rows before it exits. The Lease is released only afterwards,
        // so the final state cursor is still published by the owner.
        drop(self.tx);
        let _ = self.handle.await;
        // Dropping the writer drops its spool sender; the blocking actor then
        // flushes and exits. Join it before releasing the Lease.
        let _ = self.spool.await;
        if let Some(stop) = self.rest_stop {
            let _ = stop.send(true);
        }
        if let Some(rest) = self.rest {
            let _ = rest.await;
        }
        if let Some(lease) = self.lease {
            lease.shutdown().await;
        }
    }
}

/// Connects, verifies the schema, replays this pod's spool from the durable
/// cursor, then starts the live writer task.
pub async fn start(
    config: HistoryConfig,
    symbols: &[SymbolSpec],
    shared: HashMap<String, Arc<Mutex<SharedState>>>,
    registry: Arc<Mutex<Registry>>,
    stats: Arc<Stats>,
    mut stop: watch::Receiver<bool>,
) -> io::Result<HistoryRuntime> {
    let store = Arc::new(HistoryStore::new(&config)?);
    store.ping().await?;
    store.ensure_schema(&config, symbols).await?;

    let writer_identity = if config.lease_identity.is_empty() {
        std::env::var("POD_NAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| format!("pid-{}", std::process::id()))
    } else {
        config.lease_identity.clone()
    };
    let spool = TradeSpool::open(&config.spool_dir, config.spool_days, &writer_identity)?;
    let (tx, mut rx) = mpsc::channel::<HistoryEvent>(8_192);
    let epoch = format!("{writer_identity}:{}", now_us());

    // One Lease per symbol: a process serving several symbols can lose one
    // without freezing the others. No Lease prefix means the lab's single
    // writer per symbol contract, with no Kubernetes API dependency.
    let lease = match config.lease_name_prefix.as_deref() {
        Some(prefix) if !prefix.is_empty() => {
            let symbol_names: Vec<String> =
                symbols.iter().map(|spec| spec.symbol.clone()).collect();
            Some(
                LeaseManager::acquire_all(
                    &LeaseConfig {
                        name: prefix.to_string(),
                        namespace: config.lease_namespace.clone(),
                        identity: writer_identity.clone(),
                        ttl_secs: config.lease_ttl_secs,
                        renew_ms: config.lease_renew_ms,
                        endpoint: None,
                        token_file: None,
                        ca_file: None,
                    },
                    &symbol_names,
                    stop.clone(),
                )
                .await?,
            )
        }
        _ => None,
    };
    let owns: HashMap<String, Arc<AtomicBool>> = symbols
        .iter()
        .map(|spec| {
            let flag = lease.as_ref().map_or_else(
                || Arc::new(AtomicBool::new(true)),
                |manager| manager.owns(&spec.symbol),
            );
            (spec.symbol.clone(), flag)
        })
        .collect();

    let mut writer = WriterState::default();
    let specs: HashMap<String, SymbolSpec> = symbols
        .iter()
        .map(|spec| (spec.symbol.clone(), spec.clone()))
        .collect();

    for spec in symbols {
        let state = state::read_state(&store, &spec.symbol).await?;
        let cursor = state.as_ref().map(|value| (value.last_log, value.last_ord));
        let cursor = cursor.unwrap_or((0, 0));
        writer.revisions.insert(
            spec.symbol.clone(),
            state.as_ref().map_or(0, |v| v.revision),
        );
        writer.first_ts.insert(
            spec.symbol.clone(),
            state.as_ref().map_or(0, |v| v.first_ts_us),
        );
        writer.last_ts.insert(
            spec.symbol.clone(),
            state.as_ref().map_or(0, |v| v.sealed_through_us),
        );
        writer.persisted.watermarks.insert(
            spec.symbol.clone(),
            state.as_ref().map_or(0, |v| v.sealed_through_us),
        );
        writer.builders.insert(
            spec.symbol.clone(),
            Builder::new(
                spec.symbol.clone(),
                u64::from(spec.symbol_id),
                config.seal_lag_ms,
            ),
        );
        for interval_ms in INTERVALS {
            let key = (spec.symbol.clone(), interval_ms);
            let latest = store.latest_bar(interval_ms, &spec.symbol).await?;
            // `bar_state` is only a checkpoint, not proof that every interval
            // was written. Clamp to the interval's actual durable row; a
            // missing row rewinds that interval so spool replay cannot skip it.
            let interval_cursor = latest
                .as_ref()
                .and_then(row_cursor)
                .map_or((0, 0), |latest_cursor| cursor.min(latest_cursor));
            writer.persisted.cursors.insert(key, interval_cursor);
            if let Some(row) = latest {
                writer
                    .persisted
                    .latest_bars
                    .insert((spec.symbol.clone(), interval_ms), row);
            }
        }
        let replay_cursor = INTERVALS
            .iter()
            .filter_map(|interval| {
                writer
                    .persisted
                    .cursors
                    .get(&(spec.symbol.clone(), *interval))
                    .copied()
            })
            .min()
            .unwrap_or((0, 0));
        writer.cursors.insert(spec.symbol.clone(), replay_cursor);
    }

    // Replaying a day of JSONL trades is blocking file I/O; keep it off Tokio
    // workers and hand the opened spool back for the live blocking actor.
    let replay_symbols: Vec<String> = symbols.iter().map(|spec| spec.symbol.clone()).collect();
    let replay_order = replay_symbols.clone();
    let replay_cursors = writer.cursors.clone();
    let (spool, mut replayed) = tokio::task::spawn_blocking(move || {
        let mut replayed = HashMap::new();
        for symbol in replay_order {
            let cursor = replay_cursors.get(&symbol).copied();
            replayed.insert(symbol.clone(), spool.replay(&symbol, cursor)?);
        }
        Ok::<_, io::Error>((spool, replayed))
    })
    .await??;

    let (spool_tx, spool_task) = super::spool::actor(spool);
    let task_spool = spool_tx.clone();

    let task_store = store.clone();
    let task_epoch = epoch.clone();
    let task_owns = owns.clone();
    let task_stats = stats.clone();
    let batch_rows = config.batch_rows;
    let seal_lag_us = config.seal_lag_ms.saturating_mul(1_000);
    let handle = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut stopping = false;
        let mut last_prune_day = now_us() / 86_400_000_000;
        loop {
            tokio::select! {
                _ = stop.changed(), if !stopping => {
                    stopping = *stop.borrow_and_update();
                }
                event = rx.recv() => {
                    let Some(event) = event else { break };
                    match event {
                        HistoryEvent::Trade(trade) => {
                            let symbol = trade.symbol.clone();
                            if let Err(error) = task_spool
                                .send(SpoolCommand::Append(trade.clone()))
                                .await
                            {
                                tracing::warn!(%error, %symbol, "trade spool append dropped");
                            }
                            writer
                                .ingest(
                                    trade,
                                    &task_store,
                                    &task_spool,
                                    &task_stats,
                                )
                                .await;
                        }
                        HistoryEvent::Replay(trade) => {
                            writer
                                .ingest(
                                    trade,
                                    &task_store,
                                    &task_spool,
                                    &task_stats,
                                )
                                .await;
                        }
                    }
                    let full: Vec<_> = writer
                        .pending
                        .iter()
                        .filter(|(_, rows)| rows.len() >= batch_rows)
                        .map(|(key, _)| key.clone())
                        .collect();
                    for key in full {
                        if task_owns
                            .get(&key.0)
                            .is_some_and(|flag| flag.load(Ordering::Acquire))
                        {
                            flush_one(
                                &task_store,
                                &key,
                                &mut writer,
                                &shared,
                                &registry,
                                &task_stats,
                                &specs,
                            )
                            .await;
                        } else {
                            task_stats
                                .history_lease_skipped_flushes
                                .fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                _ = tick.tick(), if !stopping => {
                    let now_us = now_us();
                    let mut sealed_rows = Vec::new();
                    for (symbol, builder) in writer.builders.iter_mut() {
                        for (interval_ms, row) in builder.seal_due(now_us) {
                            if writer
                                .blocked_windows
                                .get(&(symbol.clone(), interval_ms))
                                .is_some_and(|blocked| *blocked == row.ts_us)
                            {
                                continue;
                            }
                            sealed_rows.push((symbol.clone(), interval_ms, row));
                        }
                    }
                    for (symbol, interval_ms, row) in sealed_rows {
                        writer.queue_row(&symbol, interval_ms, row);
                    }
                    let keys: Vec<_> = writer.pending.keys().cloned().collect();
                    for key in keys {
                        if task_owns
                            .get(&key.0)
                            .is_some_and(|flag| flag.load(Ordering::Acquire))
                        {
                            flush_one(
                                &task_store,
                                &key,
                                &mut writer,
                                &shared,
                                &registry,
                                &task_stats,
                                &specs,
                            )
                            .await;
                        } else {
                            task_stats
                                .history_lease_skipped_flushes
                                .fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    if let Err(error) = task_spool.send(SpoolCommand::Sync).await {
                        tracing::warn!(%error, "trade spool sync dropped");
                    }
                    let day = now_us / 86_400_000_000;
                    if day != last_prune_day {
                        if let Err(error) = task_spool
                            .send(SpoolCommand::Prune(now_us / 1_000))
                            .await
                        {
                            tracing::warn!(%error, "trade spool prune dropped");
                        }
                        last_prune_day = day;
                    }
                    writer
                        .checkpoint(
                            &task_store,
                            &task_owns,
                            &task_stats,
                            seal_lag_us,
                            &task_epoch,
                        )
                        .await;
                }
            }
        }
        let keys: Vec<_> = writer.pending.keys().cloned().collect();
        for key in keys {
            if task_owns
                .get(&key.0)
                .is_some_and(|flag| flag.load(Ordering::Acquire))
            {
                flush_one(
                    &task_store,
                    &key,
                    &mut writer,
                    &shared,
                    &registry,
                    &task_stats,
                    &specs,
                )
                .await;
            }
        }
        let _ = task_spool.send(SpoolCommand::Sync).await;
        writer
            .checkpoint(
                &task_store,
                &task_owns,
                &task_stats,
                seal_lag_us,
                &task_epoch,
            )
            .await;
    });

    // Queue replay before the server starts its live feeds. Replay is ordered by
    // engine position, so the normal `(log_index, ordinal)` dedupe remains valid.
    for symbol in replay_symbols {
        for trade in replayed.remove(&symbol).unwrap_or_default() {
            if tx.send(HistoryEvent::Replay(trade)).await.is_err() {
                break;
            }
        }
    }

    let (rest, rest_stop) = if config.rest_tail_enabled {
        let tail = Arc::new(RestTail::new(RestTailConfig::from_config(&config))?);
        let (stop_tx, stop_rx) = watch::channel(false);
        let task = rest::spawn(
            tail,
            store.clone(),
            &config,
            symbols.to_vec(),
            owns,
            stats,
            stop_rx,
        );
        (Some(task), Some(stop_tx))
    } else {
        (None, None)
    };

    Ok(HistoryRuntime {
        tx,
        store,
        handle,
        spool: spool_task,
        lease,
        rest,
        rest_stop,
    })
}

#[derive(Default)]
struct PersistedHistory {
    /// Last cursor known to have been upserted for each interval.
    cursors: HashMap<PendingKey, Cursor>,
    /// Newest upserted row per interval, used to detect a restart replay that
    /// targets a row which partially succeeded before another interval failed.
    latest_bars: HashMap<PendingKey, BarRow>,
    /// Watermark actually published in `bar_state`.
    watermarks: HashMap<String, u64>,
}

#[derive(Default)]
struct WriterState {
    builders: HashMap<String, Builder>,
    cursors: HashMap<String, Cursor>,
    revisions: HashMap<String, u64>,
    first_ts: HashMap<String, u64>,
    last_ts: HashMap<String, u64>,
    pending: HashMap<PendingKey, PendingRows>,
    /// Explicit `flush_one` failures consumed by checkpointing.
    failed_flushes: HashSet<PendingKey>,
    persisted: PersistedHistory,
    /// A row whose exact inputs were unavailable must never be overwritten by
    /// a later partial aggregate in this process.
    blocked_cursors: HashMap<PendingKey, Cursor>,
    blocked_windows: HashMap<PendingKey, u64>,
    /// Open durability-gap notices, closed only after a successful checkpoint.
    frontier_gaps: HashMap<String, (u64, u64)>,
}

impl WriterState {
    fn queue_row(&mut self, symbol: &str, interval_ms: u64, row: BarRow) {
        self.pending
            .entry((symbol.to_string(), interval_ms))
            .or_default()
            .insert(row.ts_us, row);
    }

    async fn ingest(
        &mut self,
        trade: HistoryTrade,
        store: &HistoryStore,
        spool: &mpsc::Sender<SpoolCommand>,
        stats: &Arc<Stats>,
    ) {
        let symbol = trade.symbol.clone();
        let position = (trade.log_index, trade.ordinal);
        let Some(builder) = self.builders.get_mut(&symbol) else {
            return;
        };
        let previous = self.cursors.get(&symbol).copied().unwrap_or((0, 0));
        if position <= previous {
            return; // replayed live frame
        }
        // A jump in (log index, ordinal) means frames were dropped before they
        // reached this writer. Record the range for the REST tail / reconciler.
        let jumped = previous.0 > 0
            && (position.0 > previous.0.saturating_add(1)
                || (position.0 == previous.0 && position.1 > previous.1.saturating_add(1)));
        self.cursors.insert(symbol.clone(), position);
        let ts_us = trade.ts_ms.saturating_mul(1_000);
        if jumped {
            let from_us = self.last_ts.get(&symbol).copied().unwrap_or(0);
            if ts_us > from_us
                && let Err(error) = state::append_gap(store, &symbol, from_us, ts_us, true).await
            {
                tracing::warn!(%error, %symbol, "bar gap record failed");
            }
            stats.history_gaps_detected.fetch_add(1, Ordering::Relaxed);
        }
        self.last_ts
            .entry(symbol.clone())
            .and_modify(|value| *value = (*value).max(ts_us))
            .or_insert(ts_us);
        self.first_ts
            .entry(symbol.clone())
            .and_modify(|value| {
                if *value == 0 {
                    *value = ts_us;
                }
            })
            .or_insert(ts_us);

        let late = builder.last_ts_us() > 0 && ts_us < builder.last_ts_us();
        let known: HashMap<u64, bool> = INTERVALS
            .iter()
            .map(|interval| {
                (
                    *interval,
                    builder.knows_window(*interval, trade_window(*interval, ts_us)),
                )
            })
            .collect();
        let rows = builder.on_trade(trade.clone());

        if late {
            for interval_ms in INTERVALS {
                self.revise_window(
                    store,
                    spool,
                    &symbol,
                    interval_ms,
                    trade_window(interval_ms, ts_us),
                    position,
                    stats,
                )
                .await;
            }
            return;
        }

        for (interval_ms, row) in rows {
            let key = (symbol.clone(), interval_ms);
            let current_window = row.ts_us == trade_window(interval_ms, ts_us);
            let latest = self.persisted.latest_bars.get(&key);
            let startup_merge = current_window
                && !known.get(&interval_ms).copied().unwrap_or(false)
                && latest.is_some_and(|old| old.ts_us >= row.ts_us);
            let sealed_merge =
                current_window && latest.is_some_and(|old| old.ts_us == row.ts_us && old.sealed);
            if self.builders[&symbol].needs_revision(interval_ms, row.ts_us)
                || startup_merge
                || sealed_merge
            {
                self.revise_window(
                    store,
                    spool,
                    &symbol,
                    interval_ms,
                    row.ts_us,
                    position,
                    stats,
                )
                .await;
            } else {
                self.queue_row(&symbol, interval_ms, row);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn revise_window(
        &mut self,
        store: &HistoryStore,
        spool: &mpsc::Sender<SpoolCommand>,
        symbol: &str,
        interval_ms: u64,
        window_us: u64,
        position: Cursor,
        stats: &Arc<Stats>,
    ) {
        let key = (symbol.to_string(), interval_ms);
        if self
            .blocked_windows
            .get(&key)
            .is_some_and(|blocked| *blocked == window_us)
        {
            return;
        }
        let from_ms = window_us / 1_000;
        let to_ms = from_ms.saturating_add(interval_ms);
        let (reply_tx, reply_rx) = oneshot::channel();
        if let Err(error) = spool
            .send(SpoolCommand::ReplayRange {
                symbol: symbol.to_string(),
                from_ms,
                to_ms,
                through: position,
                reply: reply_tx,
            })
            .await
        {
            tracing::warn!(%error, %symbol, interval_ms, "late-window spool command dropped");
            self.block_unavailable(
                store,
                &key,
                window_us,
                interval_ms,
                position,
                stats,
                "spool closed",
            )
            .await;
            return;
        }
        let trades = match reply_rx.await {
            Ok(Ok(trades)) => trades,
            Ok(Err(error)) => {
                self.block_unavailable(
                    store,
                    &key,
                    window_us,
                    interval_ms,
                    position,
                    stats,
                    "spool read failed",
                )
                .await;
                tracing::warn!(%error, %symbol, interval_ms, "late-window spool read failed");
                return;
            }
            Err(error) => {
                self.block_unavailable(
                    store,
                    &key,
                    window_us,
                    interval_ms,
                    position,
                    stats,
                    "spool reply dropped",
                )
                .await;
                tracing::warn!(%error, %symbol, interval_ms, "late-window spool reply dropped");
                return;
            }
        };
        let Some(mut row) = derive_window(interval_ms, window_us, &trades) else {
            self.block_unavailable(
                store,
                &key,
                window_us,
                interval_ms,
                position,
                stats,
                "no exact trades",
            )
            .await;
            return;
        };
        let existing = match store
            .bars(
                interval_ms,
                symbol,
                window_us,
                window_us.saturating_add(interval_ms.saturating_mul(1_000)),
            )
            .await
        {
            Ok(rows) => rows.into_iter().next(),
            Err(error) => {
                tracing::warn!(%error, %symbol, interval_ms, "revision lookup failed");
                self.block_unavailable(
                    store,
                    &key,
                    window_us,
                    interval_ms,
                    position,
                    stats,
                    "revision lookup failed",
                )
                .await;
                return;
            }
        };
        let existing = existing.filter(|old| old.trades > 0);
        if let Some(old) = &existing
            && row_cursor(old) == Some(position)
        {
            // The row already covers this exact engine position. This is the
            // idempotent restart path even when a replacement pod has no spool
            // inputs for the older fills in the aggregate.
            if let Some(builder) = self.builders.get_mut(symbol) {
                builder.restore_row(interval_ms, old);
            }
            self.queue_row(symbol, interval_ms, old.clone());
            return;
        }
        if let Some(old) = &existing
            && row_cursor(old).is_some_and(|cursor| cursor > position)
        {
            // A partially persisted interval can already contain a later
            // replay position. Wait for replay to reach it instead of publishing
            // a partial prefix over the stored row.
            return;
        }
        if let Some(old) = &existing
            && !inputs_cover_existing(old, &trades)
        {
            self.block_unavailable(
                store,
                &key,
                window_us,
                interval_ms,
                position,
                stats,
                "exact inputs unavailable",
            )
            .await;
            return;
        }

        row.sealed = existing.as_ref().map_or_else(
            || {
                self.builders
                    .get(symbol)
                    .is_some_and(|builder| builder.window_closed(interval_ms, window_us))
            },
            |old| old.sealed,
        );
        if let Some(old) = &existing {
            if same_bar_data(old, &row) {
                row = old.clone();
            } else if old.sealed {
                row.rev = old.rev.saturating_add(1);
                let old_json = serde_json::to_string(old).unwrap_or_default();
                let new_json = serde_json::to_string(&row).unwrap_or_default();
                if let Err(error) = state::append_revision(
                    store,
                    symbol,
                    interval_label(interval_ms),
                    window_us,
                    row.rev as u32,
                    &old_json,
                    &new_json,
                    "live",
                )
                .await
                {
                    tracing::warn!(%error, %symbol, interval_ms, "bar_revisions append failed");
                    self.block_unavailable(
                        store,
                        &key,
                        window_us,
                        interval_ms,
                        position,
                        stats,
                        "revision audit failed",
                    )
                    .await;
                    return;
                }
            } else {
                row.rev = old.rev;
            }
        }

        if let Some(builder) = self.builders.get_mut(symbol) {
            builder.restore_row(interval_ms, &row);
        }
        self.queue_row(symbol, interval_ms, row);
    }

    #[allow(clippy::too_many_arguments)]
    async fn block_unavailable(
        &mut self,
        store: &HistoryStore,
        key: &PendingKey,
        window_us: u64,
        interval_ms: u64,
        position: Cursor,
        stats: &Arc<Stats>,
        reason: &str,
    ) {
        self.blocked_cursors
            .entry(key.clone())
            .and_modify(|cursor| *cursor = (*cursor).min(position))
            .or_insert(position);
        self.blocked_windows
            .entry(key.clone())
            .and_modify(|window| *window = (*window).min(window_us))
            .or_insert(window_us);
        let width_us = interval_ms.saturating_mul(1_000);
        if let Err(error) = state::append_gap(
            store,
            &key.0,
            window_us,
            window_us.saturating_add(width_us),
            true,
        )
        .await
        {
            tracing::warn!(%error, symbol = %key.0, interval_ms, "late-window gap record failed");
        } else {
            stats.history_gaps_detected.fetch_add(1, Ordering::Relaxed);
        }
        tracing::warn!(
            symbol = %key.0,
            interval_ms,
            window_us,
            reason,
            "late-window revision blocked; stored row left unchanged"
        );
    }

    #[allow(clippy::too_many_arguments)]
    async fn checkpoint(
        &mut self,
        store: &HistoryStore,
        owns: &HashMap<String, Arc<AtomicBool>>,
        stats: &Arc<Stats>,
        seal_lag_us: u64,
        epoch: &str,
    ) {
        let mut symbols: Vec<_> = self.builders.keys().cloned().collect();
        symbols.sort();
        for symbol in symbols {
            if !owns
                .get(&symbol)
                .is_some_and(|flag| flag.load(Ordering::Acquire))
            {
                continue;
            }
            let observed = self.cursors.get(&symbol).copied().unwrap_or((0, 0));
            let mut durable = observed;
            let mut lagging = false;
            let mut unsafe_floor: Option<u64> = None;
            let mut pending_rows = 0usize;
            let mut blocked = 0usize;
            for interval_ms in INTERVALS {
                let key = (symbol.clone(), interval_ms);
                durable = durable.min(self.persisted.cursors.get(&key).copied().unwrap_or((0, 0)));
                if let Some(cursor) = self.blocked_cursors.get(&key).copied() {
                    durable = durable.min(cursor);
                    lagging = true;
                    blocked += 1;
                    if let Some(window) = self.blocked_windows.get(&key).copied() {
                        unsafe_floor = Some(unsafe_floor.map_or(window, |v| v.min(window)));
                    }
                }
                if self.failed_flushes.contains(&key) {
                    lagging = true;
                }
                if let Some(rows) = self.pending.get(&key) {
                    pending_rows += rows.len();
                    if !rows.is_empty() {
                        lagging = true;
                        if let Some(cursor) = rows.values().filter_map(row_cursor).min() {
                            durable = durable.min(cursor);
                        }
                        if let Some(window) = rows.keys().next().copied() {
                            unsafe_floor = Some(unsafe_floor.map_or(window, |v| v.min(window)));
                        }
                    }
                }
            }
            lagging |= durable < observed;
            let builder = &self.builders[&symbol];
            let candidate_watermark = builder.last_ts_us().saturating_sub(seal_lag_us);
            let current_watermark = self.persisted.watermarks.get(&symbol).copied().unwrap_or(0);
            let sealed_through_us = if lagging {
                let floor = unsafe_floor
                    .map(|window| window.saturating_sub(1))
                    .unwrap_or(current_watermark);
                if current_watermark == 0 {
                    floor
                } else {
                    current_watermark.min(floor)
                }
            } else {
                current_watermark.max(candidate_watermark)
            };

            if lagging && !self.frontier_gaps.contains_key(&symbol) {
                let end = sealed_through_us.saturating_add(1).max(candidate_watermark);
                match state::append_gap(store, &symbol, sealed_through_us, end, true).await {
                    Ok(()) => {
                        self.frontier_gaps
                            .insert(symbol.clone(), (sealed_through_us, end));
                        stats.history_gaps_detected.fetch_add(1, Ordering::Relaxed);
                        tracing::warn!(
                            %symbol,
                            observed_log = observed.0,
                            observed_ord = observed.1,
                            durable_log = durable.0,
                            durable_ord = durable.1,
                            pending_rows,
                            blocked_windows = blocked,
                            sealed_through_us,
                            "history durable frontier lagging; finality held"
                        );
                    }
                    Err(error) => {
                        tracing::warn!(%error, %symbol, "history frontier gap record failed");
                    }
                }
            }

            if let Err(error) = state::write_state(
                store,
                &symbol,
                sealed_through_us,
                self.first_ts.get(&symbol).copied().unwrap_or(0),
                self.revisions.get(&symbol).copied().unwrap_or(0),
                0,
                durable.0,
                durable.1,
                epoch,
            )
            .await
            {
                tracing::warn!(%error, %symbol, "bar_state write failed");
                continue;
            }
            self.persisted
                .watermarks
                .insert(symbol.clone(), sealed_through_us);

            if !lagging && let Some((start, end)) = self.frontier_gaps.remove(&symbol) {
                match state::append_gap(store, &symbol, start, end, false).await {
                    Ok(()) => {
                        tracing::info!(
                            %symbol,
                            durable_log = durable.0,
                            durable_ord = durable.1,
                            sealed_through_us,
                            "history durable frontier recovered"
                        );
                    }
                    Err(error) => {
                        self.frontier_gaps.insert(symbol, (start, end));
                        tracing::warn!(%error, "history frontier gap close failed");
                    }
                }
            }
        }
    }
}

fn trade_window(interval_ms: u64, ts_us: u64) -> u64 {
    let width_us = match interval_ms {
        SEC_MS => SEC_US,
        MIN_MS => MIN_US,
        FIVE_MIN_MS => FIVE_MIN_US,
        _ => interval_ms.saturating_mul(1_000),
    };
    ts_us / width_us.max(1) * width_us.max(1)
}

fn row_cursor(row: &BarRow) -> Option<Cursor> {
    match (row.last_log, row.last_ord) {
        (Some(log), Some(ord)) => Some((log, ord)),
        _ => None,
    }
}

fn interval_label(interval_ms: u64) -> &'static str {
    match interval_ms {
        SEC_MS => "1s",
        MIN_MS => "1m",
        FIVE_MIN_MS => "5m",
        _ => "other",
    }
}

/// Re-derives one exact window from retained fills. The 1m/5m rows are rolled
/// up from exact 1s children, never from a partial parent builder row.
fn derive_window(interval_ms: u64, window_us: u64, trades: &[HistoryTrade]) -> Option<BarRow> {
    let width_us = interval_ms.saturating_mul(1_000);
    let end_us = window_us.saturating_add(width_us);
    let mut seconds: BTreeMap<u64, Vec<HistoryTrade>> = BTreeMap::new();
    for trade in trades
        .iter()
        .filter(|trade| {
            let ts_us = trade.ts_ms.saturating_mul(1_000);
            ts_us >= window_us && ts_us < end_us
        })
        .cloned()
    {
        seconds
            .entry(trade_window(SEC_MS, trade.ts_ms.saturating_mul(1_000)))
            .or_default()
            .push(trade);
    }
    if seconds.is_empty() {
        return None;
    }
    let mut children = Vec::with_capacity(seconds.len());
    for (second_us, mut fills) in seconds {
        fills.sort_by(|a, b| {
            (a.ts_ms, a.log_index, a.ordinal).cmp(&(b.ts_ms, b.log_index, b.ordinal))
        });
        let mut row = BarRow::new(second_us);
        for trade in &fills {
            row.apply_trade(trade);
        }
        row.last_ts_us = fills
            .iter()
            .map(|trade| trade.ts_ms.saturating_mul(1_000))
            .max();
        if let Some(last) = fills
            .iter()
            .map(|trade| (trade.log_index, trade.ordinal))
            .max()
        {
            row.last_log = Some(last.0);
            row.last_ord = Some(last.1);
        }
        row.seq = fills
            .iter()
            .map(|trade| trade.market_seq)
            .max()
            .unwrap_or(0);
        children.push(row);
    }
    if interval_ms == SEC_MS {
        return children.into_iter().next();
    }
    query::rollup_bars(&children, interval_ms)
        .into_iter()
        .find(|row| row.ts_us == window_us)
}

fn inputs_cover_existing(existing: &BarRow, trades: &[HistoryTrade]) -> bool {
    if trades.len() < existing.trades as usize {
        return false;
    }
    let positions: HashSet<_> = trades
        .iter()
        .map(|trade| (trade.log_index, trade.ordinal))
        .collect();
    for required in [
        existing.first_log.zip(existing.first_ord),
        existing.last_log.zip(existing.last_ord),
    ]
    .into_iter()
    .flatten()
    {
        if !positions.contains(&required) {
            return false;
        }
    }
    true
}

fn same_bar_data(a: &BarRow, b: &BarRow) -> bool {
    a.ts_us == b.ts_us
        && a.open == b.open
        && a.high == b.high
        && a.low == b.low
        && a.close == b.close
        && a.volume == b.volume
        && a.quote_volume == b.quote_volume
        && a.taker_base == b.taker_base
        && a.taker_quote == b.taker_quote
        && a.trades == b.trades
        && a.last_ts_us == b.last_ts_us
        && a.first_log == b.first_log
        && a.first_ord == b.first_ord
        && a.last_log == b.last_log
        && a.last_ord == b.last_ord
        && a.source == b.source
        && a.sealed == b.sealed
        && a.seq == b.seq
}

fn now_us() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64
}

/// Persists one pending interval. The bool is the durability result used by
/// checkpointing; only a successful upsert advances that interval's cursor,
/// latest-row cache and revision frontier.
#[allow(clippy::too_many_arguments)]
async fn flush_one(
    store: &HistoryStore,
    key: &PendingKey,
    writer: &mut WriterState,
    shared: &HashMap<String, Arc<Mutex<SharedState>>>,
    registry: &Arc<Mutex<Registry>>,
    stats: &Arc<Stats>,
    specs: &HashMap<String, SymbolSpec>,
) -> bool {
    let Some(rows) = writer.pending.remove(key) else {
        return true;
    };
    let rows: Vec<BarRow> = rows.into_values().collect();
    let (symbol, &interval_ms) = (key.0.as_str(), &key.1);
    if let Err(error) = store.upsert(interval_ms, symbol, &rows).await {
        writer.failed_flushes.insert(key.clone());
        tracing::error!(%error, %symbol, interval_ms, "historical bar upsert failed");
        // Keep the rows for the next tick: upserts are idempotent by key.
        let mut rows = rows.into_iter();
        let entry = writer.pending.entry(key.clone()).or_default();
        for row in rows.by_ref().take(MAX_PENDING_ROWS) {
            entry.insert(row.ts_us, row);
        }
        let dropped: Vec<_> = rows.collect();
        if !dropped.is_empty() {
            if let Some(cursor) = dropped.iter().filter_map(row_cursor).min() {
                writer
                    .blocked_cursors
                    .entry(key.clone())
                    .and_modify(|current| *current = (*current).min(cursor))
                    .or_insert(cursor);
            }
            if let Some(window) = dropped.iter().map(|row| row.ts_us).min() {
                writer
                    .blocked_windows
                    .entry(key.clone())
                    .and_modify(|current| *current = (*current).min(window))
                    .or_insert(window);
            }
            stats
                .history_dropped_rows
                .fetch_add(dropped.len() as u64, Ordering::Relaxed);
            tracing::error!(
                %error, %symbol, interval_ms,
                dropped = dropped.len(),
                "historical bar requeue limit reached; dropping rows"
            );
        }
        return false;
    }
    writer.failed_flushes.remove(key);
    if let Some(cursor) = rows.iter().filter_map(row_cursor).max() {
        writer
            .persisted
            .cursors
            .entry(key.clone())
            .and_modify(|current| *current = (*current).max(cursor))
            .or_insert(cursor);
    }
    for row in &rows {
        let latest = writer
            .persisted
            .latest_bars
            .entry(key.clone())
            .or_insert_with(|| row.clone());
        if row.ts_us >= latest.ts_us {
            *latest = row.clone();
        }
        let revision = writer.revisions.entry(symbol.to_string()).or_default();
        *revision = (*revision).max(row.rev as u64);
    }

    let (Some(state), Some(spec)) = (shared.get(symbol), specs.get(symbol)) else {
        return true;
    };
    let stream_key = format!("{symbol}@kline_{}", protocol::kline_label(interval_ms));
    for row in rows {
        let record = bar_record(interval_ms, &row);
        let last_ts_ms = record.last_ts_ms;
        {
            let mut guard = state.lock().expect("state lock");
            guard.record_bar(&record, row.sealed);
            guard
                .bar_quote
                .insert((interval_ms, record.window_start_ms), row.quote_volume);
        }
        let payload =
            protocol::kline_payload(spec, &record, row.quote_volume, last_ts_ms, row.sealed);
        if registry
            .lock()
            .expect("registry lock")
            .publish(&stream_key, Bytes::from(payload))
        {
            stats
                .published
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    true
}

fn bar_record(interval_ms: u64, row: &BarRow) -> BarRecord {
    BarRecord {
        interval_ms,
        window_start_ms: row.ts_us / 1_000,
        last_ts_ms: row.last_ts_us.unwrap_or(row.ts_us) / 1_000,
        open: row.open,
        high: row.high,
        low: row.low,
        close: row.close,
        volume: row.volume,
        trade_count: row.trades as u32,
        bar_seq: row.seq,
    }
}
