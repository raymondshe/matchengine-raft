//! Raft state machine backed by the perp ledger's persistent snapshot.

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

use crate::PerpTypeConfig;
use crate::projection::ProjectionEntry;
use crate::projection::ProjectionFeedPage;
use crate::projection::ProjectionSnapshotChunk;
use crate::state::CanonicalState;
use crate::state::CanonicalStateV6;
use crate::state::CanonicalStateV8;
use crate::state::PerpState;
use crate::types::AccountView;
use crate::types::BindingPage;
use crate::types::ConditionalOrder;
use crate::types::DecisionRecord;
use crate::types::FundingState;
use crate::types::InstrumentId;
use crate::types::InstrumentRiskView;
use crate::types::InstrumentSpec;
use crate::types::InsuranceFund;
use crate::types::MarkPoint;
use crate::types::OrderId;
use crate::types::OrderView;
use crate::types::OutboxRecord;
use crate::types::PerpResponse;
use crate::types::PerpStats;
use crate::types::PositionRisk;
use crate::types::PositionView;
use crate::types::RiskOrderView;
use crate::types::RouterBinding;
use crate::types::TargetId;
use crate::types::TargetStatus;

const SNAPSHOT_FILE: &str = "current.snap";
const SNAPSHOT_MAGIC: &[u8; 8] = b"MRPPSNAP";
/// Perp ledger snapshot schema v8 adds the engine-order ADL/backstop auction
/// semantics. v9 adds the durable `order_id -> clientOrderId` mapping; v8
/// bodies use their explicit canonical shape because postcard has no field
/// defaults, and v6 bodies migrate through their own shape and prune terminal
/// history on open.
const SNAPSHOT_VERSION: u32 = 9;
const SNAPSHOT_VERSION_V8: u32 = 8;
const SNAPSHOT_VERSION_V7: u32 = 7;
const SNAPSHOT_VERSION_V6: u32 = 6;
const SNAPSHOT_HEADER_LEN: usize = SNAPSHOT_MAGIC.len() + 4 + 4;

/// Bounded in-memory journal of committed projection entries. Entries older
/// than the floor are no longer available; a lagging projector receives a
/// full snapshot instead.
const PROJECTION_JOURNAL_MAX_ENTRIES: usize = 4096;
const PROJECTION_JOURNAL_MAX_BYTES: usize = 16 * 1024 * 1024;
/// Soft response budget for one `ProjectionFeed` entry page. The perp gRPC
/// limit is 64 MiB; one oversized entry is still returned alone.
const PROJECTION_PAGE_MAX_BYTES: usize = 32 * 1024 * 1024;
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
            + entry.delta.orders.len() * 1024
            + entry.delta.fills.len() * 512
            + entry.delta.transfers.len() * 384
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

#[derive(Debug)]
pub struct StoredSnapshot {
    pub meta: SnapshotMetaOf<PerpTypeConfig>,
    pub data: Arc<[u8]>,
}

struct Inner {
    /// Shared with snapshot capture; the next apply does the copy-on-write.
    state: Arc<PerpState>,
    last_applied_log: Option<LogIdOf<PerpTypeConfig>>,
    last_membership: StoredMembershipOf<PerpTypeConfig>,
    current_snapshot: Option<StoredSnapshot>,
    projection_journal: ProjectionJournal,
    projection_snapshot_cache: Option<ProjectionSnapshotCache>,
}

struct ProjectionSnapshotCache {
    seq: u64,
    bytes: Arc<[u8]>,
}

/// Replicated perp ledger state machine. Cloning shares the same state and is
/// used by OpenRaft's snapshot builder and the read API.
#[derive(Clone)]
pub struct PerpStateMachine {
    dir: PathBuf,
    inner: Arc<Mutex<Inner>>,
    /// Applied sequence. Read/wait paths use it as a coarse wakeup clock.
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
struct SnapshotFileV8<C: RaftTypeConfig> {
    meta: SnapshotMetaOf<C>,
    state: CanonicalStateV8,
}

#[derive(Serialize, Deserialize)]
#[serde(bound = "")]
struct SnapshotFileV6<C: RaftTypeConfig> {
    meta: SnapshotMetaOf<C>,
    state: CanonicalStateV6,
}

impl PerpStateMachine {
    pub fn open(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;

        let (state, last_applied_log, last_membership, current_snapshot) =
            match read_snapshot::<PerpTypeConfig>(&dir)? {
                Some((meta, state, data)) => (
                    state,
                    meta.last_log_id,
                    meta.last_membership.clone(),
                    Some(StoredSnapshot { meta, data }),
                ),
                None => (
                    PerpState::default(),
                    None,
                    StoredMembership::default(),
                    None,
                ),
            };

        state
            .validate()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let mut state = state;
        state.enable_projection_journal();
        let seq = state.seq();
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

    pub async fn state(&self) -> PerpState {
        self.inner.lock().await.state.as_ref().clone()
    }

    pub async fn seq(&self) -> u64 {
        self.inner.lock().await.state.seq()
    }

    pub fn subscribe_state(&self) -> watch::Receiver<u64> {
        self.state_watch.subscribe()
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

    /// Entries-only variant used by the gRPC path; when the caller is outside
    /// the journal it returns an empty page with `needs_snapshot() == true`.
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
                .map_err(|error| format!("encode perp projection snapshot: {error}"))
        })
        .await
        .map_err(|error| format!("perp projection snapshot task: {error}"))??;
        let mut inner = self.inner.lock().await;
        inner.projection_snapshot_cache = Some(ProjectionSnapshotCache {
            seq,
            bytes: Arc::clone(&bytes),
        });
        projection_chunk(seq, &bytes, 0, max_bytes)
    }

