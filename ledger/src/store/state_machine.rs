//! Raft state machine backed by a persistent ledger snapshot.

use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::io::Read;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

use futures::Stream;
use futures::TryStreamExt;
use openraft::EntryPayload;
use openraft::OptionalSend;
use openraft::RaftSnapshotBuilder;
use openraft::RaftTypeConfig;
use openraft::StoredMembership;
use openraft::alias::LogIdOf;
use openraft::alias::SnapshotMetaOf;
use openraft::alias::SnapshotOf;
use openraft::alias::StoredMembershipOf;
use openraft::storage::EntryResponder;
use openraft::storage::RaftStateMachine;
use serde::Deserialize;
use serde::Serialize;
use tokio::sync::Mutex;
use tokio::sync::watch;

use crate::LedgerTypeConfig;
use crate::projection::ProjectionEntry;
use crate::projection::ProjectionFeedPage;
use crate::projection::ProjectionSnapshotChunk;
use crate::state::CanonicalState;
use crate::state::CanonicalStateV4;
use crate::state::CanonicalStateV5;
use crate::state::CanonicalStateV6;
use crate::state::CanonicalStateV7;
use crate::state::CanonicalStateV9;
use crate::state::CanonicalStateV10;
use crate::state::CanonicalStateV11;
use crate::state::CanonicalStateV12;
use crate::state::CanonicalStateV13;
use crate::state::LedgerState;
use crate::types::AccountView;
use crate::types::LedgerResponse;
use crate::types::OrderId;
use crate::types::OrderView;
use crate::types::OutboxRecord;
use crate::types::TargetId;

const SNAPSHOT_FILE: &str = "current.snap";
const SNAPSHOT_MAGIC: &[u8; 8] = b"MRLGSNAP";
/// v5 adds `OutboxState::Quarantined` and the replicated target close-only
/// gate. v6 adds the replicated dispatcher outbox leases. v7 adds the
/// terminal-order retention watermark. v8 adds the durable
/// `order_id -> clientOrderId` mapping. v10 adds replicated grid strategies,
/// transfers, policy, strategy holds and outbox traffic classes. v11 adds the
/// per-strategy engine symbol id map. v12 scopes `seen_fills` by target id
/// (the v11 key omitted the target and collided across spot targets that share
/// an engine id); loading a v11 snapshot drops its unscoped dedupe entries.
/// v13 adds #69b/#69c fill lifecycle state, pending actions, dormant levels,
/// observation decision metadata and admission controls. v14 adds durable
/// grid-transfer idempotency receipts independent of bounded audit rows.
/// Older v4..v13 snapshots use their explicit canonical shapes because
/// postcard has no field defaults; migrations set newer fields empty/defaulted.
const SNAPSHOT_VERSION: u32 = 14;
const SNAPSHOT_VERSION_V13: u32 = 13;
const SNAPSHOT_VERSION_V12: u32 = 12;
const SNAPSHOT_VERSION_V11: u32 = 11;
const SNAPSHOT_VERSION_V10: u32 = 10;
const SNAPSHOT_VERSION_V9: u32 = 9;
const SNAPSHOT_VERSION_V8: u32 = 8;
const SNAPSHOT_VERSION_V7: u32 = 7;
const SNAPSHOT_VERSION_V6: u32 = 6;
const SNAPSHOT_VERSION_V5: u32 = 5;
const SNAPSHOT_VERSION_V4: u32 = 4;
const SNAPSHOT_HEADER_LEN: usize = SNAPSHOT_MAGIC.len() + 4 + 4;

#[derive(Debug)]
pub struct StoredSnapshot {
    pub meta: SnapshotMetaOf<LedgerTypeConfig>,
    pub data: Arc<[u8]>,
}

/// Bounded in-memory journal of committed projection entries. Entries older
/// than the floor are no longer available; a lagging projector receives a
/// full snapshot instead.
const PROJECTION_JOURNAL_MAX_ENTRIES: usize = 4096;
const PROJECTION_JOURNAL_MAX_BYTES: usize = 16 * 1024 * 1024;
/// Soft response budget for one `ProjectionFeed` entry page. The ledger gRPC
/// limit is 64 MiB; paging by entries alone could exceed it when commands
/// carry large client order ids or many row deltas. A single entry larger
/// than the budget is still returned alone so progress cannot deadlock.
const PROJECTION_PAGE_MAX_BYTES: usize = 32 * 1024 * 1024;
/// Wire chunk size for a full projection snapshot resync.
const PROJECTION_SNAPSHOT_CHUNK_BYTES: usize = 4 * 1024 * 1024;

struct ProjectionJournal {
    floor_seq: u64,
    entries: VecDeque<ProjectionEntry>,
    bytes: usize,
}

impl ProjectionJournal {
    fn new(seq: u64) -> Self {
        Self {
            floor_seq: seq,
            entries: VecDeque::new(),
            bytes: 0,
        }
    }

    fn reset(&mut self, seq: u64) {
        self.floor_seq = seq;
        self.entries.clear();
        self.bytes = 0;
    }

    fn entry_size(entry: &ProjectionEntry) -> usize {
        entry.command_payload.len()
            + entry.response_payload.len()
            + entry.delta.accounts.len() * 96
            + entry.delta.holds.len() * 128
            + entry.delta.orders.len() * 512
            + entry.delta.outbox.len() * 96
            + 128
    }

    fn push(&mut self, entry: ProjectionEntry) {
        self.bytes = self.bytes.saturating_add(Self::entry_size(&entry));
        self.entries.push_back(entry);
        while self.entries.len() > 1
            && (self.entries.len() > PROJECTION_JOURNAL_MAX_ENTRIES
                || self.bytes > PROJECTION_JOURNAL_MAX_BYTES)
        {
            if let Some(dropped) = self.entries.pop_front() {
                self.bytes = self.bytes.saturating_sub(Self::entry_size(&dropped));
                self.floor_seq = self.floor_seq.max(dropped.seq);
            }
        }
    }

    fn after(&self, after_seq: u64, limit: usize, max_bytes: usize) -> Vec<ProjectionEntry> {
        let mut page = Vec::new();
        let mut bytes = 0usize;
        for entry in self
            .entries
            .iter()
            .filter(|entry| entry.seq > after_seq)
            .take(limit)
        {
            let size = Self::entry_size(entry);
            if !page.is_empty() && bytes.saturating_add(size) > max_bytes {
                break;
            }
            bytes = bytes.saturating_add(size);
            page.push(entry.clone());
        }
        page
    }
}

struct Inner {
    /// Shared with the snapshot builder. Apply mutates through `Arc::make_mut`,
    /// so capturing a snapshot is O(1) and the next apply pays copy-on-write
    /// instead of the snapshot sharing the apply mutex for a deep copy.
    state: Arc<LedgerState>,
    last_applied_log: Option<LogIdOf<LedgerTypeConfig>>,
    last_membership: StoredMembershipOf<LedgerTypeConfig>,
    current_snapshot: Option<StoredSnapshot>,
    projection_journal: ProjectionJournal,
    projection_snapshot_cache: Option<ProjectionSnapshotCache>,
}

