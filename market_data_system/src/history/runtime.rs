//! The single historical writer task and the REST query handle.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::io;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Instant;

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
use crate::task::TaskHealth;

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
use super::lease::LeaseHandle;
use super::lease::LeaseManager;
use super::lease::LeaseProfile;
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
/// How often a held durable gap is re-read while no local repair has occurred.
/// An external repair (for example the REST tail) closes its own row, and this
/// probe is how the writer notices without restarting.
const GAP_PROBE_INTERVAL: Duration = Duration::from_secs(30);
/// Bounds on per-tick reconciliation work so a large symbol catalogue cannot
/// fan out into hundreds of simultaneous TDengine queries.
const GAP_RECONCILE_BATCH: usize = 4;
const REPAIR_FLOOR_BATCH: usize = 4;
const REWIND_BATCH: usize = 8;
const STATE_PRUNE_BATCH: usize = 8;
const GAP_PRUNE_BATCH: usize = 8;
const STATE_PRUNE_TICK: Duration = Duration::from_secs(1);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StateFingerprint {
    sealed_through_us: u64,
    first_ts_us: u64,
    revision: u64,
    repair_floor_seq: u64,
    last_log: u64,
    last_ord: u32,
    fence: u64,
}

fn gap_refresh_due(last: Option<Instant>, interval: Duration) -> bool {
    !interval.is_zero() && last.is_some_and(|last| last.elapsed() >= interval)
}

/// Periodic 1s micro-batch boundary. Pending 1s rows are flushed together
/// when the global delay elapses; per-key overdue checks preserve the bound
/// when a row arrived just before a flush boundary.
fn fast_flush_due(last: Option<Instant>, now: Instant, delay: Duration) -> bool {
    delay.is_zero() || last.is_none_or(|at| now.saturating_duration_since(at) >= delay)
}

/// Material state changes that must be published to `bar_state` immediately
/// rather than waiting for the routine five-second checkpoint cadence.
fn checkpoint_change_requires_immediate(
    previous: &StateFingerprint,
    next: &StateFingerprint,
) -> bool {
    previous.first_ts_us != next.first_ts_us
        || previous.revision != next.revision
        || previous.repair_floor_seq != next.repair_floor_seq
        || previous.fence != next.fence
        || next.sealed_through_us < previous.sealed_through_us
        || next.sealed_through_us / MIN_US != previous.sealed_through_us / MIN_US
        || next.last_log < previous.last_log
        || (next.last_log == previous.last_log && next.last_ord < previous.last_ord)
}

fn checkpoint_should_write(
    force: bool,
    dirty: bool,
    previous: Option<&StateFingerprint>,
    next: &StateFingerprint,
    cadence_due: bool,
) -> bool {
    if force || dirty {
        return true;
    }
    let Some(previous) = previous else {
        return true;
    };
    if previous == next {
        return false;
    }
    checkpoint_change_requires_immediate(previous, next) || cadence_due
}

/// Routine 1s micro-batch deferral keeps finality held between flushes, but it
/// is normal operation rather than a fault worth warning about every batch.
fn lagging_needs_warning(
    store_available: bool,
    input_incomplete: bool,
    blocked_windows: usize,
    recovery_pending: bool,
    pending_rows: usize,
    failed_flushes: bool,
) -> bool {
    !store_available
        || input_incomplete
        || blocked_windows > 0
        || recovery_pending
        || failed_flushes
        || pending_rows == 0
}
/// Refresh the repair floor at most once a minute; each refresh is one
/// MAX(seq) scan per materialized interval.
const REPAIR_FLOOR_REFRESH_US: u64 = 60_000_000;

type Cursor = (u64, u32);
/// `(interval_ms, start_us, end_us)`; `None` interval means every interval.
type GapKey = (Option<u64>, u64, u64);

fn has_open_gap(gaps: &BTreeSet<GapKey>, interval_ms: u64, start_us: u64, end_us: u64) -> bool {
    gaps.contains(&(Some(interval_ms), start_us, end_us))
        || gaps.contains(&(None, start_us, end_us))
}
type PendingKey = (String, u64);
type PendingRows = BTreeMap<u64, BarRow>;

pub struct HistoryRuntime {
    pub tx: mpsc::Sender<HistoryEvent>,
    /// Control channel for symbols discovered after startup.
    pub control: mpsc::Sender<HistoryControl>,
    pub store: Arc<HistoryStore>,
    pub status: HistoryStatus,
    /// Lease control handle for dynamic symbols; `None` without Leases.
    pub lease_handle: Option<LeaseHandle>,
    /// Durable fencing token allocated by this writer process.
    pub fence: u64,
    handle: JoinHandle<()>,
    spool: JoinHandle<()>,
    maintenance: JoinHandle<()>,
    maintenance_stop: watch::Sender<bool>,
    lease: Option<LeaseManager>,
    rest: Option<JoinHandle<()>>,
    rest_stop: Option<watch::Sender<bool>>,
}

/// Runtime add/remove for symbols discovered after the history writer started.
pub enum HistoryControl {
    AddSymbol {
        spec: SymbolSpec,
        shared: Arc<Mutex<SharedState>>,
        /// Lease ownership flag for the new symbol (`true` without Leases).
        owns: Arc<AtomicBool>,
        /// True while the initial discovery set is being materialized after a
        /// restart. Those symbols resume their durable history instead of
        /// recording a self-inflicted discovery gap.
        bootstrap: bool,
        reply: oneshot::Sender<io::Result<()>>,
    },
    RemoveSymbol {
        symbol: String,
        reply: oneshot::Sender<()>,
    },
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct HistorySymbolStatus {
    pub observed_watermark_us: u64,
    pub durable_sealed_through_us: u64,
    pub observed_cursor: Cursor,
    pub durable_cursor: Cursor,
    pub recovery_target_cursor: Option<Cursor>,
    pub pending_rows: usize,
    pub blocked_windows: usize,
    pub input_incomplete: bool,
    pub lagging: bool,
    pub authoritative_finality: bool,
}

#[derive(Clone, Debug, Default)]
pub struct HistoryStatus {
    inner: Arc<Mutex<HashMap<String, HistorySymbolStatus>>>,
}

impl HistoryStatus {
    pub fn snapshot(&self) -> HashMap<String, HistorySymbolStatus> {
        self.inner.lock().expect("history status lock").clone()
    }

    fn seed(&self, symbol: &str, status: HistorySymbolStatus) {
        self.inner
            .lock()
            .expect("history status lock")
            .insert(symbol.to_string(), status);
    }

    fn update(&self, symbol: &str, status: HistorySymbolStatus) {
        self.seed(symbol, status);
    }

    /// Drops a retired symbol's live progress; durable rows remain queryable.
    fn remove(&self, symbol: &str) {
        self.inner
            .lock()
            .expect("history status lock")
            .remove(symbol);
    }