    /// Canonical logical state digest for backup/restore drills.
    pub async fn state_digest(&self) -> matchengine_raft::store::backup::StateDigest {
        let state = self.state().await;
        let stats = state.stats();
        let hash = blake3::Hash::from_bytes(state.state_hash())
            .to_hex()
            .to_string();
        let counts = std::collections::BTreeMap::from([
            ("accounts".to_string(), stats.accounts),
            ("holds".to_string(), stats.holds),
            ("instruments".to_string(), stats.instruments),
            ("positions".to_string(), stats.positions),
            ("orders".to_string(), stats.orders),
            ("conditionalOrders".to_string(), stats.conditional_orders),
            ("decisions".to_string(), stats.decisions),
            ("bindings".to_string(), stats.bindings),
            ("pendingOutbox".to_string(), stats.pending_outbox),
            ("outboxLeases".to_string(), stats.outbox_leases),
            ("fundingSweeps".to_string(), stats.funding_sweeps),
            ("insurancePools".to_string(), stats.insurance_pools),
            ("liquidations".to_string(), stats.liquidations),
            ("bridgePending".to_string(), stats.bridge_pending),
            ("bridgeComplete".to_string(), stats.bridge_complete),
            ("bridgeFailed".to_string(), stats.bridge_failed),
        ]);
        matchengine_raft::store::backup::StateDigest {
            hash,
            seq: stats.seq,
            counts,
        }
    }

    pub async fn stats(&self) -> PerpStats {
        self.inner.lock().await.state.stats()
    }

    pub async fn account_view(&self, user: u64, asset: u32) -> AccountView {
        self.inner.lock().await.state.account_view(user, asset)
    }

    /// Remaining collateral held by one order hold. Exposed as the additive
    /// `hold:<id>` read key so the BFF can size amend deltas from the live
    /// reserve after partial fills instead of the un-reduced original hold.
    pub async fn hold_remaining(
        &self,
        hold_id: crate::types::HoldId,
    ) -> Option<matchengine_raft::order_book::Fixed> {
        self.inner.lock().await.state.hold_remaining(hold_id)
    }

    pub async fn order_view(&self, order_id: OrderId) -> Option<OrderView> {
        self.inner.lock().await.state.order_view(order_id)
    }

    /// Batched order views in request order under one state lock.
    pub async fn order_views(&self, order_ids: &[OrderId]) -> Vec<Option<OrderView>> {
        let inner = self.inner.lock().await;
        order_ids
            .iter()
            .map(|order_id| inner.state.order_view(*order_id))
            .collect()
    }