struct ProjectionSnapshotCache {
    seq: u64,
    bytes: Arc<[u8]>,
}

/// Replicated ledger state machine. Cloning shares the same state and is used
/// by OpenRaft's snapshot builder.
#[derive(Clone)]
pub struct LedgerStateMachine {
    dir: PathBuf,
    inner: Arc<Mutex<Inner>>,
    /// Applied ledger sequence. Waiters use this as a wakeup: it advances
    /// after every normal command, so a new pending outbox record is visible
    /// to an `AwaitPending` caller without polling.
    state_watch: watch::Sender<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(bound = "")]
struct SnapshotFile<C: RaftTypeConfig> {
    meta: SnapshotMetaOf<C>,
    state: CanonicalState,
}

#[derive(Serialize, Deserialize)]
#[serde(bound = "")]
struct SnapshotFileV13<C: RaftTypeConfig> {
    meta: SnapshotMetaOf<C>,
    state: CanonicalStateV13,
}

#[derive(Serialize, Deserialize)]
#[serde(bound = "")]
struct SnapshotFileV12<C: RaftTypeConfig> {
    meta: SnapshotMetaOf<C>,
    state: CanonicalStateV12,
}

#[derive(Serialize, Deserialize)]
#[serde(bound = "")]
struct SnapshotFileV11<C: RaftTypeConfig> {
    meta: SnapshotMetaOf<C>,
    state: CanonicalStateV11,
}

#[derive(Serialize, Deserialize)]
#[serde(bound = "")]
struct SnapshotFileV10<C: RaftTypeConfig> {
    meta: SnapshotMetaOf<C>,
    state: CanonicalStateV10,
}

#[derive(Serialize, Deserialize)]
#[serde(bound = "")]
struct SnapshotFileV9<C: RaftTypeConfig> {
    meta: SnapshotMetaOf<C>,
    state: CanonicalStateV9,
}

#[derive(Serialize, Deserialize)]
#[serde(bound = "")]
struct SnapshotFileV7<C: RaftTypeConfig> {
    meta: SnapshotMetaOf<C>,
    state: CanonicalStateV7,
}

#[derive(Serialize, Deserialize)]
#[serde(bound = "")]
struct SnapshotFileV6<C: RaftTypeConfig> {
    meta: SnapshotMetaOf<C>,
    state: CanonicalStateV6,
}

#[derive(Serialize, Deserialize)]
#[serde(bound = "")]
struct SnapshotFileV5<C: RaftTypeConfig> {
    meta: SnapshotMetaOf<C>,
    state: CanonicalStateV5,
}

#[derive(Serialize, Deserialize)]
#[serde(bound = "")]
struct SnapshotFileV4<C: RaftTypeConfig> {
    meta: SnapshotMetaOf<C>,
    state: CanonicalStateV4,
}

impl LedgerStateMachine {
    /// Opens the state machine, restoring the latest snapshot if one exists.
    pub fn open(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;

        let (state, last_applied_log, last_membership, current_snapshot) =
            match read_snapshot::<LedgerTypeConfig>(&dir)? {
                Some((meta, state, data)) => (
                    state,
                    meta.last_log_id,
                    meta.last_membership.clone(),
                    Some(StoredSnapshot { meta, data }),
                ),
                None => (
                    LedgerState::default(),
                    None,
                    StoredMembership::default(),
                    None,
                ),
            };

        state
            .validate()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let seq = state.seq();
        let mut state = state;
        state.enable_projection_journal();
        let (state_watch, _) = watch::channel(seq);

        Ok(Self {
            dir,
            inner: Arc::new(Mutex::new(Inner {
                state: Arc::new(state),
                last_applied_log,
                last_membership,
                current_snapshot,
                projection_journal: ProjectionJournal::new(seq),
                projection_snapshot_cache: None,
            })),
            state_watch,
        })
    }

    pub async fn state(&self) -> LedgerState {
        self.inner.lock().await.state.as_ref().clone()
    }

    /// Canonical logical state digest for backup/restore drills.
    pub async fn state_digest(&self) -> matchengine_raft::store::backup::StateDigest {
        let state = self.state().await;
        let stats = state.stats();
        let hash = state.state_hash().map_or_else(
            |_| String::new(),
            |hash| blake3::Hash::from_bytes(hash).to_hex().to_string(),
        );
        let counts = std::collections::BTreeMap::from([
            ("accountRows".to_string(), stats.account_rows as u64),
            ("holds".to_string(), stats.holds as u64),
            ("orders".to_string(), stats.orders as u64),
            ("outbox".to_string(), stats.outbox as u64),
            ("outboxPending".to_string(), stats.outbox_pending as u64),
            (
                "outboxQuarantined".to_string(),
                stats.outbox_quarantined as u64,
            ),
            (
                "outboxQuarantinedUnbound".to_string(),
                stats.outbox_quarantined_unbound as u64,
            ),
            (
                "outboxQuarantinedBound".to_string(),
                stats.outbox_quarantined_bound as u64,
            ),
            (
                "outboxOldestLagSeqs".to_string(),
                stats.outbox_oldest_lag_seqs,
            ),
            (
                "targetsCloseOnly".to_string(),
                stats.targets_close_only as u64,
            ),
            ("outboxLeases".to_string(), stats.outbox_leases as u64),
            ("terminalOrders".to_string(), stats.terminal_orders as u64),
            ("terminalWatermark".to_string(), stats.terminal_watermark),
        ]);
        matchengine_raft::store::backup::StateDigest {
            hash,
            seq: stats.seq,
            counts,
        }
    }

    pub async fn ledger_seq(&self) -> u64 {
        self.inner.lock().await.state.seq()
    }

    /// Subscribes to applied-sequence changes. The current value is available
    /// immediately; callers should `borrow_and_update` before reading state so
    /// a change between the read and the wait cannot be lost.
    pub fn subscribe_state(&self) -> watch::Receiver<u64> {
        self.state_watch.subscribe()
    }

    /// Cheap scalar counts for the status listener; does not clone the state.
    pub async fn stats(&self) -> crate::state::LedgerStats {
        self.inner.lock().await.state.stats()
    }

    /// Returns committed projection entries after `after_seq`, or a full
    /// snapshot when the caller is outside the bounded journal window.
    pub async fn projection_feed(&self, after_seq: u64, limit: usize) -> ProjectionFeedPage {
        let inner = self.inner.lock().await;
        let head_seq = inner.state.seq();
        let floor_seq = inner.projection_journal.floor_seq;
        if after_seq > head_seq || after_seq < floor_seq {
            return ProjectionFeedPage {
                after_seq,
                head_seq,
                floor_seq,
                entries: Vec::new(),
                snapshot: Some(inner.state.projection_snapshot()),
            };
        }
        let entries = inner.projection_journal.after(
            after_seq,
            limit.clamp(1, 4096),
            PROJECTION_PAGE_MAX_BYTES,
        );
        ProjectionFeedPage {
            after_seq,
            head_seq,
            floor_seq,
            entries,
            snapshot: None,
        }
    }

