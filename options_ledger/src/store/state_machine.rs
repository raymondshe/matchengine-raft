//! Raft state machine backed by the option ledger's persistent snapshot.

use std::fs::File;
use std::io;
use std::io::Read;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::mpsc::SyncSender;
use std::sync::mpsc::TrySendError;
use std::sync::mpsc::sync_channel;
use std::time::Instant;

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
use tokio::sync::broadcast;
use tokio::sync::watch;

use crate::OptionTypeConfig;
use crate::state::AccountKey;
use crate::state::ArchiveRecord;
use crate::state::Buckets;
use crate::state::CanonicalState;
use crate::state::CanonicalStateV3;
use crate::state::CanonicalStateV4;
use crate::state::Hold;
use crate::state::MarginAdjustment;
use crate::state::OptionState;
use crate::types::AccountView;
use crate::types::AppliedUserEvents;
use crate::types::AssetId;
use crate::types::BridgeBacking;
use crate::types::BridgeState;
use crate::types::BridgeStats;
use crate::types::BridgeTransfer;
use crate::types::ClientKey;
use crate::types::ContractId;
use crate::types::DecisionId;
use crate::types::ExpirySettlement;
use crate::types::FillKey;
use crate::types::HoldId;
use crate::types::InsuranceFund;
use crate::types::MarginMode;
use crate::types::OptionAccountRisk;
use crate::types::OptionContractSpec;
use crate::types::OptionErrorCode;
use crate::types::OptionFillRecord;
use crate::types::OptionLiquidation;
use crate::types::OptionMarginQuote;
use crate::types::OptionMark;
use crate::types::OptionPosition;
use crate::types::OptionPositionPage;
use crate::types::OptionPositionView;
use crate::types::OptionResponse;
use crate::types::OptionRiskCheckpoint;
use crate::types::OptionRiskPolicy;
use crate::types::OptionRiskView;
use crate::types::OptionSettlement;
use crate::types::OptionStats;
use crate::types::OrderId;
use crate::types::OrderIntent;
use crate::types::OrderSide;
use crate::types::OrderView;
use crate::types::OutboxKind;
use crate::types::OutboxLease;
use crate::types::OutboxRecord;
use crate::types::TargetId;
use crate::types::TargetStatus;
use crate::types::TransferId;
use crate::types::TransferRecord;
use crate::types::UnderlyingId;
use crate::types::UserId;
use crate::types::UserOverviewView;
use crate::types::UserStateView;

const SNAPSHOT_FILE: &str = "current.snap";
const SNAPSHOT_MAGIC: &[u8; 8] = b"MROPTSNP";
/// Options-ledger snapshot schema. It starts at 1: the crate is a new release
/// train and does not share the spot ledger's snapshot lineage.
const SNAPSHOT_VERSION: u32 = 5;
const SNAPSHOT_VERSION_V4: u32 = 4;
const SNAPSHOT_VERSION_V3: u32 = 3;
const SNAPSHOT_HEADER_LEN: usize = SNAPSHOT_MAGIC.len() + 4 + 4;

#[derive(Debug)]
pub struct StoredSnapshot {
    pub meta: SnapshotMetaOf<OptionTypeConfig>,
    pub data: Arc<[u8]>,
}

struct Inner {
    /// Copy-on-write state: a snapshot takes an `Arc` (O(1) under the lock)
    /// and the next apply clones only if that snapshot is still encoding.
    state: Arc<OptionState>,
    last_applied_log: Option<LogIdOf<OptionTypeConfig>>,
    last_membership: StoredMembershipOf<OptionTypeConfig>,
    current_snapshot: Option<StoredSnapshot>,
}

/// Process-local snapshot/apply metrics exposed on `/metrics`.
#[derive(Debug, Default)]
pub struct SnapshotMetrics {
    snapshots: AtomicU64,
    last_duration_ms: AtomicU64,
    last_clone_us: AtomicU64,
    last_encode_ms: AtomicU64,
    last_write_ms: AtomicU64,
    last_bytes: AtomicU64,
    cow_clones: AtomicU64,
    last_cow_clone_us: AtomicU64,
}

/// Snapshot/apply metrics snapshot (plain values for the status listener).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SnapshotMetricsView {
    pub snapshots: u64,
    pub last_duration_ms: u64,
    pub last_clone_us: u64,
    pub last_encode_ms: u64,
    pub last_write_ms: u64,
    pub last_bytes: u64,
    /// Applies that had to copy the whole state because a snapshot Arc was
    /// still alive (the copy-on-write cost).
    pub cow_clones: u64,
    pub last_cow_clone_us: u64,
}

impl SnapshotMetrics {
    fn view(&self) -> SnapshotMetricsView {
        SnapshotMetricsView {
            snapshots: self.snapshots.load(Ordering::Relaxed),
            last_duration_ms: self.last_duration_ms.load(Ordering::Relaxed),
            last_clone_us: self.last_clone_us.load(Ordering::Relaxed),
            last_encode_ms: self.last_encode_ms.load(Ordering::Relaxed),
            last_write_ms: self.last_write_ms.load(Ordering::Relaxed),
            last_bytes: self.last_bytes.load(Ordering::Relaxed),
            cow_clones: self.cow_clones.load(Ordering::Relaxed),
            last_cow_clone_us: self.last_cow_clone_us.load(Ordering::Relaxed),
        }
    }
}

const ARCHIVE_QUEUE_DEPTH: usize = 256;

/// Bounded background writer for the node-local terminal archive. Apply hands
/// pruned rows to the queue and returns to the client response without waiting
/// for JSON encoding/fsync. The queue is explicitly best-effort: on overflow
/// the batch is dropped with a loud warning, matching the archive's
/// non-replicated semantics.
struct ArchiveSink {
    tx: StdMutex<Option<SyncSender<Vec<ArchiveRecord>>>>,
    handle: StdMutex<Option<std::thread::JoinHandle<()>>>,
}

impl ArchiveSink {
    fn spawn(dir: PathBuf) -> io::Result<Arc<Self>> {
        let (tx, rx) = sync_channel::<Vec<ArchiveRecord>>(ARCHIVE_QUEUE_DEPTH);
        let handle = std::thread::Builder::new()
            .name("options-archive".to_string())
            .spawn(move || {
                while let Ok(mut records) = rx.recv() {
                    while let Ok(next) = rx.try_recv() {
                        records.extend(next);
                    }
                    append_archive(&dir, &records);
                }
            })?;
        Ok(Arc::new(Self {
            tx: StdMutex::new(Some(tx)),
            handle: StdMutex::new(Some(handle)),
        }))
    }