    /// Adjust the live blocked-window count between checkpoints. The next
    /// checkpoint recomputes it from the writer map, so this only removes the
    /// up-to-one-tick lag in `/history/status`.
    fn adjust_blocked(&self, symbol: &str, delta: isize) {
        let mut inner = self.inner.lock().expect("history status lock");
        if let Some(status) = inner.get_mut(symbol) {
            status.blocked_windows = status.blocked_windows.saturating_add_signed(delta);
            if delta > 0 {
                // A newly blocked window is not safe to finalize even before
                // the next checkpoint recomputes the writer frontier.
                status.lagging = true;
                status.authoritative_finality = false;
            }
        }
    }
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
        let _ = self.maintenance_stop.send(true);
        let _ = self.maintenance.await;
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
    task_health: Arc<TaskHealth>,
) -> io::Result<HistoryRuntime> {
    let store = Arc::new(HistoryStore::new(&config)?);
    store.ping().await?;
    store.ensure_schema(&config, symbols).await?;
    let history_status = HistoryStatus::default();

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
                        endpoint: config.lease_endpoint.clone(),
                        token_file: config.lease_token_file.clone(),
                        ca_file: config.lease_ca_file.clone(),
                        profile: LeaseProfile::Writer,
                    },
                    &symbol_names,
                    stop.clone(),
                )
                .await?,
            )
        }
        _ => None,
    };
    let lease_handle = lease.as_ref().map(LeaseManager::handle);
    let (control_tx, control_rx) = mpsc::channel::<HistoryControl>(64);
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

    let lease_uncertain = lease.as_ref().map(LeaseManager::uncertain_generation);
    let mut writer = WriterState {
        status: history_status.clone(),
        task_health: Some(task_health.clone()),
        repair_window_us: config.repair_window_secs.saturating_mul(1_000_000),
        gap_refresh: Duration::from_secs(config.gap_refresh_secs),
        last_gap_refresh: Some(Instant::now()),
        flush_delay: Duration::from_millis(config.flush_delay_ms),
        checkpoint_interval: Duration::from_millis(config.checkpoint_interval_ms),
        last_fast_flush: Some(Instant::now()),
        lease_uncertain,
        ..WriterState::default()
    };
    let merge_locks = super::MergeLocks::default();
    let mut specs: HashMap<String, SymbolSpec> = symbols
        .iter()
        .map(|spec| (spec.symbol.clone(), spec.clone()))
        .collect();
    let maintenance_symbols: Arc<Mutex<BTreeSet<String>>> = Arc::new(Mutex::new(
        symbols.iter().map(|spec| spec.symbol.clone()).collect(),
    ));

    let mut max_fence = 0u64;
    for spec in symbols {
        let state = state::read_state(&store, &spec.symbol).await?;
        max_fence = max_fence.max(state.as_ref().map_or(0, |value| value.fence));
        writer.repair_floor_seq.insert(
            spec.symbol.clone(),
            state.as_ref().map_or(0, |value| value.repair_floor_seq),
        );
        let open_gaps: BTreeSet<GapKey> = state::load_gaps(&store, &spec.symbol)
            .await?
            .into_iter()
            .filter(|gap| gap.open)
            .map(|gap| (gap.interval_ms, gap.start_us, gap.end_us))
            .collect();
        let has_open_gap = !open_gaps.is_empty();
        if has_open_gap {
            writer.durable_gap_symbols.insert(spec.symbol.clone());
            writer.open_gaps.insert(spec.symbol.clone(), open_gaps);
        }
        let cursor = state.as_ref().map(|value| (value.last_log, value.last_ord));
        let cursor = cursor.unwrap_or((0, 0));
        writer.revisions.insert(
            spec.symbol.clone(),
            state.as_ref().map_or(0, |v| v.revision),
        );
        // `bar_state` is only a checkpoint. Older writers could persist the
        // first trade they observed rather than the first stored bar, which
        // makes every earlier range look pre-listing and silently empty.
        // Trust the older of the stored checkpoint and the actual first row.
        let state_first_ts = state.as_ref().map_or(0, |v| v.first_ts_us);
        let earliest_ts = store.earliest_ts(MIN_MS, &spec.symbol).await?;
        let first_ts = reconcile_first_ts(state_first_ts, earliest_ts);
        if first_ts != state_first_ts {
            tracing::info!(
                symbol = %spec.symbol,
                state_first_ts,
                first_ts,
                "reconciled history first timestamp against stored bars"
            );
        }
        writer.first_ts.insert(spec.symbol.clone(), first_ts);
        writer.persisted.watermarks.insert(
            spec.symbol.clone(),
            state.as_ref().map_or(0, |v| v.sealed_through_us),
        );
        let mut builder = Builder::new(
            spec.symbol.clone(),
            u64::from(spec.symbol_id),
            config.seal_lag_ms,
        );
        builder.restore_watermark_us(state.as_ref().map_or(0, |value| value.sealed_through_us));
        writer.builders.insert(spec.symbol.clone(), builder);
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
        for interval_ms in INTERVALS {
            let key = (spec.symbol.clone(), interval_ms);
            if writer
                .persisted
                .cursors
                .get(&key)
                .copied()
                .unwrap_or((0, 0))
                < cursor
                && !writer.persisted.latest_bars.contains_key(&key)
            {
                let target = writer
                    .persisted
                    .latest_bars
                    .values()
                    .map(|row| row.ts_us)
                    .min()
                    .or_else(|| {
                        state
                            .as_ref()
                            .map(|value| value.first_ts_us)
                            .filter(|ts| *ts > 0)
                    })
                    .or_else(|| {
                        state
                            .as_ref()
                            .map(|value| value.sealed_through_us)
                            .filter(|ts| *ts > 0)
                    })
                    .unwrap_or(0);
                if target > 0 {
                    writer
                        .recovery_windows
                        .insert(key, trade_window(interval_ms, target));
                }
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
        let owned = owns
            .get(&spec.symbol)
            .is_some_and(|flag| flag.load(Ordering::Acquire));
        if cursor == (0, 0) || replay_cursor < cursor {
            writer.gap_repair_pending.insert(spec.symbol.clone());
        }
        if replay_cursor < cursor {
            writer.recovery_targets.insert(spec.symbol.clone(), cursor);
        }
        history_status.seed(
            &spec.symbol,
            HistorySymbolStatus {
                observed_watermark_us: state.as_ref().map_or(0, |value| value.sealed_through_us),
                durable_sealed_through_us: state
                    .as_ref()
                    .map_or(0, |value| value.sealed_through_us),
                observed_cursor: replay_cursor,
                durable_cursor: replay_cursor,
                recovery_target_cursor: (replay_cursor < cursor).then_some(cursor),
                pending_rows: 0,
                blocked_windows: 0,
                input_incomplete: has_open_gap,
                lagging: replay_cursor < cursor || has_open_gap || !owned,
                authoritative_finality: owned
                    && replay_cursor >= cursor
                    && !has_open_gap
                    && state
                        .as_ref()
                        .is_some_and(|value| value.sealed_through_us > 0),
            },
        );
    }

    // Allocate the next process fence before replay/checkpoint. A replacement
    // writer starts above every durable fence; a stale writer sees the higher
    // value on its next pre/post check and stops. Every startup symbol must
    // verify that durable fence once before its first steady-state write.
    writer.fence = max_fence.saturating_add(1);
    for spec in symbols {
        writer.fence_recheck.insert(spec.symbol.clone());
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
    task_health.register("history-spool");
    let seal_lag_us = config.seal_lag_ms.saturating_mul(1_000);

    // Reconcile a stale `bar_state` cursor before the HTTP listener starts. A
    // replacement pod with an empty spool must not expose the old finality
    // frontier while an interval is known to be missing rows.
    writer
        .checkpoint(
            &store,
            &owns,
            &stats,
            seal_lag_us,
            &epoch,
            &history_status,
            true,
        )
        .await;

    let task_store = store.clone();
    let task_epoch = epoch.clone();
    let mut task_owns = owns.clone();
    let task_stats = stats.clone();
    let task_status = history_status.clone();
    let task_merge_locks = merge_locks.clone();
    let mut task_shared = shared;
    let task_config = config.clone();
    let task_registry = registry;
    let writer_fence = writer.fence;
    let batch_rows = config.batch_rows;
    let task_health_writer = task_health.clone();
    let mut control_rx = control_rx;
    let task_maintenance_symbols = maintenance_symbols.clone();
    let handle = tokio::spawn(async move {
        let _guard = task_health_writer.guard("history-writer");
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut stopping = false;
        let mut last_prune_day = now_us() / 86_400_000_000;
        loop {
            tokio::select! {
                _ = stop.changed(), if !stopping => {
                    stopping = *stop.borrow_and_update();
                }
                control = control_rx.recv() => {
                    match control {
                        Some(HistoryControl::AddSymbol {
                            spec,
                            shared,
                            owns,
                            bootstrap,
                            reply,
                        }) => {
                            writer.sync_lease_uncertainty();
                            let added_symbol = spec.symbol.clone();
                            let result = add_symbol_state(
                                &mut writer,
                                &task_store,
                                &mut specs,
                                &mut task_owns,
                                &mut task_shared,
                                &task_status,
                                &task_config,
                                spec,
                                shared,
                                owns,
                                bootstrap,
                            )
                            .await;
                            if result.is_ok() {
                                task_maintenance_symbols
                                    .lock()
                                    .expect("maintenance symbol lock")
                                    .insert(added_symbol);
                            }
                            let _ = reply.send(result);
                        }
                        Some(HistoryControl::RemoveSymbol { symbol, reply }) => {
                            writer.sync_lease_uncertainty();
                            remove_symbol_state(
                                &mut writer,
                                &task_store,
                                &mut specs,
                                &mut task_owns,
                                &mut task_shared,
                                &task_status,
                                &task_merge_locks,
                                &task_stats,
                                &task_registry,
                                seal_lag_us,
                                &task_epoch,
                                batch_rows,
                                &symbol,
                            )
                            .await;
                            task_maintenance_symbols
                                .lock()
                                .expect("maintenance symbol lock")
                                .remove(&symbol);
                            if let Err(error) = task_spool
                                .send(SpoolCommand::CloseSymbol(symbol.clone()))
                                .await
                            {
                                tracing::warn!(%error, %symbol, "trade spool close command dropped");
                            }
                            let _ = reply.send(());
                        }
                        None => {}
                    }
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
                            writer.sync_lease_uncertainty();
                            writer
                                .ingest(
                                    trade,
                                    &task_store,
                                    &task_spool,
                                    &task_stats,
                                    &task_owns,
                                )
                                .await;
                        }
                        HistoryEvent::Replay(trade) => {
                            writer.sync_lease_uncertainty();
                            writer
                                .ingest(
                                    trade,
                                    &task_store,
                                    &task_spool,
                                    &task_stats,
                                    &task_owns,
                                )
                                .await;
                        }
                        HistoryEvent::Watermark { symbol, ts_ms } => {
                            if let Some(builder) = writer.builders.get_mut(&symbol) {
                                builder.advance_watermark_ms(ts_ms);
                            }
                        }
                        HistoryEvent::Incomplete { symbol } => {
                            let at = writer
                                .builders
                                .get(&symbol)
                                .map_or(0, |builder| builder.event_watermark_us());
                            let persisted = writer.loss_gap_at.get(&symbol).copied();
                            match writer.incomplete_at.get(&symbol).copied() {
                                // The first loss is not durable yet: keep the
                                // earliest start so one gap covers every loss
                                // seen before the next checkpoint.
                                Some(first)
                                    if persisted.is_none_or(|persisted| persisted < first) =>
                                {
                                    writer
                                        .incomplete_at
                                        .insert(symbol.clone(), first.min(at));
                                }
                                // No loss yet, or the previous loss already has
                                // a durable gap. Record this one as its own
                                // range so repairing the first cannot clear it.
                                _ => {
                                    writer.incomplete_at.insert(symbol.clone(), at);
                                }
                            }
                            writer.checkpoint_dirty.insert(symbol.clone());
                            writer.incomplete_symbols.insert(symbol);
                        }
                    }
                    // TDengine flushing stays on the tick/backoff path so a
                    // slow store cannot block this intake channel and make the
                    // feed drop trades.
                }
                _ = tick.tick(), if !stopping => {
                    writer.sync_lease_uncertainty();
                    if task_spool.is_closed() {
                        task_health_writer.fail("history-spool", "spool actor stopped");
                    }
                    if gap_refresh_due(writer.last_gap_refresh, writer.gap_refresh)
                        && task_store.available()
                    {
                        let gaps: Vec<(String, Option<u64>, u64, u64)> = writer
                            .open_gaps
                            .iter()
                            .flat_map(|(symbol, gaps)| {
                                gaps.iter().map(|(interval, start, end)| {
                                    (symbol.clone(), *interval, *start, *end)
                                })
                            })
                            .collect();
                        for (symbol, interval, start, end) in gaps {
                            if !task_store.available() {
                                break;
                            }
                            if !task_owns
                                .get(&symbol)
                                .is_some_and(|flag| flag.load(Ordering::Acquire))
                            {
                                continue;
                            }
                            let reason = if interval.is_some() {
                                state::GAP_REASON_LOCAL
                            } else {
                                state::GAP_REASON_FEED
                            };
                            if let Err(error) = state::append_gap(
                                &task_store,
                                &symbol,
                                start,
                                end,
                                true,
                                interval,
                                reason,
                                "periodic refresh",
                            )
                            .await
                            {
                                tracing::warn!(%error, %symbol, "open gap refresh failed");
                            }
                        }
                        if task_store.available() {
                            writer.last_gap_refresh = Some(Instant::now());
                        }
                    }
                    let now_us = now_us();
                    let mut sealed_rows = Vec::new();
                    for (symbol, builder) in writer.builders.iter_mut() {
                        for (interval_ms, row) in builder.seal_due() {
                            if writer
                                .blocked_windows
                                .get(&(symbol.clone(), interval_ms))
                                .is_some_and(|blocked| blocked.contains_key(&row.ts_us))
                            {
                                continue;
                            }
                            sealed_rows.push((symbol.clone(), interval_ms, row));
                        }
                    }
                    for (symbol, interval_ms, row) in sealed_rows {
                        writer.queue_row(&symbol, interval_ms, row);
                    }
                    // A standby replica (Lease held by another writer) still
                    // ingests and spools trades so failover is warm, but its
                    // pending map must stay bounded while it does not flush.
                    writer.cap_pending_for_rewind(&task_stats);
                    writer
                        .recover_blocked_windows(
                            &task_store,
                            &task_spool,
                            &task_stats,
                            &task_owns,
                        )
                        .await;
                    if task_store.available() {
                        let flush_now = Instant::now();
                        let fast_due = fast_flush_due(
                            writer.last_fast_flush,
                            flush_now,
                            writer.flush_delay,
                        );
                        if fast_due {
                            writer.last_fast_flush = Some(flush_now);
                        }
                        let mut keys: Vec<_> = writer.pending.keys().cloned().collect();
                        keys.sort();
                        let mut index = 0usize;
                        while index < keys.len() && task_store.available() {
                            let symbol = keys[index].0.clone();
                            let start = index;
                            while index < keys.len() && keys[index].0 == symbol {
                                index += 1;
                            }
                            writer.sync_lease_uncertainty();
                            if !task_owns
                                .get(&symbol)
                                .is_some_and(|flag| flag.load(Ordering::Acquire))
                            {
                                for _key in &keys[start..index] {
                                    task_stats
                                        .history_lease_skipped_flushes
                                        .fetch_add(1, Ordering::Relaxed);
                                }
                                writer.fence_recheck.insert(symbol.clone());
                                writer.checkpoint_dirty.insert(symbol.clone());
                                continue;
                            }
                            let due_keys: Vec<PendingKey> = keys[start..index]
                                .iter()
                                .filter(|key| writer.flush_key_due(key, flush_now, fast_due))
                                .cloned()
                                .collect();
                            if due_keys.is_empty() {
                                continue;
                            }
                            let mut fence_preverified = false;
                            if writer.fence_recheck.contains(&symbol) {
                                match task_store.fence_check(&symbol, writer.fence).await {
                                    Ok(()) => {
                                        fence_preverified = true;
                                    }
                                    Err(error)
                                        if error.kind() == io::ErrorKind::PermissionDenied =>
                                    {
                                        writer.fence_out(
                                            &symbol,
                                            "stale storage fence before flush",
                                        );
                                        continue;
                                    }
                                    Err(error) => {
                                        tracing::warn!(
                                            %error,
                                            %symbol,
                                            "history fence pre-check failed; holding flush"
                                        );
                                        writer.checkpoint_dirty.insert(symbol.clone());
                                        continue;
                                    }
                                }
                            }
                            let mut all_ok = true;
                            for key in &due_keys {
                                if !task_store.available() {
                                    all_ok = false;
                                    break;
                                }
                                all_ok &= flush_one(
                                    &task_store,
                                    key,
                                    &mut writer,
                                    &task_merge_locks,
                                    &task_owns,
                                    &task_shared,
                                    &task_registry,
                                    &task_stats,
                                    &specs,
                                    batch_rows,
                                    false,
                                )
                                .await;
                            }
                            if fence_preverified && all_ok && task_store.available() {
                                match task_store.fence_check(&symbol, writer.fence).await {
                                    Ok(()) => {
                                        writer.fence_recheck.remove(&symbol);
                                        writer.checkpoint_dirty.insert(symbol.clone());
                                    }
                                    Err(error)
                                        if error.kind() == io::ErrorKind::PermissionDenied =>
                                    {
                                        writer.fence_out(
                                            &symbol,
                                            "stale storage fence after flush",
                                        );
                                    }
                                    Err(error) => {
                                        tracing::warn!(
                                            %error,
                                            %symbol,
                                            "history fence post-check failed; holding state"
                                        );
                                        writer.checkpoint_dirty.insert(symbol.clone());
                                    }
                                }
                            }
                        }
                    }
                    writer.reconcile_open_gaps(&task_store).await;
                    writer
                        .recover_rewind_windows(
                            &task_store,
                            &task_spool,
                            &task_stats,
                            &task_owns,
                        )
                        .await;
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
                            &task_status,
                            false,
                        )
                        .await;
                    let prune_symbols: Vec<String> = {
                        let mut names: Vec<String> = writer.builders.keys().cloned().collect();
                        names.sort();
                        names
                    };
                    writer
                        .prune_gap_storage(&task_store, &prune_symbols, &task_owns)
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
                let fence_checks = writer.fence_recheck.contains(&key.0);
                flush_one(
                    &task_store,
                    &key,
                    &mut writer,
                    &task_merge_locks,
                    &task_owns,
                    &task_shared,
                    &task_registry,
                    &task_stats,
                    &specs,
                    batch_rows,
                    fence_checks,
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
                &task_status,
                true,
            )
            .await;
    });

    let (maintenance_stop_tx, mut maintenance_stop_rx) = watch::channel(false);
    let maintenance_store = store.clone();
    let maintenance_health = task_health.clone();
    let maintenance_symbols_task = maintenance_symbols.clone();
    let maintenance_lease = lease_handle.clone();
    let maintenance = tokio::spawn(async move {
        let _guard = maintenance_health.guard("history-maintenance");
        let mut tick = tokio::time::interval(STATE_PRUNE_TICK);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let state_interval = Duration::from_secs(maintenance_store.state_prune_interval_secs());
        let mut cursor = 0usize;
        let mut last_pass: Option<Instant> = None;
        let mut last_metadata_refresh: Option<Instant> = None;
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                result = maintenance_stop_rx.changed() => {
                    if result.is_err() || *maintenance_stop_rx.borrow_and_update() {
                        break;
                    }
                    continue;
                }
            }
            if !maintenance_store.available() {
                continue;
            }
            if last_pass.is_some_and(|at| at.elapsed() < state_interval) {
                continue;
            }
            let mut symbol_set = maintenance_symbols_task
                .lock()
                .expect("maintenance symbol lock")
                .clone();
            if last_metadata_refresh.is_none_or(|at| at.elapsed() >= Duration::from_secs(3_600)) {
                match maintenance_store.bar_state_tables().await {
                    Ok(tables) => {
                        symbol_set.extend(tables);
                        last_metadata_refresh = Some(Instant::now());
                    }
                    Err(error) => {
                        tracing::warn!(%error, "bar_state table enumeration failed");
                        if !maintenance_store.available() {
                            continue;
                        }
                    }
                }
            }
            let symbols: Vec<String> = symbol_set.into_iter().collect();
            if symbols.is_empty() {
                last_pass = Some(Instant::now());
                continue;
            }
            let start = cursor.min(symbols.len() - 1);
            let end = (start + STATE_PRUNE_BATCH).min(symbols.len());
            for symbol in &symbols[start..end] {
                if !maintenance_store.available() {
                    break;
                }
                if let Some(lease) = &maintenance_lease
                    && !lease.owns(symbol).await
                {
                    continue;
                }
                if let Err(error) = state::prune_state_keep_latest(&maintenance_store, symbol).await
                {
                    tracing::warn!(%error, %symbol, "bar_state compaction failed");
                    if !maintenance_store.available() {
                        break;
                    }
                }
            }
            if end >= symbols.len() {
                cursor = 0;
                last_pass = Some(Instant::now());
            } else {
                cursor = end;
            }
        }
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
        let tail = Arc::new(RestTail::with_context(
            RestTailConfig::from_config(&config),
            merge_locks,
            writer_fence,
        )?);
        let (stop_tx, stop_rx) = watch::channel(false);
        let task = rest::spawn(
            tail,
            store.clone(),
            &config,
            symbols.to_vec(),
            owns,
            stats,
            stop_rx,
            task_health.clone(),
        );
        (Some(task), Some(stop_tx))
    } else {
        (None, None)
    };

    Ok(HistoryRuntime {
        tx,
        control: control_tx,
        store,
        status: history_status,
        lease_handle,
        fence: writer_fence,
        handle,
        spool: spool_task,
        maintenance,
        maintenance_stop: maintenance_stop_tx,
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

/// Seeds the writer state for a symbol discovered after startup.
///
/// New contracts have no durable rows and seed empty. A symbol that already has
/// durable history (for example after a market-data restart rediscovers a live
/// CR) keeps its durable cursor and records an open gap for the window between
/// the last sealed bar and discovery, so finality is never claimed over data
/// this process never consumed.
#[allow(clippy::too_many_arguments)]
async fn add_symbol_state(
    writer: &mut WriterState,
    store: &HistoryStore,
    specs: &mut HashMap<String, SymbolSpec>,
    owns: &mut HashMap<String, Arc<AtomicBool>>,
    shared: &mut HashMap<String, Arc<Mutex<SharedState>>>,
    status: &HistoryStatus,
    config: &HistoryConfig,
    spec: SymbolSpec,
    symbol_shared: Arc<Mutex<SharedState>>,
    lease: Arc<AtomicBool>,
    bootstrap: bool,
) -> io::Result<()> {
    let symbol = spec.symbol.clone();
    if specs.contains_key(&symbol) {
        return Ok(());
    }
    store
        .ensure_schema(config, std::slice::from_ref(&spec))
        .await?;
    let state = state::read_state(store, &symbol).await?;
    writer.repair_floor_seq.insert(
        symbol.clone(),
        state.as_ref().map_or(0, |value| value.repair_floor_seq),
    );
    let open_gaps: BTreeSet<GapKey> = state::load_gaps(store, &symbol)
        .await?
        .into_iter()
        .filter(|gap| gap.open)
        .map(|gap| (gap.interval_ms, gap.start_us, gap.end_us))
        .collect();
    let mut has_open_gap = !open_gaps.is_empty();
    if has_open_gap {
        writer.durable_gap_symbols.insert(symbol.clone());
        writer.open_gaps.insert(symbol.clone(), open_gaps);
    }
    let cursor = state
        .as_ref()
        .map_or((0, 0), |value| (value.last_log, value.last_ord));
    writer.revisions.insert(
        symbol.clone(),
        state.as_ref().map_or(0, |value| value.revision),
    );
    let state_first_ts = state.as_ref().map_or(0, |value| value.first_ts_us);
    let earliest_ts = store.earliest_ts(MIN_MS, &symbol).await?;
    let first_ts = reconcile_first_ts(state_first_ts, earliest_ts);
    writer.first_ts.insert(symbol.clone(), first_ts);
    let sealed_through_us = state.as_ref().map_or(0, |value| value.sealed_through_us);
    writer
        .persisted
        .watermarks
        .insert(symbol.clone(), sealed_through_us);
    let mut builder = Builder::new(
        symbol.clone(),
        u64::from(spec.symbol_id),
        config.seal_lag_ms,
    );
    builder.restore_watermark_us(sealed_through_us);
    writer.builders.insert(symbol.clone(), builder);
    for interval_ms in INTERVALS {
        let key = (symbol.clone(), interval_ms);
        let latest = store.latest_bar(interval_ms, &symbol).await?;
        let interval_cursor = latest
            .as_ref()
            .and_then(row_cursor)
            .map_or((0, 0), |latest_cursor| cursor.min(latest_cursor));
        writer.persisted.cursors.insert(key, interval_cursor);
        if let Some(row) = latest {
            writer
                .persisted
                .latest_bars
                .insert((symbol.clone(), interval_ms), row);
        }
    }
    let replay_cursor = INTERVALS
        .iter()
        .filter_map(|interval| {
            writer
                .persisted
                .cursors
                .get(&(symbol.clone(), *interval))
                .copied()
        })
        .min()
        .unwrap_or((0, 0));
    writer.cursors.insert(symbol.clone(), replay_cursor);
    if cursor == (0, 0) || replay_cursor < cursor {
        writer.gap_repair_pending.insert(symbol.clone());
    }
    if replay_cursor < cursor {
        writer.recovery_targets.insert(symbol.clone(), cursor);
    }
    // Durable history exists but this process started after it: the trades
    // between the last sealed window and discovery were never consumed here.
    // Initial discovery after a restart is the service resuming its symbols,
    // not a new symbol arriving mid-run; marking that as an open gap would
    // hold finality (and readiness) until an external repair that a
    // discovery-only deployment does not have.
    if !bootstrap && sealed_through_us > 0 && lease.load(Ordering::Acquire) {
        let end = now_us();
        if sealed_through_us < end {
            if let Err(error) = state::append_gap(
                store,
                &symbol,
                sealed_through_us,
                end,
                true,
                None,
                state::GAP_REASON_FEED,
                "symbol discovered after history started",
            )
            .await
            {
                tracing::warn!(%error, %symbol, "dynamic discovery gap record failed");
            }
            writer.open_gaps.entry(symbol.clone()).or_default().insert((
                None,
                sealed_through_us,
                end,
            ));
            writer.durable_gap_symbols.insert(symbol.clone());
            has_open_gap = true;
        }
    }
    let owned = lease.load(Ordering::Acquire);
    status.seed(
        &symbol,
        HistorySymbolStatus {
            observed_watermark_us: sealed_through_us,
            durable_sealed_through_us: sealed_through_us,
            observed_cursor: replay_cursor,
            durable_cursor: replay_cursor,
            recovery_target_cursor: (replay_cursor < cursor).then_some(cursor),
            pending_rows: 0,
            blocked_windows: 0,
            input_incomplete: has_open_gap,
            lagging: replay_cursor < cursor || has_open_gap || !owned,
            authoritative_finality: owned
                && replay_cursor >= cursor
                && !has_open_gap
                && sealed_through_us > 0,
        },
    );
    // A newly added symbol must verify its durable fence before its first
    // write; the next checkpoint also forces this structural state row.
    writer.fence_recheck.insert(symbol.clone());
    writer.checkpoint_dirty.insert(symbol.clone());
    specs.insert(symbol.clone(), spec);
    owns.insert(symbol.clone(), lease);
    shared.insert(symbol, symbol_shared);
    Ok(())
}

/// Flushes and drops one symbol's writer state on retirement.
#[allow(clippy::too_many_arguments)]
async fn remove_symbol_state(
    writer: &mut WriterState,
    store: &HistoryStore,
    specs: &mut HashMap<String, SymbolSpec>,
    owns: &mut HashMap<String, Arc<AtomicBool>>,
    shared: &mut HashMap<String, Arc<Mutex<SharedState>>>,
    status: &HistoryStatus,
    merge_locks: &super::MergeLocks,
    stats: &Arc<Stats>,
    registry: &Arc<Mutex<Registry>>,
    seal_lag_us: u64,
    epoch: &str,
    batch_rows: usize,
    symbol: &str,
) {
    let keys: Vec<PendingKey> = writer
        .pending
        .keys()
        .filter(|key| key.0 == symbol)
        .cloned()
        .collect();
    for key in keys {
        if owns
            .get(symbol)
            .is_some_and(|flag| flag.load(Ordering::Acquire))
        {
            let fence_checks = writer.fence_recheck.contains(symbol);
            flush_one(
                store,
                &key,
                writer,
                merge_locks,
                owns,
                shared,
                registry,
                stats,
                specs,
                batch_rows,
                fence_checks,
            )
            .await;
        }
    }
    // Persist the final durable cursor while the builder still exists.
    writer
        .checkpoint(store, owns, stats, seal_lag_us, epoch, status, true)
        .await;
    writer.builders.remove(symbol);
    writer.cursors.remove(symbol);
    writer.revisions.remove(symbol);
    writer.first_ts.remove(symbol);
    writer.repair_floor_seq.remove(symbol);
    writer.repair_floor_at_us.remove(symbol);
    writer.recovery_targets.remove(symbol);
    writer.gap_probe_at.remove(symbol);
    writer.lagging_notified.remove(symbol);
    writer.pending.retain(|key, _| key.0 != symbol);
    writer.pending_since.retain(|key, _| key.0 != symbol);
    writer.checkpoint_dirty.remove(symbol);
    writer.failed_flushes.retain(|key| key.0 != symbol);
    writer.blocked_windows.retain(|key, _| key.0 != symbol);
    writer.retry_blocked.retain(|key, _| key.0 != symbol);
    writer.recovery_windows.retain(|key, _| key.0 != symbol);
    writer.rewind_windows.retain(|key, _| key.0 != symbol);
    writer.last_written_state.remove(symbol);
    writer.open_gaps.remove(symbol);
    writer.durable_gap_symbols.remove(symbol);
    writer.gap_repair_pending.remove(symbol);
    writer.incomplete_symbols.remove(symbol);
    writer.incomplete_at.remove(symbol);
    writer.loss_gap_at.remove(symbol);
    writer.observed_dropped_events.remove(symbol);
    writer.fence_recheck.remove(symbol);
    writer.fenced.remove(symbol);
    writer.persisted.watermarks.remove(symbol);
    writer.persisted.cursors.retain(|key, _| key.0 != symbol);
    writer
        .persisted
        .latest_bars
        .retain(|key, _| key.0 != symbol);
    status.remove(symbol);
    specs.remove(symbol);
    owns.remove(symbol);
    shared.remove(symbol);
    stats.forget_history_drops(symbol);
    merge_locks.release(symbol);
}

#[derive(Default)]
struct WriterState {
    /// Shared writer progress, updated immediately for blocked-window changes
    /// and recomputed authoritatively at each checkpoint.
    status: HistoryStatus,
    /// Monotonic storage fence allocated at startup. It is written into every
    /// `bar_state` row and checked before/after every bar upsert.
    fence: u64,
    /// How far back `GET /bars?since=` can repair.
    repair_window_us: u64,
    /// Re-append open gap notices at this cadence so `KEEP` cannot expire a
    /// notice that still describes a hole.
    gap_refresh: Duration,
    last_gap_refresh: Option<Instant>,
    /// Last computed repair floor and the cutoff it was computed for. The
    /// floor is one MAX(seq) per materialized interval, refreshed at most once
    /// per minute.
    repair_floor_seq: HashMap<String, u64>,
    repair_floor_at_us: HashMap<String, u64>,
    /// Symbols that lost the writer lease while a flush was in flight (or
    /// observed a higher durable fence). They stay fenced until the supervised
    /// process restarts and rebuilds state from TDengine.
    fenced: HashSet<String>,
    /// Symbols whose Lease ownership was absent at a checkpoint or mid-flush.
    /// They must verify the durable fence once ownership returns before
    /// publishing another state row or upsert, since another writer may have
    /// taken over during the pause.
    fence_recheck: HashSet<String>,
    /// Lease renewal/ownership uncertainty counter and last observed value.
    /// Any advance marks every symbol for a fence recheck before its next
    /// write, preserving split-brain protection on renewal failures.
    lease_uncertain: Option<Arc<AtomicU64>>,
    observed_lease_uncertain: u64,
    /// Structural state changes (gaps, revisions, recovery, lease/fence) that
    /// require a `bar_state` checkpoint on the next pass instead of waiting
    /// for the routine cadence.
    checkpoint_dirty: HashSet<String>,
    /// Last routine/final checkpoint pass, used to throttle steady-state
    /// `bar_state` inserts while bars are already durable.
    last_checkpoint_at: Option<Instant>,
    /// Configured 1s micro-batch delay and routine checkpoint cadence.
    flush_delay: Duration,
    checkpoint_interval: Duration,
    /// Earliest pending arrival per interval key, for bounded batching.
    pending_since: HashMap<PendingKey, Instant>,
    /// Last periodic 1s batch boundary.
    last_fast_flush: Option<Instant>,
    /// Supervises the critical writer task; fencing requests a clean process
    /// restart because in-memory state must be rebuilt from durable rows.
    task_health: Option<Arc<TaskHealth>>,
    builders: HashMap<String, Builder>,
    cursors: HashMap<String, Cursor>,
    revisions: HashMap<String, u64>,
    first_ts: HashMap<String, u64>,
    pending: HashMap<PendingKey, PendingRows>,
    /// Explicit `flush_one` failures consumed by checkpointing.
    failed_flushes: HashSet<PendingKey>,
    persisted: PersistedHistory,
    /// A row whose exact inputs were unavailable must never be overwritten by
    /// a later partial aggregate. Every independent window is retained until
    /// an exact replacement is durably written.
    blocked_windows: HashMap<PendingKey, BTreeMap<u64, Cursor>>,
    /// Windows blocked only because the store lookup or revision audit failed
    /// while TDengine was unavailable. They are retried from the trade spool
    /// once the store recovers, even if no later trade arrives for the symbol.
    retry_blocked: HashMap<PendingKey, BTreeMap<u64, Cursor>>,
    /// Startup found `bar_state` ahead of at least one materialized interval.
    /// Finality stays held until source replay reaches this cursor.
    recovery_targets: HashMap<String, Cursor>,
    /// An interval had no row at all. Its first required window must be
    /// reconstructed exactly; merely observing a later cursor is not recovery.
    recovery_windows: HashMap<PendingKey, u64>,
    /// Durable open gap ranges, loaded at startup and maintained as this
    /// writer opens and closes them. A range exactly one materialized window
    /// wide is a local repair candidate and is closed when that exact window
    /// is durably rewritten. Any other range records lost inputs and only an
    /// explicit external repair may close it.
    open_gaps: HashMap<String, BTreeSet<GapKey>>,
    /// Last state row written per symbol, so an idle symbol does not append a
    /// new `bar_state` row every second.
    last_written_state: HashMap<String, StateFingerprint>,
    /// Cursor for bounded closed-gap retention pruning.
    gap_prune_cursor: usize,
    last_gap_prune: Option<Instant>,
    /// Windows dropped from the in-memory pending map during an outage. They
    /// are re-derived exactly from the trade spool once the store recovers.
    rewind_windows: HashMap<PendingKey, BTreeMap<u64, Cursor>>,
    /// Last observed per-symbol tap drop counter. A newer drop means a trade
    /// never reached this writer, so that symbol's event-time completeness is
    /// unknown.
    observed_dropped_events: HashMap<String, u64>,
    /// The event watermark at which each symbol first lost input continuity.
    /// The durable loss gap starts here, not at the (older) persisted
    /// watermark.
    incomplete_at: HashMap<String, u64>,
    /// Loss watermark already persisted as an open gap, so repeated
    /// checkpoints do not append duplicate rows.
    loss_gap_at: HashMap<String, u64>,
    /// A source loss/gap invalidates event-time completeness until a fresh
    /// process replays from the durable cursor or an explicit repair closes
    /// the durable gap.
    incomplete_symbols: HashSet<String>,
    /// Open gap notices found at startup. Unlike a live source loss these can
    /// clear after the missing interval/frontier is durably repaired.
    durable_gap_symbols: HashSet<String>,
    /// A startup gap may clear only after an ordered replay or an exact
    /// interval/frontier repair proves the missing inputs were rebuilt.
    gap_repair_pending: HashSet<String>,
    /// Rate-limits durable-gap reconciliation while an open gap is held.
    gap_probe_at: HashMap<String, Instant>,
    /// Symbols already logged as lagging, so the transition is reported once.
    lagging_notified: HashSet<String>,
}

impl WriterState {
    fn queue_row(&mut self, symbol: &str, interval_ms: u64, row: BarRow) {
        let key = (symbol.to_string(), interval_ms);
        let entry = self.pending.entry(key.clone()).or_default();
        if entry.is_empty() {
            self.pending_since.insert(key.clone(), Instant::now());
        }
        entry.insert(row.ts_us, row);
    }

    fn is_fenced(&self, symbol: &str) -> bool {
        self.fenced.contains(symbol)
    }

    /// Marks every symbol for fence verification when the Lease manager
    /// reports a renewal failure/loss or renewed ownership.
    fn sync_lease_uncertainty(&mut self) {
        let Some(counter) = &self.lease_uncertain else {
            return;
        };
        let current = counter.load(Ordering::Acquire);
        if current == self.observed_lease_uncertain {
            return;
        }
        self.observed_lease_uncertain = current;
        for symbol in self.builders.keys() {
            self.fence_recheck.insert(symbol.clone());
            self.checkpoint_dirty.insert(symbol.clone());
        }
    }

    /// Whether one pending interval key is due for flushing. 1m/5m rows keep
    /// their normal tick/boundary schedule; healthy 1s rows accumulate for a
    /// bounded micro-batch delay. Retry/repair keys flush immediately.
    fn flush_key_due(&self, key: &PendingKey, now: Instant, fast_due: bool) -> bool {
        if key.1 != SEC_MS || self.flush_delay.is_zero() || fast_due {
            return true;
        }
        if self.failed_flushes.contains(key) {
            return true;
        }
        self.pending_since
            .get(key)
            .is_some_and(|at| now.saturating_duration_since(*at) >= self.flush_delay)
    }

    /// Drops all local work for a symbol that lost the writer lease or saw a
    /// higher durable fence. It must not resume from in-memory builders: a
    /// restart re-reads `bar_state`, the latest interval rows and the spool.
    fn fence_out(&mut self, symbol: &str, reason: &str) {
        if !self.fenced.insert(symbol.to_string()) {
            return;
        }
        self.fence_recheck.remove(symbol);
        self.checkpoint_dirty.remove(symbol);
        self.pending.retain(|key, _| key.0 != symbol);
        self.pending_since.retain(|key, _| key.0 != symbol);
        self.failed_flushes.retain(|key| key.0 != symbol);
        self.blocked_windows.retain(|key, _| key.0 != symbol);
        self.retry_blocked.retain(|key, _| key.0 != symbol);
        self.recovery_targets.remove(symbol);
        self.recovery_windows.retain(|key, _| key.0 != symbol);
        self.rewind_windows.retain(|key, _| key.0 != symbol);
        self.last_written_state.remove(symbol);
        self.incomplete_at.remove(symbol);
        self.incomplete_symbols.remove(symbol);
        self.loss_gap_at.remove(symbol);
        self.gap_repair_pending.remove(symbol);
        let mut status = self
            .status
            .snapshot()
            .get(symbol)
            .cloned()
            .unwrap_or_default();
        status.pending_rows = 0;
        status.blocked_windows = 0;
        status.input_incomplete = true;
        status.lagging = true;
        status.authoritative_finality = false;
        self.status.update(symbol, status);
        tracing::error!(
            %symbol,
            reason,
            "history writer fenced; restarting to rebuild from durable rows"
        );
        if let Some(health) = &self.task_health {
            health.fail(
                "history-writer",
                format!("history writer fenced for {symbol}: {reason}"),
            );
        }
    }

    /// Mark one window as blocked by a row whose exact inputs are unavailable.
    /// Returns whether this is a newly blocked window so the shared status can
    /// be adjusted without waiting for the next checkpoint.
    fn block_window(&mut self, key: &PendingKey, window_us: u64, cursor: Cursor) -> bool {
        match self
            .blocked_windows
            .entry(key.clone())
            .or_default()
            .entry(window_us)
        {
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                let current = entry.get_mut();
                *current = (*current).min(cursor);
                false
            }
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(cursor);
                true
            }
        }
    }

    fn block_row(&mut self, key: &PendingKey, row: &BarRow) -> bool {
        self.block_window(
            key,
            row.ts_us,
            row_cursor(row).unwrap_or((u64::MAX, u32::MAX)),
        )
    }

    /// Removes a window from the transient-failure retry set once a revision
    /// succeeds or proves the remaining block is not a store failure.
    fn clear_retry_blocked(&mut self, key: &PendingKey, window_us: u64) {
        let empty = if let Some(windows) = self.retry_blocked.get_mut(key) {
            windows.remove(&window_us);
            windows.is_empty()
        } else {
            false
        };
        if empty {
            self.retry_blocked.remove(key);
        }
    }

    /// Evicts the oldest pending rows when an outage lets a key grow past the
    /// in-memory bound, recording them for exact spool re-derivation instead of
    /// losing them silently.
    fn cap_pending_for_rewind(&mut self, stats: &Arc<Stats>) {
        let keys: Vec<PendingKey> = self
            .pending
            .iter()
            .filter(|(_, rows)| rows.len() > MAX_PENDING_ROWS)
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys {
            let overflow: Vec<BarRow> = {
                let Some(rows) = self.pending.get_mut(&key) else {
                    continue;
                };
                let mut dropped = Vec::new();
                while rows.len() > MAX_PENDING_ROWS {
                    if let Some((_, row)) = rows.pop_first() {
                        dropped.push(row);
                    }
                }
                dropped
            };
            for row in &overflow {
                if self.block_row(&key, row) {
                    self.status.adjust_blocked(&key.0, 1);
                }
                let cursor = row_cursor(row).unwrap_or((u64::MAX, u32::MAX));
                self.rewind_windows
                    .entry(key.clone())
                    .or_default()
                    .entry(row.ts_us)
                    .or_insert(cursor);
            }
            stats
                .history_dropped_rows
                .fetch_add(overflow.len() as u64, Ordering::Relaxed);
        }
    }

    /// Reconciles a bounded batch of durable gap tables per checkpoint. Rather
    /// than querying every symbol's full `bar_gaps_<symbol>` table each tick,
    /// at most `GAP_RECONCILE_BATCH` symbols are probed, each through the
    /// bounded paginated loader in `state`.
    async fn reconcile_open_gaps(&mut self, store: &HistoryStore) {
        if !store.available() {
            return;
        }
        let now = Instant::now();
        let mut due: Vec<String> =
            self.durable_gap_symbols
                .iter()
                .filter(|symbol| {
                    self.gap_repair_pending.contains(*symbol)
                        || self.gap_probe_at.get(*symbol).is_none_or(|at| {
                            now.saturating_duration_since(*at) >= GAP_PROBE_INTERVAL
                        })
                })
                .cloned()
                .collect();
        due.sort();
        due.truncate(GAP_RECONCILE_BATCH);
        for symbol in due {
            self.gap_probe_at.insert(symbol.clone(), now);
            self.gap_repair_pending.remove(&symbol);
            match state::load_gaps(store, &symbol).await {
                Ok(gaps) => {
                    self.checkpoint_dirty.insert(symbol.clone());
                    let open: BTreeSet<GapKey> = gaps
                        .into_iter()
                        .filter(|gap| gap.open)
                        .map(|gap| (gap.interval_ms, gap.start_us, gap.end_us))
                        .collect();
                    if open.is_empty() {
                        self.durable_gap_symbols.remove(&symbol);
                        self.gap_repair_pending.remove(&symbol);
                        self.open_gaps.remove(&symbol);
                        // An externally closed gap also clears the live loss it
                        // recorded, but only when that loss was already
                        // persisted. A newer, unpersisted loss must keep
                        // finality held even when an older gap closes.
                        let loss_repaired = match (
                            self.incomplete_at.get(&symbol),
                            self.loss_gap_at.get(&symbol),
                        ) {
                            (Some(at), Some(persisted)) => persisted >= at,
                            (Some(_), None) => false,
                            (None, _) => true,
                        };
                        if loss_repaired {
                            self.incomplete_symbols.remove(&symbol);
                            self.incomplete_at.remove(&symbol);
                            self.loss_gap_at.remove(&symbol);
                        }
                    } else {
                        self.open_gaps.insert(symbol.clone(), open);
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, %symbol, "history gap reconciliation failed");
                    if !store.available() {
                        break;
                    }
                }
            }
        }
    }

    /// Re-derives windows that were evicted from the in-memory pending map
    /// during a TDengine outage from the durable trade spool. Bounded per tick.
    async fn recover_rewind_windows(
        &mut self,
        store: &HistoryStore,
        spool: &mpsc::Sender<SpoolCommand>,
        stats: &Arc<Stats>,
        owns: &HashMap<String, Arc<AtomicBool>>,
    ) {
        if !store.available() || self.rewind_windows.is_empty() {
            return;
        }
        let mut batch: Vec<(PendingKey, u64, Cursor)> = self
            .rewind_windows
            .iter()
            .filter(|(key, _)| {
                owns.get(&key.0)
                    .is_some_and(|flag| flag.load(Ordering::Acquire))
            })
            .flat_map(|(key, windows)| {
                windows
                    .iter()
                    .map(move |(window, cursor)| (key.clone(), *window, *cursor))
            })
            .collect();
        batch.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        batch.truncate(REWIND_BATCH);
        for (key, window, cursor) in batch {
            let symbol = key.0.clone();
            let interval_ms = key.1;
            self.checkpoint_dirty.insert(symbol.clone());
            self.revise_window(store, spool, &symbol, interval_ms, window, cursor, stats)
                .await;
            if let Some(windows) = self.rewind_windows.get_mut(&key) {
                windows.remove(&window);
                if windows.is_empty() {
                    self.rewind_windows.remove(&key);
                }
            }
            if !store.available() {
                break;
            }
        }
    }

    /// Retries windows that a transient store failure blocked. A past window
    /// with no later trade would otherwise never be revisited, holding finality
    /// forever after TDengine recovers. Successful revisions queue the exact
    /// row for the next flush, which clears the blocked entry.
    async fn recover_blocked_windows(
        &mut self,
        store: &HistoryStore,
        spool: &mpsc::Sender<SpoolCommand>,
        stats: &Arc<Stats>,
        owns: &HashMap<String, Arc<AtomicBool>>,
    ) {
        if !store.available() || self.retry_blocked.is_empty() {
            return;
        }
        let mut batch: Vec<(PendingKey, u64, Cursor)> = self
            .retry_blocked
            .iter()
            .filter(|(key, _)| {
                owns.get(&key.0)
                    .is_some_and(|flag| flag.load(Ordering::Acquire))
            })
            .flat_map(|(key, windows)| {
                windows
                    .iter()
                    .map(move |(window, cursor)| (key.clone(), *window, *cursor))
            })
            .collect();
        batch.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        batch.truncate(REWIND_BATCH);
        for (key, window, cursor) in batch {
            let symbol = key.0.clone();
            let interval_ms = key.1;
            self.revise_window(store, spool, &symbol, interval_ms, window, cursor, stats)
                .await;
            if !store.available() {
                break;
            }
        }
    }

    /// Bounded maintenance: prune closed gap audit rows older than the
    /// configured retention. `bar_state` compaction runs in its own periodic
    /// maintenance task so a large delete cannot stall trade intake.
    async fn prune_gap_storage(
        &mut self,
        store: &HistoryStore,
        symbols: &[String],
        owns: &HashMap<String, Arc<AtomicBool>>,
    ) {
        if symbols.is_empty() || !store.available() {
            return;
        }
        let gap_interval = Duration::from_secs(86_400);
        if self
            .last_gap_prune
            .is_none_or(|at| at.elapsed() >= gap_interval)
        {
            // Refresh open gaps first so retention cannot drop the only open
            // notice for a symbol; symbols whose open set is non-empty skip
            // deletion of their old rows below.
            let cutoff_us =
                now_us().saturating_sub(store.gap_retention_days().saturating_mul(86_400_000_000));
            let start = self.gap_prune_cursor.min(symbols.len() - 1);
            let end = (start + GAP_PRUNE_BATCH).min(symbols.len());
            for symbol in &symbols[start..end] {
                if !store.available() {
                    break;
                }
                if !owns
                    .get(symbol)
                    .is_some_and(|flag| flag.load(Ordering::Acquire))
                {
                    continue;
                }
                if self
                    .open_gaps
                    .get(symbol)
                    .is_some_and(|gaps| !gaps.is_empty())
                {
                    continue;
                }
                match state::prune_gaps_before(store, symbol, cutoff_us).await {
                    Ok(()) => {}
                    Err(error) => {
                        tracing::warn!(%error, %symbol, "bar_gaps retention prune failed");
                        if !store.available() {
                            break;
                        }
                    }
                }
            }
            if end >= symbols.len() {
                self.gap_prune_cursor = 0;
                self.last_gap_prune = Some(Instant::now());
            } else {
                self.gap_prune_cursor = end;
            }
        }
    }

    async fn ingest(
        &mut self,
        trade: HistoryTrade,
        store: &HistoryStore,
        spool: &mpsc::Sender<SpoolCommand>,
        stats: &Arc<Stats>,
        owns: &HashMap<String, Arc<AtomicBool>>,
    ) {
        let symbol = trade.symbol.clone();
        let position = (trade.log_index, trade.ordinal);
        if self.is_fenced(&symbol) {
            return;
        }
        // A standby replica keeps its builder and spool warm, but must not
        // mutate TDengine (revision lookups/gap rows) until it owns the Lease.
        let owned = owns
            .get(&symbol)
            .is_some_and(|flag| flag.load(Ordering::Acquire));
        let Some(builder) = self.builders.get_mut(&symbol) else {
            return;
        };
        let previous = self.cursors.get(&symbol).copied().unwrap_or((0, 0));
        if position <= previous {
            return; // replayed live frame
        }
        // A gap between trade positions is *not* evidence of lost frames:
        // `log_index` is the Raft entry index, and entries that produce no
        // fills (cancels, config, rest-only batches) legitimately sit between
        // trades. Input loss is signalled by the engine's GAP frame, a typed
        // source error, or a dropped tap event, never by adjacency here.
        self.cursors.insert(symbol.clone(), position);
        let ts_us = trade.ts_ms.saturating_mul(1_000);
        self.first_ts
            .entry(symbol.clone())
            .and_modify(|value| {
                if *value == 0 {
                    *value = ts_us;
                }
            })
            .or_insert(ts_us);

        let late = builder.is_late(trade.ts_ms);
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
            if owned {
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
                if owned {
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
                }
            } else if !self
                .blocked_windows
                .get(&key)
                .is_some_and(|windows| windows.contains_key(&row.ts_us))
            {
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
        self.checkpoint_dirty.insert(symbol.to_string());
        let key = (symbol.to_string(), interval_ms);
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
            self.clear_retry_blocked(&key, window_us);
            self.queue_row(symbol, interval_ms, old.clone());
            return;
        }
        if let Some(old) = &existing
            && row_cursor(old).is_some_and(|cursor| cursor > position)
        {
            // A partially persisted interval can already contain a later
            // replay position. Wait for replay to reach it instead of publishing
            // a partial prefix over the stored row.
            self.clear_retry_blocked(&key, window_us);
            return;
        }
        if let Some(old) = &existing
            && !inputs_cover_existing(old, interval_ms, &trades)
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
        self.clear_retry_blocked(&key, window_us);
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
        self.checkpoint_dirty.insert(key.0.clone());
        if let Some(pending) = self.pending.get_mut(key) {
            pending.remove(&window_us);
        }
        if self.block_window(key, window_us, position) {
            self.status.adjust_blocked(&key.0, 1);
        }
        if block_reason_retryable(reason) {
            self.retry_blocked
                .entry(key.clone())
                .or_default()
                .entry(window_us)
                .and_modify(|cursor| *cursor = (*cursor).min(position))
                .or_insert(position);
        } else {
            self.clear_retry_blocked(key, window_us);
        }
        let width_us = interval_ms.saturating_mul(1_000);
        let range = (window_us, window_us.saturating_add(width_us));
        // A blocked window is retried on every later input so an exact replay
        // can heal it. Only the first retry that finds the durable range still
        // open needs to append another row; otherwise a burst of late trades
        // would grow the append-only gap table with identical rows.
        if self
            .open_gaps
            .get(&key.0)
            .is_some_and(|gaps| has_open_gap(gaps, interval_ms, range.0, range.1))
        {
            tracing::warn!(
                symbol = %key.0,
                interval_ms,
                window_us,
                reason,
                "late-window revision blocked; stored row left unchanged"
            );
            return;
        }
        if let Err(error) = state::append_gap(
            store,
            &key.0,
            range.0,
            range.1,
            true,
            Some(interval_ms),
            state::GAP_REASON_LOCAL,
            reason,
        )
        .await
        {
            tracing::warn!(%error, symbol = %key.0, interval_ms, "late-window gap record failed");
        } else {
            stats.history_gaps_detected.fetch_add(1, Ordering::Relaxed);
            self.open_gaps.entry(key.0.clone()).or_default().insert((
                Some(interval_ms),
                range.0,
                range.1,
            ));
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
        status: &HistoryStatus,
        force: bool,
    ) {
        let mut symbols: Vec<_> = self.builders.keys().cloned().collect();
        symbols.sort();
        let now = Instant::now();
        let store_available = store.available();
        let cadence_due = self.checkpoint_interval.is_zero()
            || self
                .last_checkpoint_at
                .is_none_or(|at| now.saturating_duration_since(at) >= self.checkpoint_interval);
        let mut repair_floor_budget = REPAIR_FLOOR_BATCH;
        for symbol in symbols {
            self.sync_lease_uncertainty();
            if self.is_fenced(&symbol) {
                continue;
            }
            if !owns
                .get(&symbol)
                .is_some_and(|flag| flag.load(Ordering::Acquire))
            {
                // Record the pause even while TDengine is unavailable; when
                // ownership returns, the next state write must recheck the
                // durable fence in case another writer advanced it.
                self.fence_recheck.insert(symbol.clone());
                self.checkpoint_dirty.insert(symbol.clone());
                continue;
            }
            let observed = self.cursors.get(&symbol).copied().unwrap_or((0, 0));
            let mut durable = observed;
            let mut lagging = !store_available;
            let mut unsafe_floor: Option<u64> = None;
            let mut pending_rows = 0usize;
            let mut blocked = 0usize;
            for interval_ms in INTERVALS {
                let key = (symbol.clone(), interval_ms);
                durable = durable.min(self.persisted.cursors.get(&key).copied().unwrap_or((0, 0)));
                if let Some(windows) = self.blocked_windows.get(&key) {
                    blocked += windows.len();
                    lagging = true;
                    if let Some(cursor) = windows.values().copied().min() {
                        durable = durable.min(cursor);
                    }
                    if let Some(window) = windows.keys().next().copied() {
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
            let recovery_target = self.recovery_targets.get(&symbol).copied();
            let recovery_windows: Vec<(PendingKey, u64)> = self
                .recovery_windows
                .iter()
                .filter(|(key, _)| key.0 == symbol)
                .map(|(key, window)| (key.clone(), *window))
                .collect();
            let recovery_pending = recovery_target.is_some_and(|target| observed < target)
                || !recovery_windows.is_empty();
            if recovery_pending {
                lagging = true;
                // A missing interval has no safe row boundary at all. Otherwise
                // the oldest actual interval row is the first window that may
                // need re-derivation.
                for interval_ms in INTERVALS {
                    let key = (symbol.clone(), interval_ms);
                    let floor = self
                        .persisted
                        .latest_bars
                        .get(&key)
                        .map_or(0, |row| row.ts_us);
                    unsafe_floor = Some(unsafe_floor.map_or(floor, |v| v.min(floor)));
                }
                for (_, window) in &recovery_windows {
                    unsafe_floor = Some(unsafe_floor.map_or(*window, |v| v.min(*window)));
                }
            }
            lagging |= durable < observed;
            let builder = &self.builders[&symbol];
            let observed_watermark_us = builder.event_watermark_us();
            let candidate_watermark = observed_watermark_us.saturating_sub(seal_lag_us);
            let current_watermark = self.persisted.watermarks.get(&symbol).copied().unwrap_or(0);
            let dropped_events = stats.history_dropped_for(&symbol);
            let seen_dropped = self
                .observed_dropped_events
                .entry(symbol.clone())
                .or_insert(0);
            if dropped_events > *seen_dropped {
                *seen_dropped = dropped_events;
                self.checkpoint_dirty.insert(symbol.clone());
                self.incomplete_symbols.insert(symbol.clone());
                self.incomplete_at
                    .entry(symbol.clone())
                    .or_insert(observed_watermark_us);
            }

            // A live loss is durable only once its open gap is written. The
            // gap starts at the event watermark where continuity was lost, so
            // a restart cannot mistake the replay tail for complete input.
            if store_available
                && owns
                    .get(&symbol)
                    .is_some_and(|flag| flag.load(Ordering::Acquire))
                && let Some(loss_at) = self.incomplete_at.get(&symbol).copied()
                && self
                    .loss_gap_at
                    .get(&symbol)
                    .is_none_or(|persisted| *persisted < loss_at)
            {
                let end = loss_range_end(loss_at, candidate_watermark);
                match state::append_gap(
                    store,
                    &symbol,
                    loss_at,
                    end,
                    true,
                    None,
                    state::GAP_REASON_FEED,
                    "feed input lost",
                )
                .await
                {
                    Ok(()) => {
                        self.checkpoint_dirty.insert(symbol.clone());
                        self.loss_gap_at.insert(symbol.clone(), loss_at);
                        self.durable_gap_symbols.insert(symbol.clone());
                        self.open_gaps
                            .entry(symbol.clone())
                            .or_default()
                            .insert((None, loss_at, end));
                        stats.history_gaps_detected.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(error) => {
                        tracing::warn!(%error, %symbol, "history loss gap record failed");
                    }
                }
            }

            let input_incomplete = self.incomplete_symbols.contains(&symbol)
                || self.durable_gap_symbols.contains(&symbol);
            if input_incomplete {
                lagging = true;
                unsafe_floor = Some(current_watermark.saturating_add(1));
            }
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

            let failed_flushes = INTERVALS
                .iter()
                .any(|interval| self.failed_flushes.contains(&(symbol.clone(), *interval)));
            let warn_lagging = lagging_needs_warning(
                store_available,
                input_incomplete,
                blocked,
                recovery_pending,
                pending_rows,
                failed_flushes,
            );
            if lagging && warn_lagging {
                if self.lagging_notified.insert(symbol.clone()) {
                    tracing::warn!(
                        %symbol,
                        observed_log = observed.0,
                        observed_ord = observed.1,
                        durable_log = durable.0,
                        durable_ord = durable.1,
                        pending_rows,
                        blocked_windows = blocked,
                        input_incomplete,
                        sealed_through_us,
                        "history durable frontier lagging; finality held"
                    );
                }
            } else if !lagging || !warn_lagging {
                self.lagging_notified.remove(&symbol);
            }

            let repair_cutoff = sealed_through_us.saturating_sub(self.repair_window_us);
            let floor_at = self.repair_floor_at_us.get(&symbol).copied().unwrap_or(0);
            if store_available
                && repair_floor_budget > 0
                && repair_cutoff.saturating_sub(floor_at) >= REPAIR_FLOOR_REFRESH_US
            {
                repair_floor_budget -= 1;
                match store.repair_floor_seq(&symbol, repair_cutoff).await {
                    Ok(computed) => {
                        let floor = self
                            .repair_floor_seq
                            .get(&symbol)
                            .copied()
                            .unwrap_or(0)
                            .max(computed);
                        self.repair_floor_seq.insert(symbol.clone(), floor);
                        self.repair_floor_at_us
                            .insert(symbol.clone(), repair_cutoff);
                    }
                    Err(error) => {
                        tracing::warn!(%error, %symbol, "repair floor query failed; keeping prior floor");
                    }
                }
            }
            let repair_floor_seq = self.repair_floor_seq.get(&symbol).copied().unwrap_or(0);

            let mut progress = HistorySymbolStatus {
                observed_watermark_us,
                durable_sealed_through_us: current_watermark,
                observed_cursor: observed,
                durable_cursor: durable,
                recovery_target_cursor: recovery_target,
                pending_rows,
                blocked_windows: blocked,
                input_incomplete,
                lagging,
                authoritative_finality: !lagging,
            };
            if !store_available {
                progress.lagging = true;
                progress.authoritative_finality = false;
                status.update(&symbol, progress);
                continue;
            }
            let fingerprint = StateFingerprint {
                sealed_through_us,
                first_ts_us: self.first_ts.get(&symbol).copied().unwrap_or(0),
                revision: self.revisions.get(&symbol).copied().unwrap_or(0),
                repair_floor_seq,
                last_log: durable.0,
                last_ord: durable.1,
                fence: self.fence,
            };
            if !owns
                .get(&symbol)
                .is_some_and(|flag| flag.load(Ordering::Acquire))
            {
                self.fence_recheck.insert(symbol.clone());
                self.checkpoint_dirty.insert(symbol.clone());
                progress.lagging = true;
                progress.authoritative_finality = false;
                status.update(&symbol, progress);
                continue;
            }
            if self.fence_recheck.contains(&symbol) {
                match store.fence_check(&symbol, self.fence).await {
                    Ok(()) => {
                        self.fence_recheck.remove(&symbol);
                    }
                    Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                        self.fence_out(&symbol, "stale storage fence after lease pause");
                        continue;
                    }
                    Err(error) => {
                        tracing::warn!(
                            %error,
                            %symbol,
                            "history fence recheck failed; holding state write"
                        );
                        self.checkpoint_dirty.insert(symbol.clone());
                        progress.lagging = true;
                        progress.authoritative_finality = false;
                        status.update(&symbol, progress);
                        continue;
                    }
                }
            }
            let recovery_completing =
                !lagging && recovery_target.is_some_and(|target| observed >= target);
            let dirty = self.checkpoint_dirty.contains(&symbol) || recovery_completing;
            let previous = self.last_written_state.get(&symbol);
            if checkpoint_should_write(force, dirty, previous, &fingerprint, cadence_due) {
                if let Err(error) = state::write_state(
                    store,
                    &symbol,
                    sealed_through_us,
                    fingerprint.first_ts_us,
                    fingerprint.revision,
                    repair_floor_seq,
                    durable.0,
                    durable.1,
                    epoch,
                    self.fence,
                )
                .await
                {
                    tracing::warn!(%error, %symbol, "bar_state write failed");
                    self.checkpoint_dirty.insert(symbol.clone());
                    progress.lagging = true;
                    progress.authoritative_finality = false;
                    status.update(&symbol, progress);
                    continue;
                }
                self.last_written_state.insert(symbol.clone(), fingerprint);
                self.checkpoint_dirty.remove(&symbol);
            }
            self.persisted
                .watermarks
                .insert(symbol.clone(), sealed_through_us);
            progress.durable_sealed_through_us = sealed_through_us;
            status.update(&symbol, progress.clone());

            if recovery_completing {
                self.recovery_targets.remove(&symbol);
                progress.recovery_target_cursor = None;
                status.update(&symbol, progress.clone());
            }
        }
        if store_available && (force || cadence_due) {
            self.last_checkpoint_at = Some(now);
        }
        let snapshot = status.snapshot();
        stats.history_lagging_symbols.store(
            snapshot.values().filter(|value| value.lagging).count() as u64,
            Ordering::Relaxed,
        );
        stats.history_blocked_windows.store(
            snapshot
                .values()
                .map(|value| value.blocked_windows as u64)
                .sum(),
            Ordering::Relaxed,
        );
        stats.history_pending_rows.store(
            snapshot
                .values()
                .map(|value| value.pending_rows as u64)
                .sum(),
            Ordering::Relaxed,
        );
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

/// Block reasons caused by a store outage rather than missing or mismatched
/// inputs. Only these are retried automatically once the store recovers.
fn block_reason_retryable(reason: &str) -> bool {
    matches!(reason, "revision lookup failed" | "revision audit failed")
}

/// Chooses the listing timestamp used for pre-listing/expired classification.
///
/// The checkpoint can be missing (`0`) or later than the actual oldest bar
/// when an older writer seeded it from its first observed trade. In both cases
/// the stored bar is authoritative. A checkpoint that is older than the oldest
/// retained row is kept: retention may have purged newer evidence, but the
/// symbol's listing time did not move forward.
fn reconcile_first_ts(state_first_ts: u64, earliest_bar_ts: Option<u64>) -> u64 {
    match earliest_bar_ts {
        Some(actual) if state_first_ts == 0 || state_first_ts > actual => actual,
        _ => state_first_ts,
    }
}

/// Largest cursor strictly before `cursor`, used to keep replay from skipping a
/// blocked window. Log positions are lexicographic `(log_index, ordinal)`.
///
/// `last_ord` is a TDengine `INT`, so the returned ordinal must stay within
/// `i32::MAX`; a saturating `u32::MAX` would make the persisted `bar_state`
/// row unreadable and fail its write.
fn cursor_before(cursor: Cursor) -> Cursor {
    if cursor.1 > 0 {
        (cursor.0, cursor.1 - 1)
    } else if cursor.0 > 0 {
        (cursor.0 - 1, i32::MAX as u32)
    } else {
        (0, 0)
    }
}

/// End of a durable input-loss gap. A loss range must never look like a
/// repairable single window: the writer closes exactly-one-interval ranges when
/// that window is rewritten, and rewriting one window cannot prove that lost
/// frames were recovered.
fn loss_range_end(start_us: u64, candidate_us: u64) -> u64 {
    let mut end = candidate_us.max(start_us.saturating_add(1));
    for interval_ms in INTERVALS {
        let width = interval_ms.saturating_mul(1_000);
        if end.saturating_sub(start_us) == width && start_us.is_multiple_of(width) {
            end = end.saturating_add(1);
            break;
        }
    }
    end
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

/// Proves that the spool contains the complete prior input set, not merely a
/// set with the same cardinality and endpoints. The prior subset is isolated by
/// the stored cursor, re-derived exactly, and compared with every aggregate and
/// provenance field exposed by the stored row. Newer fills are then allowed to
/// revise that proven prefix.
fn inputs_cover_existing(existing: &BarRow, interval_ms: u64, trades: &[HistoryTrade]) -> bool {
    let Some(last) = row_cursor(existing) else {
        return false;
    };
    let Some(first) = existing.first_log.zip(existing.first_ord) else {
        return false;
    };
    if trades.len() < existing.trades as usize {
        return false;
    }
    let mut prior: BTreeMap<Cursor, HistoryTrade> = BTreeMap::new();
    for trade in trades {
        let position = (trade.log_index, trade.ordinal);
        if position <= last && prior.insert(position, trade.clone()).is_some() {
            return false;
        }
    }
    if prior.len() != existing.trades as usize
        || !prior.contains_key(&first)
        || prior.keys().next_back().copied() != Some(last)
    {
        return false;
    }
    let prior: Vec<HistoryTrade> = prior.into_values().collect();
    derive_window(interval_ms, existing.ts_us, &prior)
        .is_some_and(|derived| same_bar_aggregate(existing, &derived))
}

fn same_bar_aggregate(a: &BarRow, b: &BarRow) -> bool {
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
        && a.seq == b.seq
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
    merge_locks: &super::MergeLocks,
    owns: &HashMap<String, Arc<AtomicBool>>,
    shared: &HashMap<String, Arc<Mutex<SharedState>>>,
    registry: &Arc<Mutex<Registry>>,
    stats: &Arc<Stats>,
    specs: &HashMap<String, SymbolSpec>,
    batch_rows: usize,
    fence_checks: bool,
) -> bool {
    let (symbol, &interval_ms) = (key.0.as_str(), &key.1);
    if !owns
        .get(symbol)
        .is_some_and(|flag| flag.load(Ordering::Acquire))
    {
        // A transient renewal failure pauses flushes without discarding the
        // pending rows. Ownership may return on a later tick; the durable
        // fence check catches a real takeover before any state write.
        writer.fence_recheck.insert(symbol.to_string());
        writer.checkpoint_dirty.insert(symbol.to_string());
        return false;
    }
    let Some(rows) = writer.pending.remove(key) else {
        return true;
    };
    writer.pending_since.remove(key);
    let rows: Vec<BarRow> = rows.into_values().collect();
    let mut valid = Vec::with_capacity(rows.len());
    let mut rejected = Vec::new();
    for row in rows {
        match super::decimal::validate_bar(&row) {
            Ok(()) => valid.push(row),
            Err(error) => rejected.push((row, error)),
        }
    }
    for (row, error) in &rejected {
        writer.checkpoint_dirty.insert(symbol.to_string());
        if writer.block_row(key, row) {
            writer.status.adjust_blocked(symbol, 1);
        }
        stats
            .history_decimal_rejected
            .fetch_add(1, Ordering::Relaxed);
        let gap_end_us = row.ts_us.saturating_add(interval_ms.saturating_mul(1_000));
        if let Err(gap_error) = state::append_gap(
            store,
            symbol,
            row.ts_us,
            gap_end_us,
            true,
            Some(interval_ms),
            state::GAP_REASON_LOCAL,
            "decimal rejected",
        )
        .await
        {
            tracing::warn!(%gap_error, %symbol, interval_ms, "poison-row gap record failed");
        } else {
            stats.history_gaps_detected.fetch_add(1, Ordering::Relaxed);
            writer
                .open_gaps
                .entry(symbol.to_string())
                .or_default()
                .insert((Some(interval_ms), row.ts_us, gap_end_us));
        }
        tracing::error!(
            %error,
            %symbol,
            interval_ms,
            window_us = row.ts_us,
            "quarantined invalid historical bar row; valid siblings will still persist"
        );
    }
    if valid.is_empty() {
        return false;
    }
    let rows = valid;
    let lock = merge_locks.lock(symbol);
    let merge = lock.lock().await;
    let mut write_result = Ok(());
    if fence_checks {
        write_result = store.fence_check(symbol, writer.fence).await;
    }
    if write_result.is_ok() {
        for chunk in rows.chunks(batch_rows.max(1)) {
            if let Err(error) = store.upsert_owned(interval_ms, symbol, chunk).await {
                write_result = Err(error);
                break;
            }
        }
    }
    if write_result.is_ok() && fence_checks {
        write_result = store.fence_check(symbol, writer.fence).await;
    }
    if let Err(error) = write_result {
        if error.kind() == io::ErrorKind::PermissionDenied {
            writer.fence_out(symbol, "stale storage fence");
            drop(merge);
            return false;
        }
        writer.failed_flushes.insert(key.clone());
        writer.checkpoint_dirty.insert(symbol.to_string());
        tracing::error!(%error, %symbol, interval_ms, "historical bar upsert failed");
        // Keep the rows for the next tick: upserts are idempotent by key.
        let mut rows = rows.into_iter();
        let entry = writer.pending.entry(key.clone()).or_default();
        for row in rows.by_ref().take(MAX_PENDING_ROWS) {
            entry.insert(row.ts_us, row);
        }
        let pending_not_empty = !entry.is_empty();
        let dropped: Vec<_> = rows.collect();
        if !dropped.is_empty() {
            for row in &dropped {
                if writer.block_row(key, row) {
                    writer.status.adjust_blocked(symbol, 1);
                }
                let cursor = row_cursor(row).unwrap_or((u64::MAX, u32::MAX));
                writer
                    .rewind_windows
                    .entry(key.clone())
                    .or_default()
                    .entry(row.ts_us)
                    .or_insert(cursor);
            }
            stats
                .history_dropped_rows
                .fetch_add(dropped.len() as u64, Ordering::Relaxed);
            tracing::error!(
                %error, %symbol, interval_ms,
                dropped = dropped.len(),
                "historical bar requeue limit reached; rows will be re-derived from the spool"
            );
        }
        if pending_not_empty {
            writer.pending_since.insert(key.clone(), Instant::now());
        }
        return false;
    }
    if !owns
        .get(symbol)
        .is_some_and(|flag| flag.load(Ordering::Acquire))
    {
        // The fenced/owned upsert proved the durable fence was still ours
        // before and after the write (or ownership failed during it). Keep
        // the successfully persisted rows in the local progress and re-verify
        // the durable fence before publishing another state row.
        writer.fence_recheck.insert(symbol.to_string());
        writer.checkpoint_dirty.insert(symbol.to_string());
    }
    if writer.failed_flushes.remove(key) {
        writer.gap_repair_pending.insert(symbol.to_string());
        writer.checkpoint_dirty.insert(symbol.to_string());
    }
    if let Some(target) = writer.recovery_windows.get(key).copied()
        && rows.iter().any(|row| row.ts_us == target)
    {
        writer.recovery_windows.remove(key);
        writer.gap_repair_pending.insert(symbol.to_string());
        writer.checkpoint_dirty.insert(symbol.to_string());
    }
    let recovered_windows: Vec<u64> = writer
        .blocked_windows
        .get(key)
        .into_iter()
        .flat_map(|windows| windows.keys().copied())
        .filter(|window| rows.iter().any(|row| row.ts_us == *window))
        .collect();
    if !recovered_windows.is_empty() {
        writer
            .status
            .adjust_blocked(symbol, -(recovered_windows.len() as isize));
        stats
            .history_recovered_windows
            .fetch_add(recovered_windows.len() as u64, Ordering::Relaxed);
    }
    if let Some(windows) = writer.blocked_windows.get_mut(key) {
        for window in &recovered_windows {
            windows.remove(window);
        }
        if windows.is_empty() {
            writer.blocked_windows.remove(key);
        }
    }
    if let Some(windows) = writer.rewind_windows.get_mut(key) {
        for window in &recovered_windows {
            windows.remove(window);
        }
        if windows.is_empty() {
            writer.rewind_windows.remove(key);
        }
    }
    if let Some(windows) = writer.retry_blocked.get_mut(key) {
        for window in &recovered_windows {
            windows.remove(window);
        }
        if windows.is_empty() {
            writer.retry_blocked.remove(key);
        }
    }

    // Close every open gap whose exact, *sealed* window was just rewritten.
    // That is the durable proof a late-window or poison repair needs, and it
    // also closes a gap whose close was lost in a crash because the range was
    // loaded at startup. A still-open window is not proof: more trades may
    // belong to it, so its gap stays until the window seals or an external
    // repair closes it. Input-loss ranges are never one window wide, so they
    // are not closed here.
    let width_us = interval_ms.saturating_mul(1_000);
    let mut closed_any = false;
    for row in rows.iter().filter(|row| row.sealed) {
        let range = (row.ts_us, row.ts_us.saturating_add(width_us));
        if !writer
            .open_gaps
            .get(symbol)
            .is_some_and(|gaps| gaps.contains(&(Some(interval_ms), range.0, range.1)))
        {
            continue;
        }
        match state::append_gap(
            store,
            symbol,
            range.0,
            range.1,
            false,
            Some(interval_ms),
            state::GAP_REASON_LOCAL,
            "sealed window rewritten",
        )
        .await
        {
            Ok(()) => {
                let now_empty = if let Some(gaps) = writer.open_gaps.get_mut(symbol) {
                    gaps.remove(&(Some(interval_ms), range.0, range.1));
                    gaps.is_empty()
                } else {
                    false
                };
                if now_empty {
                    writer.open_gaps.remove(symbol);
                }
                closed_any = true;
            }
            Err(error) => {
                writer.durable_gap_symbols.insert(symbol.to_string());
                tracing::warn!(
                    %error,
                    %symbol,
                    interval_ms,
                    window_us = range.0,
                    "late-window gap close failed"
                );
            }
        }
    }
    if !recovered_windows.is_empty() || closed_any {
        writer.gap_repair_pending.insert(symbol.to_string());
        writer.checkpoint_dirty.insert(symbol.to_string());
    }
    // REST/live row merge is complete; publishing and cursor bookkeeping do
    // not need to block the other writer path.
    drop(merge);

    // Never advance this interval's durable cursor past a window whose exact
    // inputs are still unavailable. Otherwise a restart would replay only the
    // tail and never re-derive the blocked window.
    let blocked_floor = writer
        .blocked_windows
        .get(key)
        .and_then(|windows| windows.values().copied().min());
    if let Some(mut cursor) = rows.iter().filter_map(row_cursor).max() {
        if let Some(floor) = blocked_floor {
            cursor = cursor.min(cursor_before(floor));
        }
        let current = writer
            .persisted
            .cursors
            .entry(key.clone())
            .or_insert(cursor);
        *current = (*current).max(cursor);
        if let Some(floor) = blocked_floor {
            let cap = cursor_before(floor);
            if *current > cap {
                *current = cap;
            }
        }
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
            guard
                .bar_rev
                .insert((interval_ms, record.window_start_ms), row.rev.max(0) as u32);
        }
        let payload = protocol::kline_payload(
            spec,
            &record,
            row.quote_volume,
            last_ts_ms,
            row.sealed,
            row.seq,
            row.rev.max(0) as u32,
        );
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

#[cfg(test)]
mod tests {
    use super::*;

    fn trade(log: u64, ts_ms: u64, price: &str) -> HistoryTrade {
        HistoryTrade {
            symbol: "eurusd".to_string(),
            symbol_id: 0,
            ts_ms,
            price: super::super::decimal::parse(price).unwrap(),
            volume: super::super::decimal::parse("1").unwrap(),
            quote_volume: super::super::decimal::parse(price).unwrap(),
            taker_buy: true,
            log_index: log,
            ordinal: 0,
            market_seq: log,
        }
    }

    #[test]
    fn gap_refresh_is_periodic_and_zero_disables() {
        assert!(!gap_refresh_due(None, Duration::from_secs(60)));
        let past = Instant::now() - Duration::from_secs(61);
        assert!(gap_refresh_due(Some(past), Duration::from_secs(60)));
        assert!(!gap_refresh_due(Some(past), Duration::ZERO));
    }

    #[test]
    fn fast_flush_delay_is_bounded_and_keeps_the_oldest_pending_timestamp() {
        let now = Instant::now();
        let delay = Duration::from_secs(2);
        assert!(fast_flush_due(None, now, delay));
        assert!(fast_flush_due(Some(now), now, Duration::ZERO));
        assert!(!fast_flush_due(
            Some(now),
            now + Duration::from_secs(1),
            delay
        ));
        assert!(fast_flush_due(Some(now), now + delay, delay));

        let mut writer = WriterState {
            flush_delay: delay,
            ..WriterState::default()
        };
        let key = ("eurusd".to_string(), SEC_MS);
        writer.queue_row("eurusd", SEC_MS, BarRow::new(1_000_000));
        let first = *writer.pending_since.get(&key).expect("first pending time");
        writer.queue_row("eurusd", SEC_MS, BarRow::new(2_000_000));
        assert_eq!(
            first,
            *writer.pending_since.get(&key).expect("kept pending time")
        );
        assert!(!writer.flush_key_due(&key, first, false));
        assert!(!writer.flush_key_due(&key, first + Duration::from_secs(1), false));
        assert!(writer.flush_key_due(&key, first + delay, false));
        assert!(writer.flush_key_due(&key, first, true));
        let minute = ("eurusd".to_string(), MIN_MS);
        assert!(writer.flush_key_due(&minute, first, false));
        writer.failed_flushes.insert(key.clone());
        assert!(writer.flush_key_due(&key, first, false));
        writer.failed_flushes.clear();
        writer.flush_delay = Duration::ZERO;
        assert!(writer.flush_key_due(&key, first, false));
    }

    #[test]
    fn lease_uncertainty_marks_every_symbol_for_fence_recheck() {
        let counter = Arc::new(AtomicU64::new(0));
        let mut builders = HashMap::new();
        builders.insert(
            "eurusd".to_string(),
            Builder::new("eurusd".to_string(), 1, 0),
        );
        builders.insert(
            "btcusdt".to_string(),
            Builder::new("btcusdt".to_string(), 2, 0),
        );
        let mut writer = WriterState {
            lease_uncertain: Some(counter.clone()),
            builders,
            ..WriterState::default()
        };
        writer.sync_lease_uncertainty();
        assert!(writer.fence_recheck.is_empty());
        assert!(writer.checkpoint_dirty.is_empty());

        counter.store(1, Ordering::Release);
        writer.sync_lease_uncertainty();
        assert_eq!(1, writer.observed_lease_uncertain);
        for symbol in ["eurusd", "btcusdt"] {
            assert!(writer.fence_recheck.contains(symbol));
            assert!(writer.checkpoint_dirty.contains(symbol));
        }
        writer.fence_recheck.clear();
        writer.checkpoint_dirty.clear();
        writer.sync_lease_uncertainty();
        assert!(writer.fence_recheck.is_empty());

        counter.fetch_add(1, Ordering::AcqRel);
        writer.sync_lease_uncertainty();
        assert_eq!(2, writer.observed_lease_uncertain);
        assert_eq!(2, writer.fence_recheck.len());
        assert_eq!(2, writer.checkpoint_dirty.len());

        let mut no_lease = WriterState::default();
        no_lease.sync_lease_uncertainty();
        assert!(no_lease.fence_recheck.is_empty());
    }

    fn fingerprint(sealed_through_us: u64, last_log: u64, last_ord: u32) -> StateFingerprint {
        StateFingerprint {
            sealed_through_us,
            first_ts_us: 1_000,
            revision: 0,
            repair_floor_seq: 0,
            last_log,
            last_ord,
            fence: 1,
        }
    }

    #[test]
    fn checkpoint_helpers_force_material_changes_but_throttle_routine_progress() {
        let base = 60_000_000u64;
        let previous = fingerprint(base, 1, 0);
        assert!(!checkpoint_change_requires_immediate(
            &previous,
            &fingerprint(base + 1_000_000, 2, 0)
        ));

        let mut next = previous;
        next.first_ts_us += 1;
        assert!(checkpoint_change_requires_immediate(&previous, &next));
        let mut next = previous;
        next.revision = 1;
        assert!(checkpoint_change_requires_immediate(&previous, &next));
        let mut next = previous;
        next.repair_floor_seq = 1;
        assert!(checkpoint_change_requires_immediate(&previous, &next));
        let mut next = previous;
        next.fence = 2;
        assert!(checkpoint_change_requires_immediate(&previous, &next));
        assert!(checkpoint_change_requires_immediate(
            &previous,
            &fingerprint(base - 1, 1, 0)
        ));
        assert!(checkpoint_change_requires_immediate(
            &previous,
            &fingerprint(base + 60_000_000, 1, 0)
        ));
        assert!(checkpoint_change_requires_immediate(
            &previous,
            &fingerprint(base, 0, 0)
        ));
        assert!(!checkpoint_change_requires_immediate(
            &previous,
            &fingerprint(base, 1, 1)
        ));
        assert!(checkpoint_change_requires_immediate(
            &fingerprint(base, 1, 1),
            &fingerprint(base, 1, 0)
        ));

        let same = fingerprint(base, 1, 0);
        assert!(checkpoint_should_write(false, false, None, &same, false));
        assert!(checkpoint_should_write(
            true,
            false,
            Some(&same),
            &same,
            false
        ));
        assert!(checkpoint_should_write(
            false,
            true,
            Some(&same),
            &same,
            false
        ));
        assert!(!checkpoint_should_write(
            false,
            false,
            Some(&same),
            &same,
            true
        ));
        assert!(!checkpoint_should_write(
            false,
            false,
            Some(&same),
            &fingerprint(base + 1_000_000, 2, 0),
            false
        ));
        assert!(checkpoint_should_write(
            false,
            false,
            Some(&same),
            &fingerprint(base + 1_000_000, 2, 0),
            true
        ));
        assert!(checkpoint_should_write(
            false,
            false,
            Some(&same),
            &fingerprint(base + 60_000_000, 2, 0),
            false
        ));
        assert!(lagging_needs_warning(false, false, 0, false, 2, false));
        assert!(!lagging_needs_warning(true, false, 0, false, 1, false));
        assert!(lagging_needs_warning(true, true, 0, false, 1, false));
        assert!(lagging_needs_warning(true, false, 1, false, 1, false));
        assert!(lagging_needs_warning(true, false, 0, true, 1, false));
        assert!(lagging_needs_warning(true, false, 0, false, 1, true));
        assert!(lagging_needs_warning(true, false, 0, false, 0, false));
    }

    #[test]
    fn exact_identity_rejects_a_substituted_middle_fill() {
        let base = 1_735_689_600_000;
        let original = [
            trade(1, base + 100, "1"),
            trade(2, base + 200, "2"),
            trade(3, base + 300, "3"),
        ];
        let existing = derive_window(SEC_MS, base * 1_000, &original).unwrap();
        let substituted = [
            original[0].clone(),
            trade(4, base + 200, "9"),
            original[2].clone(),
            trade(5, base + 400, "4"),
        ];
        assert_eq!(substituted.len(), existing.trades as usize + 1);
        assert_eq!(substituted.first().unwrap().log_index, 1);
        assert_eq!(substituted[2].log_index, 3);
        assert!(
            !inputs_cover_existing(&existing, SEC_MS, &substituted),
            "same endpoints and prior cardinality must not prove identity"
        );
        assert!(inputs_cover_existing(
            &existing,
            SEC_MS,
            &[
                original[0].clone(),
                original[1].clone(),
                original[2].clone(),
                trade(5, base + 400, "4")
            ]
        ));
    }

    #[test]
    fn exact_identity_rederives_parent_rows_from_the_proven_prefix() {
        let base = 1_735_689_600_000;
        let original = [
            trade(1, base + 1_000, "1"),
            trade(2, base + 2_000, "2"),
            trade(3, base + 3_000, "3"),
        ];
        let existing = derive_window(FIVE_MIN_MS, base * 1_000, &original).unwrap();
        assert!(inputs_cover_existing(
            &existing,
            FIVE_MIN_MS,
            &[
                original[0].clone(),
                original[1].clone(),
                original[2].clone(),
                trade(4, base + 4_000, "4")
            ]
        ));
    }

    #[test]
    fn blocked_window_marks_finality_unauthoritative_immediately() {
        let status = HistoryStatus::default();
        status.seed(
            "eurusd",
            HistorySymbolStatus {
                authoritative_finality: true,
                ..HistorySymbolStatus::default()
            },
        );
        status.adjust_blocked("eurusd", 1);
        let snapshot = status.snapshot();
        let symbol = snapshot.get("eurusd").unwrap();
        assert_eq!(symbol.blocked_windows, 1);
        assert!(symbol.lagging);
        assert!(!symbol.authoritative_finality);
    }

    #[test]
    fn fencing_clears_pending_and_holds_finality() {
        let status = HistoryStatus::default();
        status.seed(
            "eurusd",
            HistorySymbolStatus {
                authoritative_finality: true,
                ..HistorySymbolStatus::default()
            },
        );
        let mut writer = WriterState {
            status: status.clone(),
            ..WriterState::default()
        };
        writer.queue_row("eurusd", SEC_MS, BarRow::new(1_000_000));
        writer.failed_flushes.insert(("eurusd".to_string(), SEC_MS));
        writer.fence_recheck.insert("eurusd".to_string());
        writer.checkpoint_dirty.insert("eurusd".to_string());
        writer
            .blocked_windows
            .entry(("eurusd".to_string(), SEC_MS))
            .or_default()
            .insert(1_000_000, (1, 0));
        writer.fence_out("eurusd", "test takeover");
        assert!(writer.is_fenced("eurusd"));
        assert!(writer.pending.is_empty());
        assert!(writer.pending_since.is_empty());
        assert!(writer.failed_flushes.is_empty());
        assert!(writer.blocked_windows.is_empty());
        assert!(writer.fence_recheck.is_empty());
        assert!(writer.checkpoint_dirty.is_empty());
        let symbol = status.snapshot().remove("eurusd").unwrap();
        assert!(symbol.input_incomplete);
        assert!(symbol.lagging);
        assert!(!symbol.authoritative_finality);
    }

    #[test]
    fn fencing_marks_history_writer_task_failed_for_restart() {
        let health = Arc::new(TaskHealth::new());
        health.register("history-writer");
        let mut writer = WriterState {
            task_health: Some(health.clone()),
            ..WriterState::default()
        };
        writer.fence_out("eurusd", "stale storage fence");
        assert!(!health.healthy());
        let reason = health.failure_reason();
        assert!(reason.contains("eurusd"), "{reason}");
        assert!(reason.contains("stale storage fence"), "{reason}");
    }

    #[test]
    fn pending_overflow_is_retained_for_spool_rewind_instead_of_lost() {
        let status = HistoryStatus::default();
        status.seed(
            "eurusd",
            HistorySymbolStatus {
                authoritative_finality: true,
                ..HistorySymbolStatus::default()
            },
        );
        let mut writer = WriterState {
            status,
            ..WriterState::default()
        };
        let key = ("eurusd".to_string(), SEC_MS);
        for index in 0..(MAX_PENDING_ROWS + 3) {
            let mut row = BarRow::new((index as u64 + 1) * 1_000_000);
            row.last_log = Some(index as u64 + 1);
            row.last_ord = Some(0);
            writer.queue_row("eurusd", SEC_MS, row);
        }
        let stats = Arc::new(Stats::default());
        writer.cap_pending_for_rewind(&stats);
        assert_eq!(
            writer.pending.get(&key).map(BTreeMap::len),
            Some(MAX_PENDING_ROWS)
        );
        let rewound = writer.rewind_windows.get(&key).expect("rewind windows");
        assert_eq!(rewound.len(), 3);
        assert_eq!(stats.history_dropped_rows.load(Ordering::Relaxed), 3);
        let blocked = writer.blocked_windows.get(&key).expect("blocked windows");
        assert_eq!(blocked.len(), 3);
        let snapshot = writer.status.snapshot();
        let symbol = snapshot.get("eurusd").expect("symbol status");
        assert_eq!(symbol.blocked_windows, 3);
        assert!(symbol.lagging);
        assert!(!symbol.authoritative_finality);
    }

    #[test]
    fn first_timestamp_reconciliation_prefers_the_older_bar() {
        // A legacy checkpoint seeded from the writer's first observed trade
        // must not hide bars that predate this process.
        assert_eq!(reconcile_first_ts(1_700, Some(1_000)), 1_000);
        // Missing checkpoint is seeded from the stored bar.
        assert_eq!(reconcile_first_ts(0, Some(1_000)), 1_000);
        // A checkpoint older than the oldest retained row is the listing time
        // and must survive retention purges.
        assert_eq!(reconcile_first_ts(900, Some(1_000)), 900);
        // No stored rows and no checkpoint stays zero (pre-listing unknown).
        assert_eq!(reconcile_first_ts(0, None), 0);
        assert_eq!(reconcile_first_ts(1_700, None), 1_700);
    }
}