    /// Returns committed entries when the checkpoint is inside the journal.
    /// When it is outside the window, `entries` is empty and the caller uses
    /// `projection_snapshot_chunk`; this keeps the resync off the 64 MiB
    /// unary-message limit.
    pub async fn projection_feed_tail(&self, after_seq: u64, limit: usize) -> ProjectionFeedPage {
        let inner = self.inner.lock().await;
        let head_seq = inner.state.seq();
        let floor_seq = inner.projection_journal.floor_seq;
        let entries = if after_seq > head_seq || after_seq < floor_seq {
            Vec::new()
        } else {
            inner.projection_journal.after(
                after_seq,
                limit.clamp(1, 4096),
                PROJECTION_PAGE_MAX_BYTES,
            )
        };
        ProjectionFeedPage {
            after_seq,
            head_seq,
            floor_seq,
            entries,
            snapshot: None,
        }
    }

    /// Returns one byte range of a consistent postcard-encoded projection
    /// snapshot. The encoded image is cached so a resolver does not copy and
    /// sort the whole ledger once per chunk. Sorting and encoding happen after
    /// the state lock is released.
    pub async fn projection_snapshot_chunk(
        &self,
        snapshot_seq: u64,
        offset: u64,
        max_bytes: usize,
    ) -> Result<ProjectionSnapshotChunk, String> {
        let max_bytes = max_bytes.clamp(1, PROJECTION_SNAPSHOT_CHUNK_BYTES);
        let inner = self.inner.lock().await;
        let floor_seq = inner.projection_journal.floor_seq;
        if let Some(cache) = inner.projection_snapshot_cache.as_ref()
            && cache.seq >= floor_seq
            && snapshot_seq != 0
            && cache.seq == snapshot_seq
            && offset < cache.bytes.len() as u64
        {
            return projection_chunk(cache.seq, &cache.bytes, offset, max_bytes);
        }
        let state = Arc::clone(&inner.state);
        drop(inner);
        let (seq, bytes) = tokio::task::spawn_blocking(move || {
            let snapshot = state.projection_snapshot();
            let seq = snapshot.seq;
            postcard::to_allocvec(&snapshot)
                .map(|bytes| (seq, Arc::<[u8]>::from(bytes)))
                .map_err(|error| format!("encode projection snapshot: {error}"))
        })
        .await
        .map_err(|error| format!("projection snapshot task: {error}"))??;
        let mut inner = self.inner.lock().await;
        inner.projection_snapshot_cache = Some(ProjectionSnapshotCache {
            seq,
            bytes: Arc::clone(&bytes),
        });
        projection_chunk(seq, &bytes, 0, max_bytes)
    }

    /// Reads one account without cloning the full ledger state.
    pub async fn account_view(&self, user: u64, asset: u32) -> AccountView {
        self.inner.lock().await.state.account_view(user, asset)
    }

    /// Reads one order intent and its outbox states.
    pub async fn order_view(&self, order_id: OrderId) -> Option<OrderView> {
        self.inner.lock().await.state.order_view(order_id)
    }

    /// Reads a claimed dispatcher page in one state-lock acquisition.
    pub async fn orders_view(&self, order_ids: &[OrderId]) -> Vec<Option<OrderView>> {
        let inner = self.inner.lock().await;
        order_ids
            .iter()
            .map(|order_id| inner.state.order_view(*order_id))
            .collect()
    }

    /// Reads a view page and its applied-sequence watermark under one lock.
    pub async fn orders_view_with_seq(
        &self,
        order_ids: &[OrderId],
    ) -> (Vec<Option<OrderView>>, u64) {
        let inner = self.inner.lock().await;
        let views = order_ids
            .iter()
            .map(|order_id| inner.state.order_view(*order_id))
            .collect();
        (views, inner.state.seq())
    }

    /// Evaluates `WaitOrders` predicates in one state-lock acquisition,
    /// cloning only orders that have satisfied their predicate.
    pub async fn wait_orders_probe_with_seq(
        &self,
        waits: &[crate::types::WaitOrder],
    ) -> (Vec<Option<OrderView>>, u64) {
        let inner = self.inner.lock().await;
        let views = waits
            .iter()
            .map(|wait| inner.state.wait_order_view(wait))
            .collect();
        (views, inner.state.seq())
    }

    /// Reads one order intent by target and engine sequence.
    pub async fn order_by_sequence(&self, target: TargetId, sequence: u64) -> Option<OrderView> {
        let inner = self.inner.lock().await;
        let order_id = inner
            .state
            .order_by_sequence(target, sequence)
            .map(|order| order.id)?;
        inner.state.order_view(order_id)
    }

    /// Replicated close-only gate for one engine target.
    pub async fn target_status(&self, target: TargetId) -> Option<crate::types::TargetStatus> {
        self.inner
            .lock()
            .await
            .state
            .target_status()
            .get(&target)
            .cloned()
    }

    /// Last applied engine event for a target/engine pair.
    pub async fn engine_cursor(
        &self,
        target: TargetId,
        engine_id: u64,
    ) -> Option<matchengine_raft::match_result::EventId> {
        self.inner
            .lock()
            .await
            .state
            .engine_cursor(target, engine_id)
    }

    /// Compact order projection for reconciliation.
    pub async fn reconcile_orders(
        &self,
        target: crate::types::TargetId,
        include_terminal: bool,
        limit: usize,
    ) -> Vec<crate::types::ReconcileOrder> {
        self.inner
            .lock()
            .await
            .state
            .reconcile_orders(target, include_terminal, limit)
    }

    /// Pending outbox records in dispatch order.
    pub async fn pending_outbox(&self, limit: usize) -> Vec<OutboxRecord> {
        self.inner.lock().await.state.pending_outbox(limit)
    }

    /// Grid list projection for one user and the applied sequence watermark
    /// under one state lock.
    pub async fn grid_list_with_seq(&self, user: u64) -> (crate::grid::GridListView, u64) {
        let inner = self.inner.lock().await;
        (inner.state.grid_views(user), inner.state.seq())
    }

    pub async fn grid_candidates_with_seq(
        &self,
        target: u64,
        after_strategy_id: u64,
        limit: usize,
    ) -> (crate::grid::GridCandidatePage, u64) {
        let inner = self.inner.lock().await;
        (
            inner
                .state
                .grid_candidates_page(target, after_strategy_id, limit),
            inner.state.seq(),
        )
    }

    /// Chronological strategy transfers plus the applied sequence watermark.
    pub async fn grid_transfers_with_seq(
        &self,
        user: u64,
        strategy_id: u64,
    ) -> (Vec<crate::grid::GridTransferRecord>, u64) {
        let inner = self.inner.lock().await;
        (
            inner.state.grid_transfers_for(user, strategy_id),
            inner.state.seq(),
        )
    }

    /// Dispatched-amend views awaiting ordered-event confirmation, with the
    /// applied sequence watermark under one state lock.
    pub async fn pending_amends_with_seq(
        &self,
        limit: usize,
    ) -> (Vec<crate::types::OrderView>, u64) {
        let inner = self.inner.lock().await;
        (inner.state.pending_amends(limit), inner.state.seq())
    }