    fn enqueue(&self, records: Vec<ArchiveRecord>) {
        let guard = self
            .tx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(tx) = guard.as_ref() else {
            tracing::warn!(
                records = records.len(),
                "option terminal archive writer is closed; dropping batch"
            );
            return;
        };
        match tx.try_send(records) {
            Ok(()) => {}
            Err(TrySendError::Full(records)) => tracing::warn!(
                records = records.len(),
                depth = ARCHIVE_QUEUE_DEPTH,
                "option terminal archive queue full; dropping batch"
            ),
            Err(TrySendError::Disconnected(records)) => tracing::warn!(
                records = records.len(),
                "option terminal archive writer stopped; dropping batch"
            ),
        }
    }
}

impl Drop for ArchiveSink {
    fn drop(&mut self) {
        // Close the sender first so the writer drains and exits, then join it
        // so queued records are not lost on a clean shutdown.
        let tx = self
            .tx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        drop(tx);
        let handle = self
            .handle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
}

/// Replicated option ledger state machine. Cloning shares the same state and is
/// used by OpenRaft's snapshot builder and the read API.
#[derive(Clone)]
pub struct OptionStateMachine {
    dir: PathBuf,
    /// Optional node-local terminal archive. Pruned rows are handed to the
    /// background writer for `terminal.jsonl`; the archive is not replicated
    /// and does not affect the state hash (#56/R3).
    archive: Option<Arc<ArchiveSink>>,
    inner: Arc<Mutex<Inner>>,
    /// Applied sequence. Read/wait paths use it as a coarse wakeup clock.
    state_watch: watch::Sender<u64>,
    /// Local user-event feed for the BFF private WebSocket. The broadcast is
    /// process-local and not replicated or snapshotted.
    user_events: broadcast::Sender<AppliedUserEvents>,
    /// Snapshot/COW timings for `/metrics`.
    snapshot_metrics: Arc<SnapshotMetrics>,
    /// Per-apply state-lock wait samples for `bench-support` acceptance runs.
    #[cfg(feature = "bench-support")]
    bench_lock_wait_us: Arc<StdMutex<Vec<u64>>>,
}

#[derive(Serialize, Deserialize)]
#[serde(bound = "")]
struct SnapshotFile<C: RaftTypeConfig> {
    meta: SnapshotMetaOf<C>,
    state: CanonicalState,
}

/// Snapshot body from the v4 release. v5 appends replicated user-side fill
/// records; a v4 body loads with an empty fill history.
#[derive(Debug, Deserialize, Serialize)]
#[serde(bound = "")]
struct SnapshotFileV4<C: RaftTypeConfig> {
    meta: SnapshotMetaOf<C>,
    state: CanonicalStateV4,
}

/// Snapshot body from the v3 release. v4 appends the durable
/// `order_id -> clientOrderId` mapping; a v3 body loads with an empty mapping.
#[derive(Debug, Deserialize, Serialize)]
#[serde(bound = "")]
struct SnapshotFileV3<C: RaftTypeConfig> {
    meta: SnapshotMetaOf<C>,
    state: CanonicalStateV3,
}

/// Snapshot body from the v2 release. The only difference from v3 is the
/// trailing `penalty` field on each frozen liquidation decision. Keeping a
/// read-only mirror lets a new voter migrate a live v2 snapshot in place.
#[derive(Debug, Deserialize, Serialize)]
#[serde(bound = "")]
struct SnapshotFileV2<C: RaftTypeConfig> {
    meta: SnapshotMetaOf<C>,
    state: CanonicalStateV2,
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct CanonicalStateV2 {
    accounts: Vec<(AccountKey, Buckets)>,
    holds: Vec<(HoldId, Hold)>,
    contracts: Vec<OptionContractSpec>,
    risk_policies: Vec<OptionRiskPolicy>,
    risk_checkpoints: Vec<OptionRiskCheckpoint>,
    positions: Vec<OptionPosition>,
    orders: Vec<OrderIntent>,
    outbox: Vec<OutboxRecord>,
    outbox_leases: Vec<(OrderId, OutboxKind, OutboxLease)>,
    target_status: Vec<TargetStatus>,
    engine_cursors: Vec<(TargetId, u64, matchengine_raft::match_result::EventId)>,
    seen_fills: Vec<FillKey>,
    insurance: Vec<InsuranceFund>,
    settlements: Vec<ExpirySettlement>,
    settlement_records: Vec<OptionSettlement>,
    margin_decisions: Vec<MarginAdjustment>,
    liquidation_decisions: Vec<OptionLiquidationV2>,
    bridge_transfers: Vec<BridgeTransfer>,
    bridge_backing: Vec<BridgeBacking>,
    transfers: Vec<(TransferId, TransferRecord)>,
    terminal_orders: Vec<OrderId>,
    bridge_terminal: Vec<TransferId>,
    seq: u64,
}

#[derive(Debug, Deserialize, Serialize)]
struct OptionLiquidationV2 {
    decision_id: DecisionId,
    user: UserId,
    contract: ContractId,
    position_seq: u64,
    mark_epoch: u64,
    mark: matchengine_raft::order_book::Fixed,
    execution_price: matchengine_raft::order_book::Fixed,
    bankruptcy_price: matchengine_raft::order_book::Fixed,
    contracts: matchengine_raft::order_book::Fixed,
    margin_released: matchengine_raft::order_book::Fixed,
    cost: matchengine_raft::order_book::Fixed,
    fee: matchengine_raft::order_book::Fixed,
    insurance_draw: matchengine_raft::order_book::Fixed,
    shortfall: matchengine_raft::order_book::Fixed,
    reason: String,
    evidence: String,
    created_seq: u64,
}

impl From<OptionLiquidationV2> for OptionLiquidation {
    fn from(value: OptionLiquidationV2) -> Self {
        Self {
            decision_id: value.decision_id,
            user: value.user,
            contract: value.contract,
            position_seq: value.position_seq,
            mark_epoch: value.mark_epoch,
            mark: value.mark,
            execution_price: value.execution_price,
            bankruptcy_price: value.bankruptcy_price,
            contracts: value.contracts,
            margin_released: value.margin_released,
            cost: value.cost,
            fee: value.fee,
            insurance_draw: value.insurance_draw,
            shortfall: value.shortfall,
            reason: value.reason,
            evidence: value.evidence,
            created_seq: value.created_seq,
            penalty: matchengine_raft::order_book::Fixed::ZERO,
        }
    }
}

impl From<CanonicalStateV2> for CanonicalState {
    fn from(value: CanonicalStateV2) -> Self {
        Self {
            accounts: value.accounts,
            holds: value.holds,
            contracts: value.contracts,
            risk_policies: value.risk_policies,
            risk_checkpoints: value.risk_checkpoints,
            positions: value.positions,
            orders: value.orders,
            outbox: value.outbox,
            outbox_leases: value.outbox_leases,
            target_status: value.target_status,
            engine_cursors: value.engine_cursors,
            seen_fills: value.seen_fills,
            insurance: value.insurance,
            settlements: value.settlements,
            settlement_records: value.settlement_records,
            margin_decisions: value.margin_decisions,
            liquidation_decisions: value
                .liquidation_decisions
                .into_iter()
                .map(OptionLiquidation::from)
                .collect(),
            bridge_transfers: value.bridge_transfers,
            bridge_backing: value.bridge_backing,
            transfers: value.transfers,
            terminal_orders: value.terminal_orders,
            bridge_terminal: value.bridge_terminal,
            seq: value.seq,
            client_order_ids: Vec::new(),
            fill_records: Vec::new(),
        }
    }
}

impl OptionStateMachine {
    pub fn open(dir: impl Into<PathBuf>) -> io::Result<Self> {
        Self::open_with_archive(dir, None)
    }

