//! Raft state machine backed by the delivery ledger's persistent snapshot.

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

use crate::DeliveryTypeConfig;
use crate::state::CanonicalState;
use crate::state::DeliveryState;
use crate::types::AccountView;
use crate::types::BindingPage;
use crate::types::ConditionalOrder;
use crate::types::ContractId;
use crate::types::ContractRiskView;
use crate::types::ContractSpec;
use crate::types::DecisionRecord;
use crate::types::DeliveryResponse;
use crate::types::DeliveryStats;
use crate::types::InsuranceFund;
use crate::types::MarkPoint;
use crate::types::OrderId;
use crate::types::OrderView;
use crate::types::OutboxRecord;
use crate::types::PositionRisk;
use crate::types::PositionView;
use crate::types::RiskOrderView;
use crate::types::RouterBinding;
use crate::types::TargetId;
use crate::types::TargetStatus;

const SNAPSHOT_FILE: &str = "current.snap";
const SNAPSHOT_MAGIC: &[u8] = b"MRDLVSNAP";
/// Delivery ledger snapshot schema v1. The schema is independent from the
/// spot/perp/options release trains.
const SNAPSHOT_VERSION: u32 = 1;
const SNAPSHOT_HEADER_LEN: usize = SNAPSHOT_MAGIC.len() + 4 + 4;

#[derive(Debug)]
pub struct StoredSnapshot {
    pub meta: SnapshotMetaOf<DeliveryTypeConfig>,
    pub data: Arc<[u8]>,
}

struct Inner {
    /// Shared with snapshot capture; the next apply does the copy-on-write.
    state: Arc<DeliveryState>,
    last_applied_log: Option<LogIdOf<DeliveryTypeConfig>>,
    last_membership: StoredMembershipOf<DeliveryTypeConfig>,
    current_snapshot: Option<StoredSnapshot>,
}