    /// Record page and applied sequence from one state lock, used by
    /// `AwaitPending` to avoid a torn read between the emptiness check and the
    /// watch subscription.
    pub async fn claimable_outbox_page(
        &self,
        worker: u64,
        now_ms: u64,
        limit: usize,
        targets: &[TargetId],
    ) -> (Vec<OutboxRecord>, u64) {
        let inner = self.inner.lock().await;
        (
            inner
                .state
                .claimable_outbox_for_wait(worker, now_ms, limit, targets),
            inner.state.seq(),
        )
    }

    /// Applied ledger sequence. Monotonic; used as a coarse staleness clock.
    pub async fn seq(&self) -> u64 {
        self.inner.lock().await.state.seq()
    }

    async fn build_snapshot_inner(
        &mut self,
    ) -> io::Result<SnapshotOf<LedgerTypeConfig, Arc<[u8]>>> {
        let (meta, state) = {
            let inner = self.inner.lock().await;
            (
                SnapshotMetaOf::<LedgerTypeConfig> {
                    last_log_id: inner.last_applied_log,
                    last_membership: inner.last_membership.clone(),
                },
                inner.state.clone(),
            )
        };

        let dir = self.dir.clone();
        let write_meta = meta.clone();
        let data = tokio::task::spawn_blocking(move || {
            let bytes = encode_snapshot(&write_meta, &state)?;
            write_snapshot(&dir, &bytes)?;
            Ok::<_, io::Error>(Arc::<[u8]>::from(bytes))
        })
        .await
        .map_err(|error| io::Error::other(format!("snapshot task failed: {error}")))??;

        {
            let mut inner = self.inner.lock().await;
            inner.current_snapshot = Some(StoredSnapshot {
                meta: meta.clone(),
                data: data.clone(),
            });
        }

        Ok(SnapshotOf::<LedgerTypeConfig, _> {
            meta,
            snapshot: data,
        })
    }
}

impl RaftSnapshotBuilder<LedgerTypeConfig> for LedgerStateMachine {
    type SnapshotData = Arc<[u8]>;

    async fn build_snapshot(
        &mut self,
    ) -> io::Result<SnapshotOf<LedgerTypeConfig, Self::SnapshotData>> {
        self.build_snapshot_inner().await
    }
}

impl RaftStateMachine<LedgerTypeConfig> for LedgerStateMachine {
    type SnapshotData = Arc<[u8]>;
    type SnapshotBuilder = Self;

    async fn applied_state(
        &mut self,
    ) -> Result<
        (
            Option<LogIdOf<LedgerTypeConfig>>,
            StoredMembershipOf<LedgerTypeConfig>,
        ),
        io::Error,
    > {
        let inner = self.inner.lock().await;
        Ok((inner.last_applied_log, inner.last_membership.clone()))
    }

    async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
    where
        Strm: Stream<Item = Result<EntryResponder<LedgerTypeConfig>, io::Error>>
            + Unpin
            + OptionalSend,
    {
        while let Some((entry, responder)) = entries.try_next().await? {
            let (response, seq) = {
                let mut inner = self.inner.lock().await;
                inner.last_applied_log = Some(entry.log_id);

                let response = match &entry.payload {
                    EntryPayload::Blank => LedgerResponse::none(),
                    EntryPayload::Normal(command) => {
                        // Do not run the O(n) structural validation here: the
                        // command-level checks enforce the touched invariants,
                        // and full validation runs on snapshot/startup/tests.
                        let state = Arc::make_mut(&mut inner.state);
                        let response = state.apply(command);
                        for projected in state.take_projection_entries() {
                            inner.projection_journal.push(projected);
                        }
                        response
                    }
                    EntryPayload::Membership(membership) => {
                        inner.last_membership =
                            StoredMembership::new(Some(entry.log_id), membership.clone());
                        LedgerResponse::none()
                    }
                };
                (response, inner.state.seq())
            };

            self.state_watch.send_if_modified(|current| {
                // The applied sequence is monotonic; only advance. A snapshot
                // install that replaces a lagging state must not move a waiter
                // backwards.
                let changed = seq > *current;
                if changed {
                    *current = seq;
                }
                changed
            });

            if let Some(responder) = responder {
                responder.send(response);
            }
        }
        Ok(())
    }

    async fn install_snapshot(
        &mut self,
        meta: &SnapshotMetaOf<LedgerTypeConfig>,
        snapshot: Self::SnapshotData,
    ) -> Result<(), io::Error> {
        let dir = self.dir.clone();
        let write_meta = meta.clone();
        let bytes = snapshot.to_vec();
        let (state, data) = tokio::task::spawn_blocking(move || {
            let mut state = decode_snapshot::<LedgerTypeConfig>(&bytes)?;
            state
                .validate()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            write_snapshot(&dir, &bytes)?;
            state.enable_projection_journal();
            Ok::<_, io::Error>((state, Arc::<[u8]>::from(bytes)))
        })
        .await
        .map_err(|error| io::Error::other(format!("snapshot task failed: {error}")))??;

        let mut inner = self.inner.lock().await;
        inner.state = Arc::new(state);
        inner.last_applied_log = meta.last_log_id;
        inner.last_membership = meta.last_membership.clone();
        inner.current_snapshot = Some(StoredSnapshot {
            meta: write_meta,
            data,
        });
        let seq = inner.state.seq();
        inner.projection_journal.reset(seq);
        inner.projection_snapshot_cache = None;
        drop(inner);
        self.state_watch.send_if_modified(|current| {
            let changed = seq > *current;
            if changed {
                *current = seq;
            }
            changed
        });
        Ok(())
    }

    async fn get_current_snapshot(
        &mut self,
    ) -> Result<Option<SnapshotOf<LedgerTypeConfig, Self::SnapshotData>>, io::Error> {
        let inner = self.inner.lock().await;
        Ok(inner
            .current_snapshot
            .as_ref()
            .map(|snapshot| SnapshotOf::<LedgerTypeConfig, _> {
                meta: snapshot.meta.clone(),
                snapshot: snapshot.data.clone(),
            }))
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        self.clone()
    }
}