    /// Opens the state machine and appends terminal rows removed by the
    /// retention caps to `archive_dir/terminal.jsonl`.
    pub fn open_with_archive(
        dir: impl Into<PathBuf>,
        archive_dir: Option<PathBuf>,
    ) -> io::Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        let archive = match archive_dir {
            Some(archive) => {
                std::fs::create_dir_all(&archive)?;
                Some(ArchiveSink::spawn(archive)?)
            }
            None => None,
        };

        let (state, last_applied_log, last_membership, current_snapshot) =
            match read_snapshot::<OptionTypeConfig>(&dir)? {
                Some((meta, state, data)) => (
                    state,
                    meta.last_log_id,
                    meta.last_membership.clone(),
                    Some(StoredSnapshot { meta, data }),
                ),
                None => (
                    OptionState::default(),
                    None,
                    StoredMembership::default(),
                    None,
                ),
            };

        state
            .validate()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let seq = state.seq();
        let (state_watch, _) = watch::channel(seq);
        let (user_events, _) = broadcast::channel(4096);

        Ok(Self {
            dir,
            archive,
            inner: Arc::new(Mutex::new(Inner {
                state: Arc::new(state),
                last_applied_log,
                last_membership,
                current_snapshot,
            })),
            state_watch,
            user_events,
            snapshot_metrics: Arc::new(SnapshotMetrics::default()),
            #[cfg(feature = "bench-support")]
            bench_lock_wait_us: Arc::new(StdMutex::new(Vec::new())),
        })
    }

    pub async fn state(&self) -> OptionState {
        (*self.inner.lock().await.state).clone()
    }

    /// Quote one prospective order under the state lock. This avoids the
    /// full-state clone that `state()` performs, and it deliberately does not
    /// hold an extra `Arc` while an apply may run: `Arc::make_mut` would then
    /// copy the whole ledger on the first concurrent write.
    #[allow(clippy::too_many_arguments)]
    pub async fn margin_quote(
        &self,
        user: UserId,
        contract: ContractId,
        side: OrderSide,
        price: matchengine_raft::order_book::Fixed,
        volume: matchengine_raft::order_book::Fixed,
        reduce_only: bool,
        margin_mode: MarginMode,
        requested_leverage: u32,
        now_ms: u64,
    ) -> Result<OptionMarginQuote, OptionErrorCode> {
        let inner = self.inner.lock().await;
        inner.state.margin_quote(
            user,
            contract,
            side,
            price,
            volume,
            reduce_only,
            margin_mode,
            requested_leverage,
            now_ms,
        )
    }

    /// Last snapshot/COW timings for the status listener.
    pub fn snapshot_metrics(&self) -> SnapshotMetricsView {
        self.snapshot_metrics.view()
    }

    pub async fn seq(&self) -> u64 {
        self.inner.lock().await.state.seq()
    }

    pub fn subscribe_state(&self) -> watch::Receiver<u64> {
        self.state_watch.subscribe()
    }

    /// Subscribes to the process-local applied user-event feed. A receiver that
    /// lags the broadcast gets `Lagged`; the gRPC stream turns that into a
    /// resync marker instead of replaying history.
    pub fn subscribe_user_events(&self) -> broadcast::Receiver<AppliedUserEvents> {
        self.user_events.subscribe()
    }