/// Replicated delivery ledger state machine. Cloning shares the same state and is
/// used by OpenRaft's snapshot builder and the read API.
#[derive(Clone)]
pub struct DeliveryStateMachine {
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

impl DeliveryStateMachine {
    pub fn open(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;

        let (state, last_applied_log, last_membership, current_snapshot) =
            match read_snapshot::<DeliveryTypeConfig>(&dir)? {
                Some((meta, state, data)) => (
                    state,
                    meta.last_log_id,
                    meta.last_membership.clone(),
                    Some(StoredSnapshot { meta, data }),
                ),
                None => (
                    DeliveryState::default(),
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

        Ok(Self {
            dir,
            inner: Arc::new(Mutex::new(Inner {
                state: Arc::new(state),
                last_applied_log,
                last_membership,
                current_snapshot,
            })),
            state_watch,
        })
    }

    pub async fn state(&self) -> DeliveryState {
        self.inner.lock().await.state.as_ref().clone()
    }

    pub async fn seq(&self) -> u64 {
        self.inner.lock().await.state.seq()
    }

    pub fn subscribe_state(&self) -> watch::Receiver<u64> {
        self.state_watch.subscribe()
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
            ("contracts".to_string(), stats.contracts),
            ("positions".to_string(), stats.positions),
            ("orders".to_string(), stats.orders),
            ("conditionalOrders".to_string(), stats.conditional_orders),
            ("decisions".to_string(), stats.decisions),
            ("bindings".to_string(), stats.bindings),
            ("pendingOutbox".to_string(), stats.pending_outbox),
            ("outboxLeases".to_string(), stats.outbox_leases),
            ("settlementRecords".to_string(), stats.settlement_records),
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

    pub async fn stats(&self) -> DeliveryStats {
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

    pub async fn position_view(&self, user: u64, contract: ContractId) -> Option<PositionView> {
        self.inner.lock().await.state.position_view(user, contract)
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

    pub async fn open_orders_by_contract(
        &self,
        contract: ContractId,
        limit: usize,
    ) -> Vec<OrderView> {
        self.inner
            .lock()
            .await
            .state
            .open_orders_by_contract(contract, limit)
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

    pub async fn contracts_view(&self) -> Vec<ContractSpec> {
        self.inner.lock().await.state.contracts_view()
    }

    pub async fn accounts_page(&self, limit: usize) -> Vec<crate::state::AccountRow> {
        self.inner.lock().await.state.accounts_page(limit)
    }

    pub async fn user_state_view(
        &self,
        user: u64,
        asset: u32,
        contract: u32,
        conditional_limit: usize,
        transfer_limit: usize,
    ) -> crate::types::UserStateView {
        self.inner.lock().await.state.user_state_view(
            user,
            asset,
            contract,
            conditional_limit,
            transfer_limit,
        )
    }

    pub async fn contract_view(&self, contract: ContractId) -> Option<ContractSpec> {
        self.inner.lock().await.state.contract(contract)
    }

    pub async fn mark_view(&self, contract: ContractId) -> Option<MarkPoint> {
        self.inner.lock().await.state.mark_view(contract)
    }

    pub async fn settlement(
        &self,
        contract: ContractId,
    ) -> Option<crate::types::DeliverySettlement> {
        self.inner.lock().await.state.settlement_view(contract)
    }

    pub async fn settlement_records(
        &self,
        contract: ContractId,
        limit: usize,
    ) -> Vec<crate::types::DeliverySettlementRecord> {
        self.inner
            .lock()
            .await
            .state
            .settlement_records_view(contract, limit)
    }

    pub async fn insurance_view(&self, pool: u32) -> Option<InsuranceFund> {
        self.inner.lock().await.state.insurance_view(pool)
    }

    pub async fn contract_risk(&self, contract: ContractId) -> Option<ContractRiskView> {
        self.inner.lock().await.state.contract_risk(contract)
    }

    pub async fn position_risk(
        &self,
        user: u64,
        contract: ContractId,
        mark: matchengine_raft::order_book::Fixed,
    ) -> Option<PositionRisk> {
        self.inner
            .lock()
            .await
            .state
            .position_risk(user, contract, mark)
    }

    pub async fn liquidation_candidates(
        &self,
        contract: ContractId,
        mark: matchengine_raft::order_book::Fixed,
        limit: usize,
    ) -> Vec<PositionRisk> {
        self.inner
            .lock()
            .await
            .state
            .liquidation_candidates(contract, mark, limit)
    }

    pub async fn risk_orders(&self, contract: ContractId, limit: usize) -> Vec<RiskOrderView> {
        self.inner
            .lock()
            .await
            .state
            .risk_orders(contract, limit)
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
        contract: ContractId,
        mark: matchengine_raft::order_book::Fixed,
        cursor: Option<OrderId>,
        limit: usize,
    ) -> Vec<ConditionalOrder> {
        self.inner
            .lock()
            .await
            .state
            .triggerable(contract, mark, cursor, limit)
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

    async fn build_snapshot_inner(
        &mut self,
    ) -> io::Result<SnapshotOf<DeliveryTypeConfig, Arc<[u8]>>> {
        let (meta, state) = {
            let inner = self.inner.lock().await;
            (
                SnapshotMetaOf::<DeliveryTypeConfig> {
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

        Ok(SnapshotOf::<DeliveryTypeConfig, _> {
            meta,
            snapshot: data,
        })
    }
}

impl RaftSnapshotBuilder<DeliveryTypeConfig> for DeliveryStateMachine {
    type SnapshotData = Arc<[u8]>;

    async fn build_snapshot(
        &mut self,
    ) -> io::Result<SnapshotOf<DeliveryTypeConfig, Self::SnapshotData>> {
        self.build_snapshot_inner().await
    }
}

impl RaftStateMachine<DeliveryTypeConfig> for DeliveryStateMachine {
    type SnapshotData = Arc<[u8]>;
    type SnapshotBuilder = Self;

    async fn applied_state(
        &mut self,
    ) -> Result<
        (
            Option<LogIdOf<DeliveryTypeConfig>>,
            StoredMembershipOf<DeliveryTypeConfig>,
        ),
        io::Error,
    > {
        let inner = self.inner.lock().await;
        Ok((inner.last_applied_log, inner.last_membership.clone()))
    }

    async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
    where
        Strm: Stream<Item = Result<EntryResponder<DeliveryTypeConfig>, io::Error>>
            + Unpin
            + OptionalSend,
    {
        while let Some((entry, responder)) = entries.try_next().await? {
            let (response, seq) = {
                let mut inner = self.inner.lock().await;
                inner.last_applied_log = Some(entry.log_id);
                let response = match &entry.payload {
                    EntryPayload::Blank => DeliveryResponse::none(),
                    EntryPayload::Normal(command) => Arc::make_mut(&mut inner.state).apply(command),
                    EntryPayload::Membership(membership) => {
                        inner.last_membership =
                            StoredMembership::new(Some(entry.log_id), membership.clone());
                        DeliveryResponse::none()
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
        meta: &SnapshotMetaOf<DeliveryTypeConfig>,
        snapshot: Self::SnapshotData,
    ) -> Result<(), io::Error> {
        let dir = self.dir.clone();
        let write_meta = meta.clone();
        let bytes = snapshot.to_vec();
        let (state, data) = tokio::task::spawn_blocking(move || {
            let state = decode_snapshot::<DeliveryTypeConfig>(&bytes)?;
            state
                .validate()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            write_snapshot(&dir, &bytes)?;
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
    ) -> Result<Option<SnapshotOf<DeliveryTypeConfig, Self::SnapshotData>>, io::Error> {
        let inner = self.inner.lock().await;
        Ok(inner
            .current_snapshot
            .as_ref()
            .map(|snapshot| SnapshotOf::<DeliveryTypeConfig, _> {
                meta: snapshot.meta.clone(),
                snapshot: snapshot.data.clone(),
            }))
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        self.clone()
    }
}

fn encode_snapshot(
    meta: &SnapshotMetaOf<DeliveryTypeConfig>,
    state: &DeliveryState,
) -> io::Result<Vec<u8>> {
    postcard::to_allocvec(&SnapshotFile::<DeliveryTypeConfig> {
        meta: meta.clone(),
        state: state.canonical(),
    })
    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn decode_snapshot<C: RaftTypeConfig>(bytes: &[u8]) -> io::Result<DeliveryState> {
    let payload: SnapshotFile<C> = postcard::from_bytes(bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok(DeliveryState::from_canonical(payload.state))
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

type SnapshotRecord<C> = (SnapshotMetaOf<C>, DeliveryState, Arc<[u8]>);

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
            "delivery snapshot is shorter than its header",
        ));
    }
    if &bytes[..SNAPSHOT_MAGIC.len()] != SNAPSHOT_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "delivery snapshot magic mismatch",
        ));
    }
    let version_offset = SNAPSHOT_MAGIC.len();
    let version = u32::from_le_bytes(
        bytes[version_offset..version_offset + 4]
            .try_into()
            .expect("slice length checked"),
    );
    if version != SNAPSHOT_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported delivery snapshot version {version}"),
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
            "delivery snapshot CRC mismatch",
        ));
    }

    let payload: SnapshotFile<C> = postcard::from_bytes(body)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let (meta, canonical) = (payload.meta, payload.state);
    Ok(Some((
        meta,
        DeliveryState::from_canonical(canonical),
        Arc::<[u8]>::from(body.to_vec()),
    )))
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta() -> SnapshotMetaOf<DeliveryTypeConfig> {
        SnapshotMetaOf::<DeliveryTypeConfig> {
            last_log_id: None,
            last_membership: StoredMembership::default(),
        }
    }

    #[test]
    fn snapshot_v1_round_trips_with_mrdlvsnap_magic() {
        let state = DeliveryState::default();
        let bytes = encode_snapshot(&meta(), &state).unwrap();
        let loaded = decode_snapshot::<DeliveryTypeConfig>(&bytes).unwrap();
        assert_eq!(loaded.seq(), state.seq());
        assert!(loaded.validate().is_ok());

        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "matchengine-delivery-snapshot-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        write_snapshot(&dir, &bytes).unwrap();
        let stored = std::fs::read(dir.join(SNAPSHOT_FILE)).unwrap();
        assert_eq!(&stored[..SNAPSHOT_MAGIC.len()], SNAPSHOT_MAGIC);
        assert_eq!(
            u32::from_le_bytes(
                stored[SNAPSHOT_MAGIC.len()..SNAPSHOT_MAGIC.len() + 4]
                    .try_into()
                    .unwrap()
            ),
            1
        );
        let (_, restored, _) = read_snapshot::<DeliveryTypeConfig>(&dir).unwrap().unwrap();
        assert_eq!(restored.seq(), state.seq());

        // An unsupported version is rejected rather than misdecoded.
        let mut bad = stored;
        let offset = SNAPSHOT_MAGIC.len();
        bad[offset..offset + 4].copy_from_slice(&2_u32.to_le_bytes());
        std::fs::write(dir.join(SNAPSHOT_FILE), bad).unwrap();
        assert!(read_snapshot::<DeliveryTypeConfig>(&dir).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