fn encode_snapshot(
    meta: &SnapshotMetaOf<LedgerTypeConfig>,
    state: &LedgerState,
) -> io::Result<Vec<u8>> {
    postcard::to_allocvec(&SnapshotFile::<LedgerTypeConfig> {
        meta: meta.clone(),
        state: state.canonical(),
    })
    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn projection_chunk(
    seq: u64,
    bytes: &[u8],
    offset: u64,
    max_bytes: usize,
) -> Result<ProjectionSnapshotChunk, String> {
    let total = bytes.len() as u64;
    if offset >= total {
        return Err(format!(
            "projection snapshot offset {offset} is past the {} byte image",
            total
        ));
    }
    let start = offset as usize;
    let end = start.saturating_add(max_bytes).min(bytes.len());
    Ok(ProjectionSnapshotChunk {
        seq,
        offset,
        next_offset: (end < bytes.len()).then_some(end as u64),
        total_len: total,
        data: bytes[start..end].to_vec(),
    })
}

fn decode_snapshot<C: RaftTypeConfig>(bytes: &[u8]) -> io::Result<LedgerState> {
    let payload: SnapshotFile<C> = postcard::from_bytes(bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok(LedgerState::from_canonical(payload.state))
}

fn write_snapshot(dir: &Path, body: &[u8]) -> io::Result<()> {
    let tmp = dir.join(format!("{SNAPSHOT_FILE}.tmp"));
    let path = dir.join(SNAPSHOT_FILE);
    let crc = crc32fast::hash(body);

    let mut file = File::create(&tmp)?;
    file.write_all(SNAPSHOT_MAGIC)?;
    file.write_all(&SNAPSHOT_VERSION.to_le_bytes())?;
    file.write_all(&crc.to_le_bytes())?;
    file.write_all(body)?;
    file.sync_all()?;
    drop(file);

    std::fs::rename(&tmp, &path)?;
    sync_dir(dir)
}

type SnapshotRecord<C> = (SnapshotMetaOf<C>, LedgerState, Arc<[u8]>);

fn read_snapshot<C: RaftTypeConfig>(dir: &Path) -> io::Result<Option<SnapshotRecord<C>>> {
    let path = dir.join(SNAPSHOT_FILE);
    let mut file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };

    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    if bytes.len() < SNAPSHOT_HEADER_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ledger snapshot is shorter than its header",
        ));
    }
    if &bytes[..SNAPSHOT_MAGIC.len()] != SNAPSHOT_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ledger snapshot magic mismatch",
        ));
    }
    let version_offset = SNAPSHOT_MAGIC.len();
    let version = u32::from_le_bytes(
        bytes[version_offset..version_offset + 4]
            .try_into()
            .expect("slice length checked"),
    );
    if version != SNAPSHOT_VERSION
        && version != SNAPSHOT_VERSION_V13
        && version != SNAPSHOT_VERSION_V12
        && version != SNAPSHOT_VERSION_V11
        && version != SNAPSHOT_VERSION_V10
        && version != SNAPSHOT_VERSION_V9
        && version != SNAPSHOT_VERSION_V8
        && version != SNAPSHOT_VERSION_V7
        && version != SNAPSHOT_VERSION_V6
        && version != SNAPSHOT_VERSION_V5
        && version != SNAPSHOT_VERSION_V4
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported ledger snapshot version {version}"),
        ));
    }
    let crc_offset = version_offset + 4;
    let expected_crc = u32::from_le_bytes(
        bytes[crc_offset..crc_offset + 4]
            .try_into()
            .expect("slice length checked"),
    );
    let body = &bytes[SNAPSHOT_HEADER_LEN..];
    let actual_crc = crc32fast::hash(body);
    if actual_crc != expected_crc {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ledger snapshot CRC mismatch",
        ));
    }

    let (meta, state) = if version == SNAPSHOT_VERSION_V13 {
        let payload: SnapshotFileV13<C> = postcard::from_bytes(body)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        (
            payload.meta,
            LedgerState::from_canonical(payload.state.into()),
        )
    } else if version == SNAPSHOT_VERSION_V12 {
        let payload: SnapshotFileV12<C> = postcard::from_bytes(body)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        (
            payload.meta,
            LedgerState::from_canonical(payload.state.into()),
        )
    } else if version == SNAPSHOT_VERSION_V11 {
        let payload: SnapshotFileV11<C> = postcard::from_bytes(body)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        (
            payload.meta,
            LedgerState::from_canonical(payload.state.into()),
        )
    } else if version == SNAPSHOT_VERSION_V10 {
        let payload: SnapshotFileV10<C> = postcard::from_bytes(body)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        (
            payload.meta,
            LedgerState::from_canonical(payload.state.into()),
        )
    } else if version == SNAPSHOT_VERSION_V9 || version == SNAPSHOT_VERSION_V8 {
        let payload: SnapshotFileV9<C> = postcard::from_bytes(body)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        (
            payload.meta,
            LedgerState::from_canonical(payload.state.into()),
        )
    } else if version == SNAPSHOT_VERSION_V4 {
        let payload: SnapshotFileV4<C> = postcard::from_bytes(body)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        (
            payload.meta,
            LedgerState::from_canonical(payload.state.into()),
        )
    } else if version == SNAPSHOT_VERSION_V7 {
        let payload: SnapshotFileV7<C> = postcard::from_bytes(body)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        (
            payload.meta,
            LedgerState::from_canonical(payload.state.into()),
        )
    } else if version == SNAPSHOT_VERSION_V6 {
        let payload: SnapshotFileV6<C> = postcard::from_bytes(body)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        (
            payload.meta,
            LedgerState::from_canonical(payload.state.into()),
        )
    } else if version == SNAPSHOT_VERSION_V5 {
        let payload: SnapshotFileV5<C> = postcard::from_bytes(body)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        (
            payload.meta,
            LedgerState::from_canonical(payload.state.into()),
        )
    } else {
        // Current v13 adds grid fill/admission state; v12 decodes above.
        let payload: SnapshotFile<C> = postcard::from_bytes(body)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        (payload.meta, LedgerState::from_canonical(payload.state))
    };
    Ok(Some((meta, state, Arc::<[u8]>::from(body.to_vec()))))
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// Write a canonical snapshot for a benchmark fixture without going through a
/// live Raft group. Used by `benches/accounts.rs`; not part of the service API.
#[cfg(feature = "bench-support")]
pub fn write_benchmark_snapshot(dir: &Path, state: &LedgerState) -> io::Result<usize> {
    std::fs::create_dir_all(dir)?;
    let meta = SnapshotMetaOf::<LedgerTypeConfig>::default();
    let bytes = encode_snapshot(&meta, state)?;
    let len = bytes.len();
    write_snapshot(dir, &bytes)?;
    Ok(len)
}