    /// Canonical logical state digest for backup/restore drills.
    pub async fn state_digest(&self) -> matchengine_raft::store::backup::StateDigest {
        let state = self.inner.lock().await.state.clone();
        let stats = state.stats();
        let hash = blake3::Hash::from_bytes(state.state_hash())
            .to_hex()
            .to_string();
        let counts = std::collections::BTreeMap::from([
            ("accounts".to_string(), stats.accounts),
            ("holds".to_string(), stats.holds),
            ("contracts".to_string(), stats.contracts),
            ("positions".to_string(), stats.positions),
            ("orders".to_string(), stats.orders),
            ("pendingOutbox".to_string(), stats.pending_outbox),
            ("outboxLeases".to_string(), stats.outbox_leases),
            ("insurancePools".to_string(), stats.insurance_pools),
            ("settlements".to_string(), stats.settlements),
            ("settlementRecords".to_string(), stats.settlement_records),
            ("marginDecisions".to_string(), stats.margin_decisions),
            ("transfers".to_string(), stats.transfers),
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

    pub async fn stats(&self) -> OptionStats {
        self.inner.lock().await.state.stats()
    }

    pub async fn account_view(&self, user: UserId, asset: AssetId) -> AccountView {
        self.inner.lock().await.state.account_view(user, asset)
    }

    pub async fn order_view(&self, order_id: OrderId) -> Option<OrderView> {
        self.inner.lock().await.state.order_view(order_id)
    }

    pub async fn order_views(&self, order_ids: &[OrderId]) -> Vec<Option<OrderView>> {
        self.inner.lock().await.state.order_views(order_ids)
    }

    /// Reads a view page and its applied-sequence watermark under one lock.
    pub async fn order_views_with_seq(
        &self,
        order_ids: &[OrderId],
    ) -> (Vec<Option<OrderView>>, u64) {
        let inner = self.inner.lock().await;
        let views = inner.state.order_views(order_ids);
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

    pub async fn order_by_client_key(
        &self,
        user: UserId,
        client_key: ClientKey,
    ) -> Option<OrderView> {
        self.inner
            .lock()
            .await
            .state
            .order_by_client_key(user, client_key)
    }

    pub async fn orders_for_user(
        &self,
        user: UserId,
        open_only: bool,
        limit: usize,
    ) -> Vec<OrderView> {
        self.inner
            .lock()
            .await
            .state
            .orders_for_user(user, open_only, limit)
    }

    pub async fn orders_for_user_before(
        &self,
        user: UserId,
        open_only: bool,
        before_seq: u64,
        limit: usize,
    ) -> Vec<OrderView> {
        self.inner
            .lock()
            .await
            .state
            .orders_for_user_before(user, open_only, before_seq, limit)
    }

    pub async fn orders_for_user_filtered(
        &self,
        user: UserId,
        open_only: bool,
        contracts: Option<&std::collections::BTreeSet<ContractId>>,
        side: Option<OrderSide>,
        before_seq: u64,
        limit: usize,
    ) -> Vec<OrderView> {
        self.inner
            .lock()
            .await
            .state
            .orders_for_user_filtered(user, open_only, contracts, side, before_seq, limit)
    }

    pub async fn underlying_account_view(
        &self,
        user: UserId,
        underlying: UnderlyingId,
    ) -> Option<crate::types::OptionUnderlyingAccountView> {
        self.inner
            .lock()
            .await
            .state
            .underlying_account_view(user, underlying)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn fills_for_user_contract(
        &self,
        user: UserId,
        contract: ContractId,
        order_id: Option<OrderId>,
        from_id: Option<u64>,
        start_time: Option<u64>,
        end_time: Option<u64>,
        limit: usize,
    ) -> Vec<OptionFillRecord> {
        self.inner.lock().await.state.fills_for_user_contract(
            user, contract, order_id, from_id, start_time, end_time, limit,
        )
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

    pub async fn position_view(
        &self,
        user: UserId,
        contract: ContractId,
    ) -> Option<OptionPositionView> {
        self.inner.lock().await.state.position_view(user, contract)
    }

    pub async fn positions_view(&self, user: UserId) -> Vec<OptionPositionView> {
        self.inner.lock().await.state.positions_view(user)
    }

    pub async fn user_state_view(
        &self,
        user: UserId,
        asset: AssetId,
        contract: ContractId,
        transfer_limit: usize,
    ) -> UserStateView {
        self.inner
            .lock()
            .await
            .state
            .user_state_view(user, asset, contract, transfer_limit)
    }

    pub async fn user_overview(
        &self,
        user: UserId,
        asset: AssetId,
        order_limit: usize,
        transfer_limit: usize,
    ) -> UserOverviewView {
        self.inner
            .lock()
            .await
            .state
            .user_overview(user, asset, order_limit, transfer_limit)
    }

    pub async fn positions_page(
        &self,
        after: Option<(UserId, ContractId)>,
        limit: usize,
    ) -> OptionPositionPage {
        self.inner.lock().await.state.positions_page(after, limit)
    }

    pub async fn positions_by_contract(
        &self,
        contract: crate::types::ContractId,
        start_user: UserId,
        limit: usize,
    ) -> OptionPositionPage {
        self.inner
            .lock()
            .await
            .state
            .positions_by_contract(contract, start_user, limit)
    }

    pub async fn orders_page(&self, limit: usize) -> Vec<OrderView> {
        self.inner.lock().await.state.orders_page(limit)
    }

    pub async fn contracts_view(&self) -> Vec<OptionContractSpec> {
        self.inner.lock().await.state.contracts_view()
    }

    pub async fn accounts_page(&self, limit: usize) -> Vec<crate::state::AccountRow> {
        self.inner.lock().await.state.accounts_page(limit)
    }

    pub async fn orders_by_contract(
        &self,
        contract: ContractId,
        open_only: bool,
        limit: usize,
    ) -> Vec<OrderView> {
        self.inner
            .lock()
            .await
            .state
            .orders_by_contract(contract, open_only, limit)
    }

    pub async fn liquidation(&self, decision_id: DecisionId) -> Option<OptionLiquidation> {
        self.inner.lock().await.state.liquidation(decision_id)
    }

    pub async fn liquidations_for_user(
        &self,
        user: UserId,
        limit: usize,
    ) -> Vec<OptionLiquidation> {
        self.inner
            .lock()
            .await
            .state
            .liquidations_for_user(user, limit)
    }

    pub async fn contract_view(&self, contract: ContractId) -> Option<OptionContractSpec> {
        self.inner.lock().await.state.contract(contract)
    }

    pub async fn risk_policy_view(&self, underlying: UnderlyingId) -> Option<OptionRiskPolicy> {
        self.inner.lock().await.state.risk_policy(underlying)
    }

    pub async fn mark_view(&self, contract: ContractId) -> Option<OptionMark> {
        self.inner.lock().await.state.mark_view(contract)
    }

    pub async fn risk_checkpoint_view(
        &self,
        underlying: UnderlyingId,
    ) -> Option<OptionRiskCheckpoint> {
        self.inner.lock().await.state.risk_checkpoint(underlying)
    }

    pub async fn insurance_view(&self, pool: u32) -> Option<InsuranceFund> {
        self.inner.lock().await.state.insurance_view(pool)
    }

    pub async fn contract_risk(&self, contract: ContractId) -> Option<OptionRiskView> {
        self.inner.lock().await.state.contract_risk(contract)
    }

    pub async fn contract_risks(&self) -> Vec<OptionRiskView> {
        self.inner.lock().await.state.contract_risks()
    }

    pub async fn account_risk(
        &self,
        user: UserId,
        contract: ContractId,
    ) -> Option<OptionAccountRisk> {
        self.inner.lock().await.state.account_risk(user, contract)
    }

    pub async fn settlement_view(&self, contract: ContractId) -> Option<ExpirySettlement> {
        self.inner.lock().await.state.settlement(contract)
    }

    pub async fn settlements_view(&self) -> Vec<ExpirySettlement> {
        self.inner.lock().await.state.settlements_view()
    }

    pub async fn settlement_record(
        &self,
        contract: ContractId,
        user: UserId,
    ) -> Option<OptionSettlement> {
        self.inner
            .lock()
            .await
            .state
            .settlement_record(contract, user)
    }

    pub async fn settlements_for_user(&self, user: UserId) -> Vec<OptionSettlement> {
        self.inner.lock().await.state.settlements_for_user(user)
    }

    pub async fn target_status(&self, target: TargetId) -> Option<TargetStatus> {
        self.inner.lock().await.state.target_status(target)
    }

    pub async fn bridge_transfer(&self, transfer_id: TransferId) -> Option<BridgeTransfer> {
        self.inner.lock().await.state.bridge_transfer(transfer_id)
    }

    pub async fn pending_bridge_transfers(&self, limit: usize) -> Vec<BridgeTransfer> {
        self.inner
            .lock()
            .await
            .state
            .pending_bridge_transfers(limit)
    }

    pub async fn bridge_transfers_by_state(
        &self,
        state: Option<BridgeState>,
        limit: usize,
    ) -> Vec<BridgeTransfer> {
        self.inner
            .lock()
            .await
            .state
            .bridge_transfers_by_state(state, limit)
    }

    pub async fn bridge_transfers_for_user(
        &self,
        user: UserId,
        limit: usize,
    ) -> Vec<BridgeTransfer> {
        self.inner
            .lock()
            .await
            .state
            .bridge_transfers_for_user(user, limit)
    }

    pub async fn bridge_stats(&self) -> BridgeStats {
        self.inner.lock().await.state.bridge_stats()
    }

    pub async fn bridge_liability(&self, asset: AssetId) -> matchengine_raft::order_book::Fixed {
        self.inner.lock().await.state.bridge_liability(asset)
    }

    pub async fn bridge_backing(&self, asset: AssetId) -> Option<BridgeBacking> {
        self.inner.lock().await.state.bridge_backing(asset)
    }

    async fn build_snapshot_inner(
        &mut self,
    ) -> io::Result<SnapshotOf<OptionTypeConfig, Arc<[u8]>>> {
        let started = Instant::now();
        let (meta, state) = {
            let inner = self.inner.lock().await;
            (
                SnapshotMetaOf::<OptionTypeConfig> {
                    last_log_id: inner.last_applied_log,
                    last_membership: inner.last_membership.clone(),
                },
                // O(1): the encode task gets a copy-on-write reference. An
                // apply that lands during encoding pays the state copy, not
                // the snapshot task.
                inner.state.clone(),
            )
        };
        let clone_us = started.elapsed().as_micros() as u64;

        let dir = self.dir.clone();
        let write_meta = meta.clone();
        let (data, encode_ms, write_ms) = tokio::task::spawn_blocking(move || {
            let encode_started = Instant::now();
            let bytes = encode_snapshot(&write_meta, state.as_ref())?;
            let encode_ms = encode_started.elapsed().as_millis() as u64;
            let write_started = Instant::now();
            write_snapshot(&dir, &bytes)?;
            let write_ms = write_started.elapsed().as_millis() as u64;
            Ok::<_, io::Error>((Arc::<[u8]>::from(bytes), encode_ms, write_ms))
        })
        .await
        .map_err(|error| io::Error::other(format!("snapshot task failed: {error}")))??;

        let bytes = data.len() as u64;
        {
            let mut inner = self.inner.lock().await;
            inner.current_snapshot = Some(StoredSnapshot {
                meta: meta.clone(),
                data: data.clone(),
            });
        }

        self.snapshot_metrics
            .snapshots
            .fetch_add(1, Ordering::Relaxed);
        self.snapshot_metrics
            .last_duration_ms
            .store(started.elapsed().as_millis() as u64, Ordering::Relaxed);
        self.snapshot_metrics
            .last_clone_us
            .store(clone_us, Ordering::Relaxed);
        self.snapshot_metrics
            .last_encode_ms
            .store(encode_ms, Ordering::Relaxed);
        self.snapshot_metrics
            .last_write_ms
            .store(write_ms, Ordering::Relaxed);
        self.snapshot_metrics
            .last_bytes
            .store(bytes, Ordering::Relaxed);

        Ok(SnapshotOf::<OptionTypeConfig, _> {
            meta,
            snapshot: data,
        })
    }
}

impl RaftSnapshotBuilder<OptionTypeConfig> for OptionStateMachine {
    type SnapshotData = Arc<[u8]>;

    async fn build_snapshot(
        &mut self,
    ) -> io::Result<SnapshotOf<OptionTypeConfig, Self::SnapshotData>> {
        self.build_snapshot_inner().await
    }
}

impl RaftStateMachine<OptionTypeConfig> for OptionStateMachine {
    type SnapshotData = Arc<[u8]>;
    type SnapshotBuilder = Self;

    async fn applied_state(
        &mut self,
    ) -> Result<
        (
            Option<LogIdOf<OptionTypeConfig>>,
            StoredMembershipOf<OptionTypeConfig>,
        ),
        io::Error,
    > {
        let inner = self.inner.lock().await;
        Ok((inner.last_applied_log, inner.last_membership.clone()))
    }

    async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
    where
        Strm: Stream<Item = Result<EntryResponder<OptionTypeConfig>, io::Error>>
            + Unpin
            + OptionalSend,
    {
        while let Some((entry, responder)) = entries.try_next().await? {
            let (response, seq, pruned, user_events) = {
                #[cfg(feature = "bench-support")]
                let lock_started = Instant::now();
                let mut inner = self.inner.lock().await;
                #[cfg(feature = "bench-support")]
                self.bench_lock_wait_us
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(lock_started.elapsed().as_micros() as u64);
                inner.last_applied_log = Some(entry.log_id);
                let mut applied = false;
                let response = match &entry.payload {
                    EntryPayload::Blank => OptionResponse::none(),
                    EntryPayload::Normal(command) => {
                        let copy_started = Instant::now();
                        let shared = Arc::strong_count(&inner.state) > 1;
                        let state = Arc::make_mut(&mut inner.state);
                        if shared {
                            self.snapshot_metrics
                                .cow_clones
                                .fetch_add(1, Ordering::Relaxed);
                            self.snapshot_metrics.last_cow_clone_us.store(
                                copy_started.elapsed().as_micros() as u64,
                                Ordering::Relaxed,
                            );
                        }
                        applied = true;
                        state.apply(command)
                    }
                    EntryPayload::Membership(membership) => {
                        inner.last_membership =
                            StoredMembership::new(Some(entry.log_id), membership.clone());
                        OptionResponse::none()
                    }
                };
                if applied {
                    let state = Arc::make_mut(&mut inner.state);
                    (
                        response,
                        state.seq(),
                        state.take_pruned_archive(),
                        state.take_user_events(),
                    )
                } else {
                    (response, inner.state.seq(), Vec::new(), Vec::new())
                }
            };

            if !pruned.is_empty()
                && let Some(archive) = &self.archive
            {
                archive.enqueue(pruned);
            }

            self.state_watch.send_if_modified(|current| {
                let changed = seq > *current;
                if changed {
                    *current = seq;
                }
                changed
            });

            // The broadcast wakes the private-stream projector. It is local,
            // bounded and lossy by design: a lagging subscriber receives a
            // resync marker rather than blocking apply.
            let _ = self.user_events.send(AppliedUserEvents {
                seq,
                events: user_events,
            });

            if let Some(responder) = responder {
                responder.send(response);
            }
        }
        Ok(())
    }

    async fn install_snapshot(
        &mut self,
        meta: &SnapshotMetaOf<OptionTypeConfig>,
        snapshot: Self::SnapshotData,
    ) -> Result<(), io::Error> {
        let dir = self.dir.clone();
        let write_meta = meta.clone();
        let bytes = snapshot;
        let task_bytes = bytes.clone();
        let (state, data) = tokio::task::spawn_blocking(move || {
            let state = decode_snapshot::<OptionTypeConfig>(&task_bytes)?;
            state
                .validate()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            write_snapshot(&dir, &task_bytes)?;
            Ok::<_, io::Error>((state, task_bytes))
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
    ) -> Result<Option<SnapshotOf<OptionTypeConfig, Self::SnapshotData>>, io::Error> {
        let inner = self.inner.lock().await;
        Ok(inner
            .current_snapshot
            .as_ref()
            .map(|snapshot| SnapshotOf::<OptionTypeConfig, _> {
                meta: snapshot.meta.clone(),
                snapshot: snapshot.data.clone(),
            }))
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        self.clone()
    }
}

/// Write a canonical options snapshot for a benchmark fixture without going
/// through a live Raft group. Used by `benches/positions.rs`.
#[cfg(feature = "bench-support")]
pub fn write_benchmark_snapshot(dir: &Path, state: &OptionState) -> io::Result<usize> {
    std::fs::create_dir_all(dir)?;
    let meta = SnapshotMetaOf::<OptionTypeConfig>::default();
    let bytes = encode_snapshot(&meta, state)?;
    let len = bytes.len();
    write_snapshot(dir, &bytes)?;
    Ok(len)
}

#[cfg(feature = "bench-support")]
impl OptionStateMachine {
    /// Drain the per-apply state-lock wait samples collected by the benchmark
    /// build. Each value is the time spent waiting to acquire the state mutex
    /// before one applied Raft entry.
    pub fn take_bench_lock_wait_us(&self) -> Vec<u64> {
        let mut samples = self
            .bench_lock_wait_us
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::take(&mut *samples)
    }
}

fn encode_snapshot(
    meta: &SnapshotMetaOf<OptionTypeConfig>,
    state: &OptionState,
) -> io::Result<Vec<u8>> {
    postcard::to_allocvec(&SnapshotFile::<OptionTypeConfig> {
        meta: meta.clone(),
        state: state.canonical(),
    })
    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn decode_snapshot<C: RaftTypeConfig>(bytes: &[u8]) -> io::Result<OptionState> {
    let canonical = match postcard::from_bytes::<SnapshotFile<C>>(bytes) {
        Ok(payload) => payload.state,
        Err(v5_error) => match postcard::from_bytes::<SnapshotFileV4<C>>(bytes) {
            Ok(payload) => CanonicalState::from(payload.state),
            Err(_) => match postcard::from_bytes::<SnapshotFileV3<C>>(bytes) {
                Ok(payload) => CanonicalState::from(payload.state),
                Err(_) => match postcard::from_bytes::<SnapshotFileV2<C>>(bytes) {
                    Ok(payload) => payload.state.into(),
                    Err(_) => {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, v5_error));
                    }
                },
            },
        },
    };
    let mut state = OptionState::from_canonical_unindexed(canonical);
    // Both local restart and learner snapshot install go through here. An
    // older snapshot may still carry closed zero-size position rows.
    state.trim_terminal_on_load();
    Ok(state)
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

type SnapshotRecord<C> = (SnapshotMetaOf<C>, OptionState, Arc<[u8]>);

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
            "option snapshot is shorter than its header",
        ));
    }
    if &bytes[..SNAPSHOT_MAGIC.len()] != SNAPSHOT_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "option snapshot magic mismatch",
        ));
    }
    let version_offset = SNAPSHOT_MAGIC.len();
    let version = u32::from_le_bytes(
        bytes[version_offset..version_offset + 4]
            .try_into()
            .expect("slice length checked"),
    );
    // v2 has no penalty field on a liquidation record, v3 has no
    // client-order-id mapping and v4 has no replicated fill history; all
    // migrate with empty defaults.
    if version != SNAPSHOT_VERSION
        && version != SNAPSHOT_VERSION_V4
        && version != SNAPSHOT_VERSION_V3
        && version != 2
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported option snapshot version {version}"),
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
            "option snapshot CRC mismatch",
        ));
    }

    let (meta, canonical) = if version == 2 {
        let payload: SnapshotFileV2<C> = postcard::from_bytes(body)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        (payload.meta, payload.state.into())
    } else if version == SNAPSHOT_VERSION_V3 {
        let payload: SnapshotFileV3<C> = postcard::from_bytes(body)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        (payload.meta, CanonicalState::from(payload.state))
    } else if version == SNAPSHOT_VERSION_V4 {
        let payload: SnapshotFileV4<C> = postcard::from_bytes(body)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        (payload.meta, CanonicalState::from(payload.state))
    } else {
        let payload: SnapshotFile<C> = postcard::from_bytes(body)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        (payload.meta, payload.state)
    };
    let mut state = OptionState::from_canonical_unindexed(canonical);
    state.trim_terminal_on_load();
    Ok(Some((meta, state, Arc::<[u8]>::from(body.to_vec()))))
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// Appends pruned terminal rows to `<archive>/terminal.jsonl`. Best-effort:
/// a failed archive never fails apply or changes replicated state, but it is
/// logged loudly because the row is otherwise gone after the cap.
fn append_archive(dir: &Path, records: &[ArchiveRecord]) {
    let path = dir.join("terminal.jsonl");
    let result = (|| -> io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        for record in records {
            serde_json::to_writer(&mut file, record)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            file.write_all(b"\n")?;
        }
        file.sync_data()
    })();
    if let Err(error) = result {
        tracing::warn!(
            path = %path.display(),
            %error,
            records = records.len(),
            "option terminal archive append failed"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use matchengine_raft::order_book::Fixed;

    use crate::types::OptionCommand;
    use crate::types::OptionPosition;
    use crate::types::OptionPositionState;
    use crate::types::OrderSide;

    fn meta() -> SnapshotMetaOf<OptionTypeConfig> {
        SnapshotMetaOf::<OptionTypeConfig> {
            last_log_id: None,
            last_membership: StoredMembership::default(),
        }
    }

    fn spec() -> OptionContractSpec {
        OptionContractSpec {
            contract_id: 1,
            target: 1,
            symbol_id: 1,
            underlying_id: 1,
            contract_multiplier: Fixed::from_units(100),
            quote_asset: 2,
            settlement_asset: 2,
            premium_asset: 2,
            expiry_ts: 1_800_000_000_000,
            last_trade_ts: 1_799_999_000_000,
            settlement_ts: 1_800_000_100_000,
            strike: Fixed::from_units(500),
            right: crate::types::OptionRight::Call,
            exercise_style: crate::types::ExerciseStyle::European,
            settlement_style: crate::types::SettlementStyle::Cash,
            price_tick: Fixed::from_units(1) / Fixed::from_units(100),
            qty_step: Fixed::from_units(1),
            min_order: Fixed::from_units(1),
            max_order: Fixed::from_units(1_000),
            max_position: Fixed::from_units(1_000),
            max_exercise: Fixed::from_units(1_000),
            status: crate::types::ContractStatus::Trading,
            auto_exercise: true,
            price_band_bps: 500,
            max_leverage: 5,
            margin_tiers: vec![],
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: Fixed::ZERO,
            exercise_fee_rate: Fixed::ZERO,
            settlement_fee_rate: Fixed::ZERO,
            insurance_pool: 1,
        }
    }

    fn place(order_id: u128, user: u64, side: OrderSide, hold_id: u128) -> OptionCommand {
        OptionCommand::PlaceOptionIntent {
            order_id,
            client_key: order_id,
            user,
            contract: 1,
            side,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            margin_mode: crate::types::MarginMode::Standard,
            requested_leverage: 5,
            expected_risk_epoch: 0,
            max_initial_margin: Fixed::ZERO,
            reduce_only: false,
            hold_id,
            now_ms: 1_799_998_500_000,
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
    fn archive_sink_drains_on_drop() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "options-archive-sink-{}-{stamp}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sink = ArchiveSink::spawn(dir.clone()).unwrap();
        sink.enqueue(vec![ArchiveRecord::Contract { spec: spec() }]);
        sink.enqueue(vec![ArchiveRecord::SettlementRecord {
            record: crate::types::OptionSettlement {
                contract: 1,
                user: 7,
                contracts: Fixed::from_units(1),
                settlement_price: Fixed::from_units(600),
                intrinsic: Fixed::from_units(100),
                value: Fixed::from_units(10_000),
                fee: Fixed::ZERO,
                shortfall: Fixed::ZERO,
                long: true,
                seq: 3,
            },
        }]);
        drop(sink);
        let body = std::fs::read_to_string(dir.join("terminal.jsonl")).unwrap();
        let records: Vec<serde_json::Value> = body
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["kind"], "contract");
        assert_eq!(records[1]["kind"], "settlement_record");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn large_snapshot_uses_copy_on_write_and_reports_metrics() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "options-snapshot-cow-{}-{stamp}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let mut machine = OptionStateMachine::open(&dir).unwrap();
        let mut canonical = OptionState::default().canonical();
        for user in 1..=100_000u64 {
            canonical.positions.push(OptionPosition {
                user,
                contract: 1,
                size: Fixed::from_units(1),
                entry_price: Fixed::from_units(100),
                margin: Fixed::from_units(10_000),
                realized_pnl: Fixed::ZERO,
                im_per_contract: Fixed::from_units(10_000),
                mm_per_contract: Fixed::from_units(3_000),
                risk_epoch: 1,
                margin_mode: crate::types::MarginMode::Standard,
                requested_leverage: 5,
                state: OptionPositionState::Open,
                opened_seq: 1,
                updated_seq: 1,
            });
        }
        let state = OptionState::from_canonical(canonical);
        {
            let mut inner = machine.inner.lock().await;
            inner.state = Arc::new(state);
        }

        let started = Instant::now();
        let mut builder = machine.clone();
        let snapshot_task = tokio::spawn(async move { builder.build_snapshot().await });
        for _ in 0..10_000 {
            if Arc::strong_count(&machine.inner.lock().await.state) > 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            Arc::strong_count(&machine.inner.lock().await.state) > 1,
            "snapshot builder did not take a copy-on-write state reference"
        );

        // A real apply through the Raft state machine while the encode task
        // still holds the snapshot Arc must trigger one COW copy and record it.
        use openraft::storage::RaftStateMachine as _;
        let leader = openraft::impls::leader_id_adv::LeaderId {
            term: 1u64,
            node_id: 1u64,
        };
        let log_id = openraft::LogId::new(leader, 1);
        let entry: openraft::alias::EntryOf<OptionTypeConfig> = openraft::Entry {
            log_id,
            payload: EntryPayload::Normal(OptionCommand::Noop),
        };
        let apply_started = Instant::now();
        machine
            .apply(futures::stream::iter(vec![Ok::<_, io::Error>((
                entry, None,
            ))]))
            .await
            .unwrap();
        let copy_us = apply_started.elapsed().as_micros();
        let snapshot = snapshot_task.await.unwrap().unwrap();
        assert!(snapshot.snapshot.len() > 1_000_000);
        let metrics = machine.snapshot_metrics();
        assert_eq!(metrics.snapshots, 1);
        assert_eq!(metrics.cow_clones, 1);
        assert!(metrics.last_bytes > 1_000_000);
        assert!(
            metrics.last_clone_us < 10_000,
            "the Arc snapshot clone must stay O(1): {metrics:?}"
        );
        assert!(
            copy_us < 2_000_000,
            "the COW copy must stay bounded at 100k positions: {copy_us} us"
        );
        assert_eq!(machine.seq().await, 1);
        let captured = decode_snapshot::<OptionTypeConfig>(&snapshot.snapshot).unwrap();
        assert_eq!(captured.seq(), 0, "snapshot keeps the pre-apply state");
        eprintln!(
            "100k-position snapshot: {metrics:?} in {:?} (overlap apply COW {copy_us} us)",
            started.elapsed()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v8_snapshot_preserves_client_order_ids() {
        let mut state = OptionState::default();
        assert!(
            state
                .apply(&OptionCommand::ConfigureContract { spec: spec() })
                .is_ok()
        );
        assert!(
            state
                .apply(&OptionCommand::CreditCollateral {
                    transfer_id: 1,
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(100_000),
                })
                .is_ok()
        );
        let OptionCommand::PlaceOptionIntent {
            order_id,
            client_key,
            user,
            contract,
            side,
            price,
            volume,
            margin_mode,
            requested_leverage,
            expected_risk_epoch,
            max_initial_margin,
            reduce_only,
            hold_id,
            now_ms,
            engine_order,
        } = place(10, 7, OrderSide::Buy, 12)
        else {
            unreachable!()
        };
        assert!(
            state
                .apply(&OptionCommand::PlaceOptionIntentWithClientOrderId {
                    order_id,
                    client_key,
                    user,
                    contract,
                    side,
                    price,
                    volume,
                    margin_mode,
                    requested_leverage,
                    expected_risk_epoch,
                    max_initial_margin,
                    reduce_only,
                    hold_id,
                    now_ms,
                    client_order_id: "opt-client-1".to_string(),
                    engine_order,
                })
                .is_ok()
        );
        assert_eq!(
            state.order_view(10).unwrap().client_order_id.as_deref(),
            Some("opt-client-1")
        );
        let body = encode_snapshot(&meta(), &state).unwrap();
        let loaded = decode_snapshot::<OptionTypeConfig>(&body).unwrap();
        assert_eq!(
            loaded.order_view(10).unwrap().client_order_id.as_deref(),
            Some("opt-client-1")
        );
        loaded.validate().unwrap();
    }

    #[test]
    fn v4_snapshot_loads_without_fill_history() {
        // A v4 snapshot body ends at client_order_ids and has no fill_records
        // vector; it decodes with an empty replicated fill history.
        let v4 = SnapshotFileV4::<OptionTypeConfig> {
            meta: meta(),
            state: CanonicalStateV4::default(),
        };
        let bytes = postcard::to_allocvec(&v4).unwrap();
        let state = decode_snapshot::<OptionTypeConfig>(&bytes).expect("v4 snapshot decodes");
        assert_eq!(state.seq(), 0);
        assert!(
            state
                .fills_for_user_contract(7, 1, None, None, None, None, 10)
                .is_empty()
        );
    }

    #[test]
    fn v2_snapshot_liquidation_record_defaults_the_penalty() {
        // A v2 snapshot body has no trailing `penalty` on each frozen
        // liquidation record; the new voter decodes it as zero.
        let v2 = SnapshotFileV2::<OptionTypeConfig> {
            meta: meta(),
            state: CanonicalStateV2 {
                liquidation_decisions: vec![OptionLiquidationV2 {
                    decision_id: 7,
                    user: 8,
                    contract: 1,
                    position_seq: 4,
                    mark_epoch: 1,
                    mark: Fixed::from_units(2_000),
                    execution_price: Fixed::from_units(2_000),
                    bankruptcy_price: Fixed::from_units(1_200),
                    contracts: Fixed::from_units(1),
                    margin_released: Fixed::from_units(10_000),
                    cost: Fixed::from_units(200_000),
                    fee: Fixed::from_units(2_000),
                    insurance_draw: Fixed::from_units(50_000),
                    shortfall: Fixed::from_units(42_000),
                    reason: "margin_call".to_string(),
                    evidence: "v2".to_string(),
                    created_seq: 9,
                }],
                seq: 9,
                ..CanonicalStateV2::default()
            },
        };
        let bytes = postcard::to_allocvec(&v2).unwrap();
        let state = decode_snapshot::<OptionTypeConfig>(&bytes).expect("v2 snapshot decodes");
        assert_eq!(state.seq(), 9);
        let record = state.liquidation(7).expect("v2 liquidation");
        assert_eq!(record.penalty, Fixed::ZERO);
        assert_eq!(record.shortfall, Fixed::from_units(42_000));
    }

    #[test]
    fn snapshot_round_trips_accounts_orders_positions_and_bridge_state() {
        let mut state = OptionState::default();
        assert!(
            state
                .apply(&OptionCommand::ConfigureContract { spec: spec() })
                .is_ok()
        );
        for (user, transfer) in [(7, 1), (8, 2)] {
            assert!(
                state
                    .apply(&OptionCommand::CreditCollateral {
                        transfer_id: transfer,
                        user,
                        asset: 2,
                        amount: Fixed::from_units(100_000),
                    })
                    .is_ok()
            );
        }
        assert!(state.apply(&place(10, 7, OrderSide::Buy, 12)).is_ok());
        assert!(state.apply(&place(20, 8, OrderSide::Buy, 22)).is_ok());
        assert!(
            state
                .apply(&OptionCommand::BindOptionOrder {
                    order_id: 10,
                    engine_id: 1,
                    engine_sequence: 1,
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&OptionCommand::BindOptionOrder {
                    order_id: 20,
                    engine_id: 1,
                    engine_sequence: 2,
                })
                .is_ok()
        );
        let fill = crate::types::OptionEvent {
            event_id: matchengine_raft::match_result::EventId {
                log_index: 1,
                ordinal: 0,
            },
            kind: crate::types::OptionEventKind::Fill,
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
                .apply(&OptionCommand::ApplyOptionEvents {
                    target: 1,
                    engine_id: 1,
                    events: std::sync::Arc::new(vec![fill]),
                })
                .is_ok()
        );
        // The first buy rests (no maker yet); the second buy is filled by a
        // synthetic taker counterparty in the test below when both orders
        // exist. Here both buys simply rest.
        assert!(
            state
                .apply(&OptionCommand::SetTargetStatus {
                    target: 1,
                    close_only: true,
                    reason: "test".to_string(),
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&OptionCommand::BeginBridgeTransfer {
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
                .apply(&OptionCommand::AdvanceBridgeTransfer {
                    transfer_id: 42,
                    to: crate::types::BridgeState::SpotSourceApplied,
                    now_ms: 1_100,
                })
                .is_ok()
        );

        let body = encode_snapshot(&meta(), &state).unwrap();
        let loaded = decode_snapshot::<OptionTypeConfig>(&body).unwrap();
        assert_eq!(loaded.seq(), state.seq());
        assert_eq!(loaded.available(7, 2), state.available(7, 2));
        assert_eq!(loaded.held(7, 2), state.held(7, 2));
        assert!(loaded.target_status(1).unwrap().close_only);
        let bridge = loaded.bridge_transfer(42).unwrap();
        assert_eq!(bridge.state, crate::types::BridgeState::SpotSourceApplied);
        assert_eq!(bridge.user, 7);
        assert_eq!(loaded.bridge_stats().pending, 1);
        loaded.validate().unwrap();
    }

    #[test]
    fn decode_snapshot_trims_closed_positions_from_an_old_body() {
        let mut state = OptionState::default();
        assert!(
            state
                .apply(&OptionCommand::ConfigureContract { spec: spec() })
                .is_ok()
        );
        let mut canonical = state.canonical();
        canonical.positions.push(OptionPosition {
            user: 9,
            contract: 1,
            size: Fixed::ZERO,
            entry_price: Fixed::ZERO,
            margin: Fixed::ZERO,
            realized_pnl: Fixed::ZERO,
            im_per_contract: Fixed::ZERO,
            mm_per_contract: Fixed::ZERO,
            risk_epoch: 0,
            margin_mode: crate::types::MarginMode::Standard,
            requested_leverage: 1,
            state: OptionPositionState::Closed,
            opened_seq: 1,
            updated_seq: 1,
        });
        let body = postcard::to_allocvec(&SnapshotFile::<OptionTypeConfig> {
            meta: meta(),
            state: canonical,
        })
        .unwrap();
        let loaded = decode_snapshot::<OptionTypeConfig>(&body).unwrap();
        assert!(loaded.position(9, 1).is_none());
        loaded.validate().unwrap();
    }

    #[test]
    fn snapshot_preserves_outbox_leases() {
        let mut state = OptionState::default();
        assert!(
            state
                .apply(&OptionCommand::ConfigureContract { spec: spec() })
                .is_ok()
        );
        assert!(
            state
                .apply(&OptionCommand::CreditCollateral {
                    transfer_id: 1,
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(100_000),
                })
                .is_ok()
        );
        assert!(state.apply(&place(10, 7, OrderSide::Buy, 12)).is_ok());
        assert_eq!(
            state
                .claim_outbox(77, 1_000, 5_000, 10, &[], state.seq())
                .len(),
            1
        );
        let body = encode_snapshot(&meta(), &state).unwrap();
        let loaded = decode_snapshot::<OptionTypeConfig>(&body).unwrap();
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
            "matchengine-options-snapshot-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let state = OptionState::default();
        let body = encode_snapshot(&meta(), &state).unwrap();
        write_snapshot(&dir, &body).unwrap();
        let mut bytes = std::fs::read(dir.join(SNAPSHOT_FILE)).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        std::fs::write(dir.join(SNAPSHOT_FILE), bytes).unwrap();
        assert!(read_snapshot::<OptionTypeConfig>(&dir).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