    /// Reads a view page and its applied-sequence watermark under one lock.
    pub async fn order_views_with_seq(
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

    pub async fn order_by_sequence(&self, target: TargetId, sequence: u64) -> Option<OrderView> {
        self.inner
            .lock()
            .await
            .state
            .order_by_sequence(target, sequence)
    }

    pub async fn order_by_client_key(&self, user: u64, client_key: u128) -> Option<OrderView> {
        self.inner
            .lock()
            .await
            .state
            .order_by_client_key(user, client_key)
    }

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

    pub async fn pending_outbox(&self, limit: usize) -> Vec<OutboxRecord> {
        self.inner.lock().await.state.pending_outbox(limit)
    }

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

    pub async fn position_view(&self, user: u64, instrument: InstrumentId) -> Option<PositionView> {
        self.inner
            .lock()
            .await
            .state
            .position_view(user, instrument)
    }

    pub async fn positions_view(&self, user: u64) -> Vec<PositionView> {
        self.inner.lock().await.state.positions_view(user)
    }

    pub async fn positions_page(&self, limit: usize) -> Vec<PositionView> {
        self.inner.lock().await.state.positions_page(limit)
    }

    pub async fn orders_page(&self, limit: usize) -> Vec<OrderView> {
        self.inner.lock().await.state.orders_page(limit)
    }

    pub async fn orders_for_user_before(
        &self,
        user: u64,
        before_seq: u64,
        limit: usize,
    ) -> Vec<OrderView> {
        self.inner
            .lock()
            .await
            .state
            .orders_for_user_before(user, before_seq, limit)
    }

    pub async fn instruments_view(&self) -> Vec<InstrumentSpec> {
        self.inner.lock().await.state.instruments_view()
    }

    pub async fn accounts_page(&self, limit: usize) -> Vec<crate::state::AccountRow> {
        self.inner.lock().await.state.accounts_page(limit)
    }

    pub async fn user_state_view(
        &self,
        user: u64,
        asset: u32,
        instrument: u32,
        conditional_limit: usize,
        transfer_limit: usize,
    ) -> crate::types::UserStateView {
        self.inner.lock().await.state.user_state_view(
            user,
            asset,
            instrument,
            conditional_limit,
            transfer_limit,
        )
    }

    pub async fn instrument_view(&self, instrument: InstrumentId) -> Option<InstrumentSpec> {
        self.inner.lock().await.state.instrument(instrument)
    }

    pub async fn mark_view(&self, instrument: InstrumentId) -> Option<MarkPoint> {
        self.inner.lock().await.state.mark_view(instrument)
    }

    pub async fn funding_view(&self, instrument: InstrumentId) -> Option<FundingState> {
        self.inner.lock().await.state.funding_view(instrument)
    }

    pub async fn funding_sweep_view(
        &self,
        instrument: InstrumentId,
        epoch: u64,
    ) -> Option<crate::types::FundingSweep> {
        self.inner
            .lock()
            .await
            .state
            .funding_sweep_view(instrument, epoch)
    }

    pub async fn insurance_view(&self, pool: u32) -> Option<InsuranceFund> {
        self.inner.lock().await.state.insurance_view(pool)
    }

    pub async fn instrument_risk(&self, instrument: InstrumentId) -> Option<InstrumentRiskView> {
        self.inner.lock().await.state.instrument_risk(instrument)
    }

    pub async fn position_risk(
        &self,
        user: u64,
        instrument: InstrumentId,
        mark: matchengine_raft::order_book::Fixed,
    ) -> Option<PositionRisk> {
        self.inner
            .lock()
            .await
            .state
            .position_risk(user, instrument, mark)
    }

    pub async fn liquidation_candidates(
        &self,
        instrument: InstrumentId,
        mark: matchengine_raft::order_book::Fixed,
        limit: usize,
    ) -> Vec<PositionRisk> {
        self.inner
            .lock()
            .await
            .state
            .liquidation_candidates(instrument, mark, limit)
    }

    pub async fn risk_orders(&self, instrument: InstrumentId, limit: usize) -> Vec<RiskOrderView> {
        self.inner
            .lock()
            .await
            .state
            .risk_orders(instrument, limit)
            .into_iter()
            .map(RiskOrderView::from)
            .collect()
    }

    pub async fn conditional(&self, order_id: OrderId) -> Option<ConditionalOrder> {
        self.inner.lock().await.state.conditional(order_id)
    }

    pub async fn conditionals(
        &self,
        user: crate::types::UserId,
        limit: usize,
    ) -> Vec<ConditionalOrder> {
        self.inner.lock().await.state.conditionals(user, limit)
    }

    pub async fn decision(&self, decision_id: crate::types::DecisionId) -> Option<DecisionRecord> {
        self.inner.lock().await.state.decision(decision_id)
    }

    pub async fn triggerable(
        &self,
        instrument: InstrumentId,
        mark: matchengine_raft::order_book::Fixed,
        cursor: Option<OrderId>,
        limit: usize,
    ) -> Vec<ConditionalOrder> {
        self.inner
            .lock()
            .await
            .state
            .triggerable(instrument, mark, cursor, limit)
    }

    pub async fn target_status(&self, target: TargetId) -> Option<TargetStatus> {
        self.inner.lock().await.state.target_status(target)
    }

    pub async fn bridge_transfer(
        &self,
        transfer_id: crate::types::TransferId,
    ) -> Option<crate::types::BridgeTransfer> {
        self.inner.lock().await.state.bridge_transfer(transfer_id)
    }

    pub async fn pending_bridge_transfers(
        &self,
        limit: usize,
    ) -> Vec<crate::types::BridgeTransfer> {
        self.inner
            .lock()
            .await
            .state
            .pending_bridge_transfers(limit)
    }

    pub async fn bridge_transfers_by_state(
        &self,
        state: Option<crate::types::BridgeState>,
        limit: usize,
    ) -> Vec<crate::types::BridgeTransfer> {
        self.inner
            .lock()
            .await
            .state
            .bridge_transfers_by_state(state, limit)
    }

    pub async fn bridge_transfers_for_user(
        &self,
        user: u64,
        limit: usize,
    ) -> Vec<crate::types::BridgeTransfer> {
        self.inner
            .lock()
            .await
            .state
            .bridge_transfers_for_user(user, limit)
    }

    pub async fn bridge_stats(&self) -> crate::types::BridgeStats {
        self.inner.lock().await.state.bridge_stats()
    }

    pub async fn bridge_liability(
        &self,
        asset: crate::types::AssetId,
    ) -> matchengine_raft::order_book::Fixed {
        self.inner.lock().await.state.bridge_liability(asset)
    }

    pub async fn bridge_backing(
        &self,
        asset: crate::types::AssetId,
    ) -> Option<crate::types::BridgeBacking> {
        self.inner.lock().await.state.bridge_backing(asset)
    }

    pub async fn binding(&self, target: TargetId, sequence: u64) -> Option<RouterBinding> {
        self.inner.lock().await.state.binding(target, sequence)
    }

    pub async fn bindings_since(&self, after_seq: u64, limit: usize) -> Vec<RouterBinding> {
        self.inner
            .lock()
            .await
            .state
            .bindings_since(after_seq, limit)
    }

    pub async fn binding_page(&self, after_seq: u64, limit: usize) -> BindingPage {
        self.inner.lock().await.state.binding_page(after_seq, limit)
    }

    pub async fn posting_applied(&self, target: TargetId, log_index: u64, ordinal: u32) -> bool {
        self.inner
            .lock()
            .await
            .state
            .posting_applied(target, log_index, ordinal)
    }

    async fn build_snapshot_inner(&mut self) -> io::Result<SnapshotOf<PerpTypeConfig, Arc<[u8]>>> {
        let (meta, state) = {
            let inner = self.inner.lock().await;
            (
                SnapshotMetaOf::<PerpTypeConfig> {
                    last_log_id: inner.last_applied_log,
                    last_membership: inner.last_membership.clone(),
                },
                inner.state.clone(),
            )
        };

        let dir = self.dir.clone();
        let write_meta = meta.clone();
        // `state` is already the snapshot's private copy; move it into the
        // blocking encoder instead of cloning the whole ledger a second time.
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

        Ok(SnapshotOf::<PerpTypeConfig, _> {
            meta,
            snapshot: data,
        })
    }
}

impl RaftSnapshotBuilder<PerpTypeConfig> for PerpStateMachine {
    type SnapshotData = Arc<[u8]>;