#[cfg(feature = "bench-support")]
impl LedgerStateMachine {
    /// Apply commands directly to the restored state for a benchmark soak.
    pub async fn apply_commands_for_bench(
        &self,
        commands: &[crate::types::LedgerCommand],
    ) -> Vec<LedgerResponse> {
        let mut inner = self.inner.lock().await;
        commands
            .iter()
            .map(|command| {
                let state = Arc::make_mut(&mut inner.state);
                let response = state.apply(command);
                let _ = state.take_projection_entries();
                response
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use matchengine_raft::order_book::Fixed;
    use matchengine_raft::order_book::Order;
    use matchengine_raft::order_book::OrderSide;

    use crate::types::LedgerCommand;
    use crate::types::OrderState;
    use crate::types::OutboxKind;
    use crate::types::OutboxState;

    fn meta() -> SnapshotMetaOf<LedgerTypeConfig> {
        SnapshotMetaOf::<LedgerTypeConfig> {
            last_log_id: None,
            last_membership: StoredMembership::default(),
        }
    }

    #[tokio::test]
    async fn snapshot_preserves_fill_history_after_orders_are_gone() {
        let dir = std::env::temp_dir().join(format!(
            "spot-history-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut machine = LedgerStateMachine::open(&dir).unwrap();
        let mut previous_size = 0;
        for fills in [0, 1_000, 10_000] {
            // Isolate deduplication history from the orders and holds it outlives.
            let mut canonical = LedgerState::default().canonical();
            canonical.seen_fills = (1..=fills).map(|i| ((1, 1, i, 0), i)).collect();
            let state = LedgerState::from_canonical(canonical);
            let expected = state.state_hash().unwrap();
            machine.inner.lock().await.state = Arc::new(state);

            let snapshot = machine.build_snapshot().await.unwrap();
            let bytes = snapshot.snapshot.len();
            assert!(bytes > previous_size);
            previous_size = bytes;
            let restored = LedgerStateMachine::open(&dir).unwrap();
            assert_eq!(restored.state().await.state_hash().unwrap(), expected);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn v8_snapshot_preserves_client_order_ids() {
        let mut state = LedgerState::default();
        let mut order = Order::new(
            OrderSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(1),
            0,
        );
        order.symbol_id = 1;
        assert!(
            state
                .apply(&LedgerCommand::Deposit {
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(1_000),
                    external_ref: 1,
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&LedgerCommand::PlaceIntentWithClientOrderId {
                    order_id: 10,
                    client_key: 11,
                    user: 7,
                    target: 1,
                    side: crate::types::OrderSide::Buy,
                    base_asset: 1,
                    quote_asset: 2,
                    price: Fixed::from_units(100),
                    volume: Fixed::from_units(1),
                    hold_id: 12,
                    hold_asset: 2,
                    hold_amount: Fixed::from_units(100),
                    client_order_id: "spot-client-1".to_string(),
                    engine_order: order,
                })
                .is_ok()
        );
        assert_eq!(
            state.order_view(10).unwrap().client_order_id.as_deref(),
            Some("spot-client-1")
        );
        let body = encode_snapshot(&meta(), &state).unwrap();
        let loaded = decode_snapshot::<LedgerTypeConfig>(&body).unwrap();
        assert_eq!(
            loaded.order_view(10).unwrap().client_order_id.as_deref(),
            Some("spot-client-1")
        );
        loaded.validate().unwrap();
    }

    #[test]
    fn v7_snapshot_round_trips_a_quarantined_outbox_and_lease() {
        let mut state = LedgerState::default();
        assert!(
            state
                .apply(&LedgerCommand::Deposit {
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(1_000),
                    external_ref: 1,
                })
                .is_ok()
        );
        let mut order = Order::new(
            OrderSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(1),
            0,
        );
        order.symbol_id = 1;
        assert!(
            state
                .apply(&LedgerCommand::PlaceIntent {
                    order_id: 10,
                    client_key: 11,
                    user: 7,
                    target: 1,
                    side: crate::types::OrderSide::Buy,
                    base_asset: 1,
                    quote_asset: 2,
                    price: Fixed::from_units(100),
                    volume: Fixed::from_units(1),
                    hold_id: 12,
                    hold_asset: 2,
                    hold_amount: Fixed::from_units(100),
                    engine_order: order,
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&LedgerCommand::QuarantineOutbox {
                    order_id: 10,
                    kind: OutboxKind::Submit,
                    reason: "test".to_string(),
                })
                .is_ok()
        );

        // A second pending order is claimed so the v6 snapshot carries a lease.
        let mut pending = Order::new(
            OrderSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(1),
            0,
        );
        pending.symbol_id = 1;
        assert!(
            state
                .apply(&LedgerCommand::PlaceIntent {
                    order_id: 20,
                    client_key: 21,
                    user: 7,
                    target: 1,
                    side: crate::types::OrderSide::Buy,
                    base_asset: 1,
                    quote_asset: 2,
                    price: Fixed::from_units(100),
                    volume: Fixed::from_units(1),
                    hold_id: 22,
                    hold_asset: 2,
                    hold_amount: Fixed::from_units(100),
                    engine_order: pending,
                })
                .is_ok()
        );
        let claim = state.apply(&LedgerCommand::ClaimOutbox {
            worker: 9,
            now_ms: 1_000,
            lease_ms: 5_000,
            limit: 10,
            targets: Vec::new(),
        });
        assert!(claim.is_ok(), "{claim}");
        assert_eq!(1, claim.records.len());
        assert!(state.outbox_lease(20, OutboxKind::Submit).is_some());

        let body = encode_snapshot(&meta(), &state).unwrap();
        let loaded = decode_snapshot::<LedgerTypeConfig>(&body).unwrap();
        assert_eq!(loaded.order(10).unwrap().state, OrderState::Unknown);
        assert_eq!(
            loaded
                .outbox()
                .get(&(10, OutboxKind::Submit))
                .unwrap()
                .state,
            OutboxState::Quarantined
        );
        assert!(
            loaded
                .pending_outbox(10)
                .iter()
                .all(|record| record.order_id != 10)
        );
        assert_eq!(loaded.held(7, 2), Fixed::from_units(200));
        let lease = loaded
            .outbox_lease(20, OutboxKind::Submit)
            .expect("v6 snapshot must preserve the replicated lease");
        assert_eq!(9, lease.owner);
        assert_eq!(6_000, lease.expires_at_ms);
        loaded.validate().unwrap();
    }

    #[test]
    fn reads_a_v11_snapshot_and_drops_unscoped_seen_fills() {
        let dir = std::env::temp_dir().join(format!(
            "matchengine-ledger-snapshot-v11-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut state = LedgerState::default();
        assert!(
            state
                .apply(&LedgerCommand::Deposit {
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(100),
                    external_ref: 1,
                })
                .is_ok()
        );
        let mut canonical = state.canonical();
        canonical.seen_fills = vec![((1, 0, 74, 0), 123)];
        let old_state: CanonicalStateV11 = canonical.into();
        let body = postcard::to_allocvec(&SnapshotFileV11::<LedgerTypeConfig> {
            meta: SnapshotMetaOf::<LedgerTypeConfig> {
                last_log_id: None,
                last_membership: StoredMembership::default(),
            },
            state: old_state,
        })
        .unwrap();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(SNAPSHOT_MAGIC);
        bytes.extend_from_slice(&SNAPSHOT_VERSION_V11.to_le_bytes());
        bytes.extend_from_slice(&crc32fast::hash(&body).to_le_bytes());
        bytes.extend_from_slice(&body);
        std::fs::write(dir.join(SNAPSHOT_FILE), bytes).unwrap();

        let (_, loaded, _) = read_snapshot::<LedgerTypeConfig>(&dir).unwrap().unwrap();
        loaded.validate().unwrap();
        assert_eq!(loaded.seq(), 1);
        assert_eq!(loaded.accounts().len(), 2);
        assert!(
            loaded.canonical().seen_fills.is_empty(),
            "legacy unscoped seen_fills keys must not survive the v12 migration"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reads_a_v12_snapshot_and_defaults_grid_fill_and_admission_fields() {
        let dir = std::env::temp_dir().join(format!(
            "matchengine-ledger-snapshot-v12-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut state = LedgerState::default();
        assert!(
            state
                .apply(&LedgerCommand::Deposit {
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(100),
                    external_ref: 1,
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&LedgerCommand::SetGridPolicy {
                    enabled: true,
                    max_grids_per_user: 3,
                    max_children_per_grid: 8,
                    max_active_grids: 20,
                })
                .is_ok()
        );
        let old_state: CanonicalStateV12 = state.canonical().into();
        let body = postcard::to_allocvec(&SnapshotFileV12::<LedgerTypeConfig> {
            meta: SnapshotMetaOf::<LedgerTypeConfig> {
                last_log_id: None,
                last_membership: StoredMembership::default(),
            },
            state: old_state,
        })
        .unwrap();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(SNAPSHOT_MAGIC);
        bytes.extend_from_slice(&SNAPSHOT_VERSION_V12.to_le_bytes());
        bytes.extend_from_slice(&crc32fast::hash(&body).to_le_bytes());
        bytes.extend_from_slice(&body);
        std::fs::write(dir.join(SNAPSHOT_FILE), bytes).unwrap();

        let (_, loaded, _) = read_snapshot::<LedgerTypeConfig>(&dir).unwrap().unwrap();
        loaded.validate().unwrap();
        assert_eq!(loaded.seq(), 2);
        let view = loaded.grid_views(7);
        assert!(view.policy.enabled);
        assert_eq!(view.policy.max_grids_per_user, 3);
        assert_eq!(view.policy.max_children_per_grid, 8);
        assert_eq!(view.policy.max_active_grids, 20);
        assert_eq!(view.policy.max_grids_per_symbol, 200);
        assert!(view.policy.entries_enabled);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reads_a_v6_snapshot_body_with_the_v7_decoder() {
        let dir = std::env::temp_dir().join(format!(
            "matchengine-ledger-snapshot-v6-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let state = LedgerState::default();
        let body = postcard::to_allocvec(&SnapshotFileV6::<LedgerTypeConfig> {
            meta: SnapshotMetaOf::<LedgerTypeConfig> {
                last_log_id: None,
                last_membership: StoredMembership::default(),
            },
            state: state.canonical().into(),
        })
        .unwrap();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(SNAPSHOT_MAGIC);
        bytes.extend_from_slice(&SNAPSHOT_VERSION_V6.to_le_bytes());
        bytes.extend_from_slice(&crc32fast::hash(&body).to_le_bytes());
        bytes.extend_from_slice(&body);
        std::fs::write(dir.join(SNAPSHOT_FILE), bytes).unwrap();

        let (meta, loaded, _) = read_snapshot::<LedgerTypeConfig>(&dir).unwrap().unwrap();
        assert!(meta.last_log_id.is_none());
        assert_eq!(loaded.seq(), state.seq());
        assert_eq!(loaded.stats().terminal_watermark, 0);
        loaded.validate().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reads_a_v5_snapshot_body_with_the_v7_decoder() {
        let dir = std::env::temp_dir().join(format!(
            "matchengine-ledger-snapshot-v5-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let state = LedgerState::default();
        let body = postcard::to_allocvec(&SnapshotFileV5::<LedgerTypeConfig> {
            meta: SnapshotMetaOf::<LedgerTypeConfig> {
                last_log_id: None,
                last_membership: StoredMembership::default(),
            },
            state: state.canonical().into(),
        })
        .unwrap();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(SNAPSHOT_MAGIC);
        bytes.extend_from_slice(&SNAPSHOT_VERSION_V5.to_le_bytes());
        bytes.extend_from_slice(&crc32fast::hash(&body).to_le_bytes());
        bytes.extend_from_slice(&body);
        std::fs::write(dir.join(SNAPSHOT_FILE), bytes).unwrap();

        let (meta, loaded, _) = read_snapshot::<LedgerTypeConfig>(&dir).unwrap().unwrap();
        assert!(meta.last_log_id.is_none());
        assert_eq!(loaded.seq(), state.seq());
        loaded.validate().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn projection_feed_tails_entries_and_resyncs_from_a_snapshot() {
        let dir = std::env::temp_dir().join(format!(
            "matchengine-ledger-projection-feed-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut machine = LedgerStateMachine::open(&dir).unwrap();
        {
            let mut inner = machine.inner.lock().await;
            let state = Arc::make_mut(&mut inner.state);
            let response = state.apply(&LedgerCommand::Deposit {
                user: 7,
                asset: 2,
                amount: Fixed::from_units(100),
                external_ref: 1,
            });
            assert!(response.is_ok());
            for entry in state.take_projection_entries() {
                inner.projection_journal.push(entry);
            }
        }
        let page = machine.projection_feed(0, 10).await;
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].seq, 1);
        assert!(page.snapshot.is_none());
        assert_eq!(page.head_seq, 1);
        assert_eq!(page.floor_seq, 0);

        let page = machine.projection_feed(1, 10).await;
        assert!(page.is_up_to_date());

        // A caller ahead of the ledger gets a snapshot instead of silent
        // divergence.
        let ahead = machine.projection_feed(2, 10).await;
        assert_eq!(ahead.snapshot.as_ref().unwrap().seq, 1);
        assert_eq!(ahead.snapshot.as_ref().unwrap().accounts.len(), 2);

        // Persist a snapshot at seq 1; a fresh process starts with floor=1, so
        // an old checkpoint 0 must resync from the full snapshot.
        let _ = machine.build_snapshot().await.unwrap();
        let reopened = LedgerStateMachine::open(&dir).unwrap();
        let resync = reopened.projection_feed(0, 10).await;
        assert!(resync.entries.is_empty());
        assert_eq!(resync.snapshot.as_ref().unwrap().seq, 1);
        assert_eq!(reopened.projection_feed(1, 10).await.entries.len(), 0);
        assert!(reopened.projection_feed(1, 10).await.snapshot.is_none());

        {
            let mut inner = reopened.inner.lock().await;
            let state = Arc::make_mut(&mut inner.state);
            let response = state.apply(&LedgerCommand::Deposit {
                user: 8,
                asset: 2,
                amount: Fixed::from_units(20),
                external_ref: 2,
            });
            assert!(response.is_ok());
            for entry in state.take_projection_entries() {
                inner.projection_journal.push(entry);
            }
        }
        let tail = reopened.projection_feed(1, 10).await;
        assert_eq!(tail.entries.len(), 1);
        assert_eq!(tail.entries[0].seq, 2);
        assert!(tail.snapshot.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn projection_resync_reassembles_chunked_snapshot() {
        let dir = std::env::temp_dir().join(format!(
            "matchengine-ledger-projection-chunks-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut machine = LedgerStateMachine::open(&dir).unwrap();
        {
            let mut inner = machine.inner.lock().await;
            let state = Arc::make_mut(&mut inner.state);
            assert!(
                state
                    .apply(&LedgerCommand::Deposit {
                        user: 7,
                        asset: 2,
                        amount: Fixed::from_units(100),
                        external_ref: 1,
                    })
                    .is_ok()
            );
            for entry in state.take_projection_entries() {
                inner.projection_journal.push(entry);
            }
        }
        let _ = machine.build_snapshot().await.unwrap();
        let reopened = LedgerStateMachine::open(&dir).unwrap();
        let page = reopened.projection_feed_tail(0, 10).await;
        assert!(page.needs_snapshot(), "restart puts checkpoint below floor");
        let mut seq = 0;
        let mut offset = 0;
        let mut bytes = Vec::new();
        loop {
            let chunk = reopened
                .projection_snapshot_chunk(seq, offset, 8)
                .await
                .unwrap();
            if seq == 0 || offset != chunk.offset {
                seq = chunk.seq;
                bytes.clear();
            }
            bytes.extend_from_slice(&chunk.data);
            match chunk.next_offset {
                Some(next) => offset = next,
                None => break,
            }
        }
        let snapshot: crate::projection::ProjectionSnapshot = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(snapshot.seq, 1);
        assert_eq!(snapshot.accounts.len(), 2);
        let restarted = reopened
            .projection_snapshot_chunk(seq, u64::MAX, 8)
            .await
            .unwrap();
        assert_eq!(restarted.offset, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn snapshot_capture_is_isolated_from_later_cow_apply() {
        let dir = std::env::temp_dir().join(format!(
            "matchengine-ledger-cow-snapshot-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut machine = LedgerStateMachine::open(&dir).unwrap();
        {
            let mut inner = machine.inner.lock().await;
            let state = Arc::make_mut(&mut inner.state);
            assert!(
                state
                    .apply(&LedgerCommand::Deposit {
                        user: 7,
                        asset: 2,
                        amount: Fixed::from_units(100),
                        external_ref: 1,
                    })
                    .is_ok()
            );
            let _ = state.take_projection_entries();
        }
        let captured = machine.build_snapshot().await.unwrap();
        let before = decode_snapshot::<LedgerTypeConfig>(&captured.snapshot).unwrap();
        {
            let mut inner = machine.inner.lock().await;
            let state = Arc::make_mut(&mut inner.state);
            assert!(
                state
                    .apply(&LedgerCommand::Deposit {
                        user: 8,
                        asset: 2,
                        amount: Fixed::from_units(25),
                        external_ref: 2,
                    })
                    .is_ok()
            );
            let _ = state.take_projection_entries();
        }
        assert_eq!(before.seq(), 1);
        assert_eq!(before.available(7, 2), Fixed::from_units(100));
        assert_eq!(before.available(8, 2), Fixed::ZERO);
        let current = machine.state().await;
        assert_eq!(current.seq(), 2);
        assert_eq!(current.available(8, 2), Fixed::from_units(25));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_a_v13_snapshot_and_defaults_transfer_receipts() {
        let dir = std::env::temp_dir().join(format!(
            "matchengine-ledger-snapshot-v13-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let state = LedgerState::default();
        let old_state: CanonicalStateV13 = state.canonical().into();
        let body = postcard::to_allocvec(&SnapshotFileV13::<LedgerTypeConfig> {
            meta: SnapshotMetaOf::<LedgerTypeConfig> {
                last_log_id: None,
                last_membership: StoredMembership::default(),
            },
            state: old_state,
        })
        .unwrap();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(SNAPSHOT_MAGIC);
        bytes.extend_from_slice(&SNAPSHOT_VERSION_V13.to_le_bytes());
        bytes.extend_from_slice(&crc32fast::hash(&body).to_le_bytes());
        bytes.extend_from_slice(&body);
        std::fs::write(dir.join(SNAPSHOT_FILE), bytes).unwrap();
        let (_, loaded, _) = read_snapshot::<LedgerTypeConfig>(&dir).unwrap().unwrap();
        loaded.validate().unwrap();
        assert!(loaded.canonical().grid_transfer_receipts.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn projection_journal_bounds_entries_and_advances_floor() {
        let mut journal = ProjectionJournal::new(0);
        for seq in 1..=(PROJECTION_JOURNAL_MAX_ENTRIES as u64 + 1) {
            journal.push(ProjectionEntry {
                seq,
                entry_no: 0,
                ok: true,
                command_payload: Vec::new(),
                response_payload: Vec::new(),
                delta: crate::projection::ProjectionDelta::default(),
            });
        }
        assert_eq!(journal.entries.len(), PROJECTION_JOURNAL_MAX_ENTRIES);
        assert_eq!(journal.floor_seq, 1);
        let page = journal.after(1, 2, PROJECTION_PAGE_MAX_BYTES);
        assert_eq!(page.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![2, 3]);
        assert!(
            journal
                .after(u64::MAX, 10, PROJECTION_PAGE_MAX_BYTES)
                .is_empty()
        );
        journal.reset(50);
        assert_eq!(journal.floor_seq, 50);
        assert!(journal.entries.is_empty());
        assert_eq!(journal.bytes, 0);
    }

    #[test]
    fn projection_page_respects_byte_budget_but_never_stalls() {
        let mut journal = ProjectionJournal::new(0);
        for seq in 1..=3u64 {
            journal.push(ProjectionEntry {
                seq,
                entry_no: 0,
                ok: true,
                command_payload: vec![seq as u8; 64],
                response_payload: Vec::new(),
                delta: crate::projection::ProjectionDelta::default(),
            });
        }
        let single = ProjectionJournal::entry_size(&journal.entries[0]);
        // A budget for two entries returns exactly two and leaves the third
        // for the next page.
        let page = journal.after(0, 10, single * 2);
        assert_eq!(
            page.iter().map(|entry| entry.seq).collect::<Vec<_>>(),
            vec![1, 2]
        );
        // A budget smaller than one entry still makes progress one entry at a
        // time instead of returning an empty page forever.
        let page = journal.after(0, 10, 1);
        assert_eq!(
            page.iter().map(|entry| entry.seq).collect::<Vec<_>>(),
            vec![1]
        );
    }

    #[test]
    fn reads_a_v4_snapshot_body_with_the_v7_decoder() {
        let dir = std::env::temp_dir().join(format!(
            "matchengine-ledger-snapshot-v4-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let state = LedgerState::default();
        let body = postcard::to_allocvec(&SnapshotFileV4::<LedgerTypeConfig> {
            meta: SnapshotMetaOf::<LedgerTypeConfig> {
                last_log_id: None,
                last_membership: StoredMembership::default(),
            },
            state: state.canonical().into(),
        })
        .unwrap();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(SNAPSHOT_MAGIC);
        bytes.extend_from_slice(&SNAPSHOT_VERSION_V4.to_le_bytes());
        bytes.extend_from_slice(&crc32fast::hash(&body).to_le_bytes());
        bytes.extend_from_slice(&body);
        std::fs::write(dir.join(SNAPSHOT_FILE), bytes).unwrap();

        let (meta, loaded, _) = read_snapshot::<LedgerTypeConfig>(&dir).unwrap().unwrap();
        assert!(meta.last_log_id.is_none());
        assert_eq!(loaded.seq(), state.seq());
        loaded.validate().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }
}