    async fn build_snapshot(
        &mut self,
    ) -> io::Result<SnapshotOf<PerpTypeConfig, Self::SnapshotData>> {
        self.build_snapshot_inner().await
    }
}

impl RaftStateMachine<PerpTypeConfig> for PerpStateMachine {
    type SnapshotData = Arc<[u8]>;
    type SnapshotBuilder = Self;

    async fn applied_state(
        &mut self,
    ) -> Result<
        (
            Option<LogIdOf<PerpTypeConfig>>,
            StoredMembershipOf<PerpTypeConfig>,
        ),
        io::Error,
    > {
        let inner = self.inner.lock().await;
        Ok((inner.last_applied_log, inner.last_membership.clone()))
    }

    async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
    where
        Strm:
            Stream<Item = Result<EntryResponder<PerpTypeConfig>, io::Error>> + Unpin + OptionalSend,
    {
        while let Some((entry, responder)) = entries.try_next().await? {
            let (response, seq) = {
                let mut inner = self.inner.lock().await;
                inner.last_applied_log = Some(entry.log_id);
                let response = match &entry.payload {
                    EntryPayload::Blank => PerpResponse::none(),
                    EntryPayload::Normal(command) => {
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
                        PerpResponse::none()
                    }
                };
                (response, inner.state.seq())
            };

            self.state_watch.send_if_modified(|current| {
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
        meta: &SnapshotMetaOf<PerpTypeConfig>,
        snapshot: Self::SnapshotData,
    ) -> Result<(), io::Error> {
        let dir = self.dir.clone();
        let write_meta = meta.clone();
        let bytes = snapshot.to_vec();
        let (state, data) = tokio::task::spawn_blocking(move || {
            let mut state = decode_snapshot::<PerpTypeConfig>(&bytes)?;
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
    ) -> Result<Option<SnapshotOf<PerpTypeConfig, Self::SnapshotData>>, io::Error> {
        let inner = self.inner.lock().await;
        Ok(inner
            .current_snapshot
            .as_ref()
            .map(|snapshot| SnapshotOf::<PerpTypeConfig, _> {
                meta: snapshot.meta.clone(),
                snapshot: snapshot.data.clone(),
            }))
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        self.clone()
    }
}

fn encode_snapshot(
    meta: &SnapshotMetaOf<PerpTypeConfig>,
    state: &PerpState,
) -> io::Result<Vec<u8>> {
    postcard::to_allocvec(&SnapshotFile::<PerpTypeConfig> {
        meta: meta.clone(),
        state: state.canonical(),
    })
    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn decode_snapshot<C: RaftTypeConfig>(bytes: &[u8]) -> io::Result<PerpState> {
    if let Ok(payload) = postcard::from_bytes::<SnapshotFile<C>>(bytes) {
        return Ok(PerpState::from_canonical(payload.state));
    }
    let payload: SnapshotFileV6<C> = postcard::from_bytes(bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok(PerpState::from_canonical(CanonicalState::from(
        payload.state,
    )))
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
            "perp projection snapshot offset {offset} is past the {total} byte image"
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

type SnapshotRecord<C> = (SnapshotMetaOf<C>, PerpState, Arc<[u8]>);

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
            "perp snapshot is shorter than its header",
        ));
    }
    if &bytes[..SNAPSHOT_MAGIC.len()] != SNAPSHOT_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "perp snapshot magic mismatch",
        ));
    }
    let version_offset = SNAPSHOT_MAGIC.len();
    let version = u32::from_le_bytes(
        bytes[version_offset..version_offset + 4]
            .try_into()
            .expect("slice length checked"),
    );
    if version != SNAPSHOT_VERSION
        && version != SNAPSHOT_VERSION_V8
        && version != SNAPSHOT_VERSION_V7
        && version != SNAPSHOT_VERSION_V6
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported perp snapshot version {version}"),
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
            "perp snapshot CRC mismatch",
        ));
    }

    let (meta, canonical) = match version {
        SNAPSHOT_VERSION => {
            let payload: SnapshotFile<C> = postcard::from_bytes(body)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            (payload.meta, payload.state)
        }
        SNAPSHOT_VERSION_V8 | SNAPSHOT_VERSION_V7 => {
            let payload: SnapshotFileV8<C> = postcard::from_bytes(body)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            (payload.meta, CanonicalState::from(payload.state))
        }
        SNAPSHOT_VERSION_V6 => {
            let payload: SnapshotFileV6<C> = postcard::from_bytes(body)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            (payload.meta, CanonicalState::from(payload.state))
        }
        _ => unreachable!("version checked above"),
    };
    Ok(Some((
        meta,
        PerpState::from_canonical(canonical),
        Arc::<[u8]>::from(body.to_vec()),
    )))
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use matchengine_raft::order_book::Fixed;
    use matchengine_raft::order_book::Order;

    use crate::types::OrderSide;
    use crate::types::PerpCommand;

    fn meta() -> SnapshotMetaOf<PerpTypeConfig> {
        SnapshotMetaOf::<PerpTypeConfig> {
            last_log_id: None,
            last_membership: StoredMembership::default(),
        }
    }

    fn spec() -> crate::types::InstrumentSpec {
        crate::types::InstrumentSpec {
            instrument_id: 1,
            target: 1,
            symbol_id: 1,
            base_asset: 1,
            quote_asset: 2,
            settlement_asset: 2,
            price_tick: Fixed::from_units(1),
            qty_step: Fixed::from_units(1),
            max_leverage: 20,
            margin_tiers: vec![crate::types::MarginTier {
                max_notional: Fixed::from_units(1_000_000),
                max_leverage: 20,
                maintenance_margin_rate: Fixed::from_units(1) / Fixed::from_units(100),
            }],
            funding_interval_ms: 8 * 60 * 60 * 1000,
            funding_notional: crate::types::FundingNotional::Mark,
            funding_rate_cap: Fixed::from_units(1) / Fixed::from_units(100),
            interest_rate: Fixed::ZERO,
            liquidation_fee_rate: Fixed::ZERO,
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: Fixed::ZERO,
            max_position: Fixed::from_units(1_000),
            max_order: Fixed::from_units(1_000),
            price_band_bps: 500,
            insurance_pool: 1,
            max_mark_age_ms: 5_000,
            max_mark_deviation_bps: 500,
        }
    }

    fn place(order_id: u128, user: u64, side: OrderSide, hold_id: u128) -> PerpCommand {
        PerpCommand::PlacePerpIntent {
            order_id,
            client_key: order_id,
            user,
            instrument: 1,
            side,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            leverage: 10,
            reduce_only: false,
            hold_id,
            hold_amount: Fixed::from_units(10),
            engine_order: {
                let mut order = matchengine_raft::order_book::Order::new(
                    match side {
                        OrderSide::Buy => matchengine_raft::order_book::OrderSide::Buy,
                        OrderSide::Sell => matchengine_raft::order_book::OrderSide::Sell,
                    },
                    Fixed::from_units(100),
                    Fixed::from_units(1),
                    0,
                );
                order.symbol_id = 1;
                order
            },
        }
    }

    #[test]
    fn snapshot_round_trips_positions_conditionals_router_and_bridge_state() {
        let mut state = PerpState::default();
        assert!(
            state
                .apply(&PerpCommand::ConfigureInstrument { spec: spec() })
                .is_ok()
        );
        for (user, transfer) in [(7, 1), (8, 2)] {
            assert!(
                state
                    .apply(&PerpCommand::CreditCollateral {
                        transfer_id: transfer,
                        user,
                        asset: 2,
                        amount: Fixed::from_units(1_000),
                    })
                    .is_ok()
            );
        }
        assert!(state.apply(&place(10, 7, OrderSide::Buy, 12)).is_ok());
        assert!(state.apply(&place(20, 8, OrderSide::Sell, 22)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::BindPerpOrder {
                    order_id: 10,
                    engine_id: 1,
                    engine_sequence: 1,
                    cell: 0,
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::BindPerpOrder {
                    order_id: 20,
                    engine_id: 1,
                    engine_sequence: 2,
                    cell: 0,
                })
                .is_ok()
        );
        let fill = crate::types::PerpEvent {
            event_id: matchengine_raft::match_result::EventId {
                log_index: 1,
                ordinal: 0,
            },
            kind: crate::types::PerpEventKind::Fill,
            order_sequence: 1,
            counterparty_sequence: Some(2),
            previous_sequence: None,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            notional: Fixed::from_units(100),
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
        };
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: std::sync::Arc::new(vec![fill]),
                })
                .is_ok()
        );
        assert_eq!(
            state.position_view(7, 1).unwrap().position.size,
            Fixed::from_units(1)
        );
        assert_eq!(
            state.position_view(8, 1).unwrap().position.size,
            Fixed::from_units(-1)
        );

        assert!(
            state
                .apply(&PerpCommand::PlacePerpConditional {
                    order_id: 30,
                    client_key: 30,
                    user: 7,
                    instrument: 1,
                    side: OrderSide::Sell,
                    price: Fixed::from_units(110),
                    volume: Fixed::from_units(1),
                    leverage: 10,
                    reduce_only: false,
                    trigger_kind: crate::types::TriggerKind::TakeProfit,
                    trigger_price: Fixed::from_units(110),
                    trigger_source: crate::types::TriggerSource::Mark,
                    engine_order: {
                        let mut order = matchengine_raft::order_book::Order::new(
                            matchengine_raft::order_book::OrderSide::Sell,
                            Fixed::from_units(110),
                            Fixed::from_units(1),
                            0,
                        );
                        order.symbol_id = 1;
                        order
                    },
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::TriggerPerpConditional {
                    decision_id: 900,
                    order_id: 30,
                    trigger_kind: crate::types::TriggerKind::TakeProfit,
                    position_seq: 0,
                    mark_epoch: 1,
                    mark: Fixed::from_units(111),
                    reason: "take-profit crossed".to_string(),
                    evidence: "oracle-a=111".to_string(),
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::SetTargetStatus {
                    target: 1,
                    close_only: true,
                    reason: "test".to_string(),
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::BeginBridgeTransfer {
                    transfer_id: 42,
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(50),
                    direction: crate::types::BridgeDirection::Deposit,
                    now_ms: 1_000,
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::AdvanceBridgeTransfer {
                    transfer_id: 42,
                    to: crate::types::BridgeState::SpotSourceApplied,
                    now_ms: 1_100,
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::SetBridgeBacking {
                    asset: 2,
                    spot_escrow: Fixed::from_units(50),
                    liability: Fixed::from_units(50),
                    reason: "test backing".to_string(),
                    now_ms: 1_200,
                })
                .is_ok()
        );

        let body = encode_snapshot(&meta(), &state).unwrap();
        let loaded = decode_snapshot::<PerpTypeConfig>(&body).unwrap();
        assert_eq!(loaded.seq(), state.seq());
        assert_eq!(loaded.available(7, 2), state.available(7, 2));
        assert_eq!(loaded.held(7, 2), state.held(7, 2));
        assert_eq!(
            loaded.position_view(7, 1).unwrap().position.margin,
            Fixed::from_units(10)
        );
        assert_eq!(
            loaded.position_view(7, 1).unwrap().position.size,
            Fixed::from_units(1)
        );
        assert_eq!(
            loaded.position_view(8, 1).unwrap().position.size,
            Fixed::from_units(-1)
        );
        assert_eq!(
            loaded.conditional(30).unwrap().state,
            crate::types::ConditionalState::Triggered
        );
        assert_eq!(loaded.decision(900).unwrap().mark, Fixed::from_units(111));
        assert!(loaded.target_status(1).unwrap().close_only);
        let bindings = loaded.bindings_since(0, 16);
        assert_eq!(bindings.len(), 2);
        assert_eq!(bindings[0].engine_sequence, 1);
        assert_eq!(bindings[1].engine_sequence, 2);
        assert_eq!(loaded.stats().conditional_orders, 1);
        assert_eq!(loaded.stats().decisions, 1);
        let bridge = loaded.bridge_transfer(42).unwrap();
        assert_eq!(bridge.state, crate::types::BridgeState::SpotSourceApplied);
        assert_eq!(bridge.user, 7);
        assert_eq!(loaded.bridge_stats().pending, 1);
        let backing = loaded.bridge_backing(2).unwrap();
        assert!(backing.backed);
        assert_eq!(backing.spot_escrow, Fixed::from_units(50));
        loaded.validate().unwrap();
    }

    #[test]
    fn v9_snapshot_preserves_client_order_ids() {
        let mut state = PerpState::default();
        assert!(
            state
                .apply(&PerpCommand::ConfigureInstrument { spec: spec() })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::CreditCollateral {
                    transfer_id: 1,
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(1_000),
                })
                .is_ok()
        );
        let engine_order = {
            let mut order = Order::new(
                matchengine_raft::order_book::OrderSide::Buy,
                Fixed::from_units(100),
                Fixed::from_units(1),
                0,
            );
            order.symbol_id = 1;
            order
        };
        assert!(
            state
                .apply(&PerpCommand::PlacePerpIntentWithClientOrderId {
                    order_id: 10,
                    client_key: 900,
                    user: 7,
                    instrument: 1,
                    side: OrderSide::Buy,
                    price: Fixed::from_units(100),
                    volume: Fixed::from_units(1),
                    leverage: 10,
                    reduce_only: false,
                    hold_id: 12,
                    hold_amount: Fixed::from_units(10),
                    client_order_id: "perp-client-1".to_string(),
                    engine_order,
                })
                .is_ok()
        );
        assert_eq!(
            state.order_view(10).unwrap().client_order_id.as_deref(),
            Some("perp-client-1")
        );
        assert_eq!(
            state
                .order_by_client_key(7, 900)
                .unwrap()
                .client_order_id
                .as_deref(),
            Some("perp-client-1")
        );
        let body = encode_snapshot(&meta(), &state).unwrap();
        let loaded = decode_snapshot::<PerpTypeConfig>(&body).unwrap();
        assert_eq!(
            loaded.order_view(10).unwrap().client_order_id.as_deref(),
            Some("perp-client-1")
        );
        loaded.validate().unwrap();
    }

    #[test]
    fn snapshot_preserves_outbox_leases() {
        let mut state = PerpState::default();
        assert!(
            state
                .apply(&PerpCommand::ConfigureInstrument { spec: spec() })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::CreditCollateral {
                    transfer_id: 1,
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(1_000),
                })
                .is_ok()
        );
        assert!(state.apply(&place(10, 7, OrderSide::Buy, 12)).is_ok());
        assert_eq!(state.claim_outbox(77, 1_000, 5_000, 10, &[]).len(), 1);
        let body = encode_snapshot(&meta(), &state).unwrap();
        let loaded = decode_snapshot::<PerpTypeConfig>(&body).unwrap();
        let lease = loaded
            .outbox_lease(10, crate::types::OutboxKind::Submit)
            .unwrap();
        assert_eq!(lease.owner, 77);
        assert_eq!(lease.expires_at_ms, 6_000);
        assert_eq!(loaded.stats().outbox_leases, 1);
        loaded.validate().unwrap();
    }

    #[test]
    fn snapshot_header_crc_is_checked() {
        let dir = std::env::temp_dir().join(format!(
            "matchengine-perp-snapshot-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let state = PerpState::default();
        let body = encode_snapshot(&meta(), &state).unwrap();
        write_snapshot(&dir, &body).unwrap();
        let mut bytes = std::fs::read(dir.join(SNAPSHOT_FILE)).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        std::fs::write(dir.join(SNAPSHOT_FILE), bytes).unwrap();
        assert!(read_snapshot::<PerpTypeConfig>(&dir).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn v6_snapshot_body_loads_through_the_migration() {
        let mut state = PerpState::default();
        assert!(
            state
                .apply(&PerpCommand::ConfigureInstrument { spec: spec() })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::CreditCollateral {
                    transfer_id: 1,
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(1_000),
                })
                .is_ok()
        );
        assert!(state.apply(&place(10, 7, OrderSide::Buy, 12)).is_ok());
        let canonical = state.canonical();
        let v6: CanonicalStateV6 = canonical.into();
        let body = postcard::to_allocvec(&SnapshotFileV6::<PerpTypeConfig> {
            meta: meta(),
            state: v6,
        })
        .unwrap();

        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "matchengine-perp-v6-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let crc = crc32fast::hash(&body);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(SNAPSHOT_MAGIC);
        bytes.extend_from_slice(&SNAPSHOT_VERSION_V6.to_le_bytes());
        bytes.extend_from_slice(&crc.to_le_bytes());
        bytes.extend_from_slice(&body);
        std::fs::write(dir.join(SNAPSHOT_FILE), bytes).unwrap();

        let (_, loaded, _) = read_snapshot::<PerpTypeConfig>(&dir).unwrap().unwrap();
        assert_eq!(loaded.seq(), state.seq());
        assert_eq!(loaded.available(7, 2), state.available(7, 2));
        assert_eq!(
            loaded.order(10).unwrap().state,
            crate::types::OrderState::PendingSubmit
        );
        assert_eq!(loaded.canonical().terminal_watermark, 0);

        // The install path tries the current v8 body first and then the explicit v6 body.
        let installed = decode_snapshot::<PerpTypeConfig>(&body).unwrap();
        assert_eq!(installed.seq(), state.seq());
        assert_eq!(installed.available(7, 2), state.available(7, 2));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn v7_snapshot_body_loads_as_v8() {
        let mut state = PerpState::default();
        assert!(
            state
                .apply(&PerpCommand::ConfigureInstrument { spec: spec() })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::CreditCollateral {
                    transfer_id: 2,
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(1_000),
                })
                .is_ok()
        );
        let body = postcard::to_allocvec(&SnapshotFile::<PerpTypeConfig> {
            meta: meta(),
            state: state.canonical(),
        })
        .unwrap();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "matchengine-perp-v7-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let crc = crc32fast::hash(&body);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(SNAPSHOT_MAGIC);
        bytes.extend_from_slice(&SNAPSHOT_VERSION_V7.to_le_bytes());
        bytes.extend_from_slice(&crc.to_le_bytes());
        bytes.extend_from_slice(&body);
        std::fs::write(dir.join(SNAPSHOT_FILE), bytes).unwrap();
        let (_, loaded, _) = read_snapshot::<PerpTypeConfig>(&dir).unwrap().unwrap();
        assert_eq!(loaded.seq(), state.seq());
        assert_eq!(loaded.available(7, 2), state.available(7, 2));
        assert_eq!(loaded.canonical().terminal_watermark, 0);
        let _ = std::fs::remove_dir_all(dir);
    }
    #[tokio::test]
    async fn projection_feed_tails_entries_and_resyncs_from_a_snapshot() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "matchengine-perp-projection-feed-{}-{stamp}",
            std::process::id()
        ));
        let mut machine = PerpStateMachine::open(&dir).unwrap();
        {
            let mut inner = machine.inner.lock().await;
            let state = Arc::make_mut(&mut inner.state);
            assert!(state.apply(&PerpCommand::Noop).is_ok());
            for entry in state.take_projection_entries() {
                inner.projection_journal.push(entry);
            }
        }
        let page = machine.projection_feed(0, 10).await;
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].seq, 1);
        assert!(page.entries[0].delta.is_empty());
        assert_eq!(page.head_seq, 1);
        assert_eq!(page.floor_seq, 0);
        assert!(machine.projection_feed(1, 10).await.is_up_to_date());

        let ahead = machine.projection_feed(2, 10).await;
        assert_eq!(ahead.snapshot.as_ref().unwrap().seq, 1);
        assert_eq!(ahead.entries.len(), 0);

        let _ = machine.build_snapshot().await.unwrap();
        let reopened = PerpStateMachine::open(&dir).unwrap();
        let resync = reopened.projection_feed(0, 10).await;
        assert!(resync.entries.is_empty());
        assert_eq!(resync.snapshot.as_ref().unwrap().seq, 1);
        assert!(reopened.projection_feed(1, 10).await.is_up_to_date());
        {
            let mut inner = reopened.inner.lock().await;
            let state = Arc::make_mut(&mut inner.state);
            assert!(state.apply(&PerpCommand::Noop).is_ok());
            for entry in state.take_projection_entries() {
                inner.projection_journal.push(entry);
            }
        }
        let tail = reopened.projection_feed(1, 10).await;
        assert_eq!(tail.entries.len(), 1);
        assert_eq!(tail.entries[0].seq, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn projection_resync_reassembles_chunked_snapshot() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "matchengine-perp-projection-chunks-{}-{stamp}",
            std::process::id()
        ));
        let mut machine = PerpStateMachine::open(&dir).unwrap();
        {
            let mut inner = machine.inner.lock().await;
            let state = Arc::make_mut(&mut inner.state);
            assert!(state.apply(&PerpCommand::Noop).is_ok());
            for entry in state.take_projection_entries() {
                inner.projection_journal.push(entry);
            }
        }
        let _ = machine.build_snapshot().await.unwrap();
        let reopened = PerpStateMachine::open(&dir).unwrap();
        assert!(reopened.projection_feed_tail(0, 10).await.needs_snapshot());
        let mut seq = 0;
        let mut offset = 0;
        let mut bytes = Vec::new();
        loop {
            let chunk = reopened
                .projection_snapshot_chunk(seq, offset, 4)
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
        let restarted = reopened
            .projection_snapshot_chunk(seq, u64::MAX, 4)
            .await
            .unwrap();
        assert_eq!(restarted.offset, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn projection_feed_journal_bounds_and_pages() {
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
        assert_eq!(
            journal
                .after(0, 10, single * 2)
                .iter()
                .map(|entry| entry.seq)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert_eq!(
            journal
                .after(0, 10, 1)
                .iter()
                .map(|entry| entry.seq)
                .collect::<Vec<_>>(),
            vec![1]
        );
        journal.reset(50);
        assert_eq!(journal.floor_seq, 50);
        assert!(journal.entries.is_empty());
        assert_eq!(journal.bytes, 0);
    }
}
