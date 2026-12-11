//! Raft state machine backed by the option ledger's persistent snapshot.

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
use tokio::sync::broadcast;
use tokio::sync::watch;

use crate::OptionTypeConfig;
use crate::state::ArchiveRecord;
use crate::state::CanonicalState;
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
use crate::types::InsuranceFund;
use crate::types::OptionAccountRisk;
use crate::types::OptionContractSpec;
use crate::types::OptionLiquidation;
use crate::types::OptionMark;
use crate::types::OptionPositionView;
use crate::types::OptionResponse;
use crate::types::OptionRiskCheckpoint;
use crate::types::OptionRiskPolicy;
use crate::types::OptionRiskView;
use crate::types::OptionSettlement;
use crate::types::OptionStats;
use crate::types::OrderId;
use crate::types::OrderView;
use crate::types::OutboxRecord;
use crate::types::TargetId;
use crate::types::TargetStatus;
use crate::types::TransferId;
use crate::types::UnderlyingId;
use crate::types::UserId;
use crate::types::UserOverviewView;
use crate::types::UserStateView;

const SNAPSHOT_FILE: &str = "current.snap";
const SNAPSHOT_MAGIC: &[u8; 8] = b"MROPTSNP";
/// Options-ledger snapshot schema. It starts at 1: the crate is a new release
/// train and does not share the spot ledger's snapshot lineage.
const SNAPSHOT_VERSION: u32 = 2;
const SNAPSHOT_HEADER_LEN: usize = SNAPSHOT_MAGIC.len() + 4 + 4;

#[derive(Debug)]
pub struct StoredSnapshot {
    pub meta: SnapshotMetaOf<OptionTypeConfig>,
    pub data: Arc<[u8]>,
}

struct Inner {
    state: OptionState,
    last_applied_log: Option<LogIdOf<OptionTypeConfig>>,
    last_membership: StoredMembershipOf<OptionTypeConfig>,
    current_snapshot: Option<StoredSnapshot>,
}

/// Replicated option ledger state machine. Cloning shares the same state and is
/// used by OpenRaft's snapshot builder and the read API.
#[derive(Clone)]
pub struct OptionStateMachine {
    dir: PathBuf,
    /// Optional node-local terminal archive. Pruned rows are appended to
    /// `terminal.jsonl` before they leave the state; the archive is not
    /// replicated and does not affect the state hash (#56/R3).
    archive_dir: Option<PathBuf>,
    inner: Arc<Mutex<Inner>>,
    /// Applied sequence. Read/wait paths use it as a coarse wakeup clock.
    state_watch: watch::Sender<u64>,
    /// Local user-event feed for the BFF private WebSocket. The broadcast is
    /// process-local and not replicated or snapshotted.
    user_events: broadcast::Sender<AppliedUserEvents>,
}

#[derive(Serialize, Deserialize)]
#[serde(bound = "")]
struct SnapshotFile<C: RaftTypeConfig> {
    meta: SnapshotMetaOf<C>,
    state: CanonicalState,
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
        if let Some(archive) = &archive_dir {
            std::fs::create_dir_all(archive)?;
        }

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
            archive_dir,
            inner: Arc::new(Mutex::new(Inner {
                state,
                last_applied_log,
                last_membership,
                current_snapshot,
            })),
            state_watch,
            user_events,
        })
    }

    pub async fn state(&self) -> OptionState {
        self.inner.lock().await.state.clone()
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
            inner.state.claimable_outbox(worker, now_ms, limit, targets),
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
    ) -> Vec<OptionPositionView> {
        self.inner.lock().await.state.positions_page(after, limit)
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
        let (meta, state) = {
            let inner = self.inner.lock().await;
            (
                SnapshotMetaOf::<OptionTypeConfig> {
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
                let mut inner = self.inner.lock().await;
                inner.last_applied_log = Some(entry.log_id);
                let response = match &entry.payload {
                    EntryPayload::Blank => OptionResponse::none(),
                    EntryPayload::Normal(command) => inner.state.apply(command),
                    EntryPayload::Membership(membership) => {
                        inner.last_membership =
                            StoredMembership::new(Some(entry.log_id), membership.clone());
                        OptionResponse::none()
                    }
                };
                (
                    response,
                    inner.state.seq(),
                    inner.state.take_pruned_archive(),
                    inner.state.take_user_events(),
                )
            };

            if !pruned.is_empty()
                && let Some(dir) = &self.archive_dir
            {
                append_archive(dir, &pruned);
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
        let bytes = snapshot.to_vec();
        let (state, data) = tokio::task::spawn_blocking(move || {
            let state = decode_snapshot::<OptionTypeConfig>(&bytes)?;
            state
                .validate()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            write_snapshot(&dir, &bytes)?;
            Ok::<_, io::Error>((state, Arc::<[u8]>::from(bytes)))
        })
        .await
        .map_err(|error| io::Error::other(format!("snapshot task failed: {error}")))??;

        let mut inner = self.inner.lock().await;
        inner.state = state;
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
    let payload: SnapshotFile<C> = postcard::from_bytes(bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let mut state = OptionState::from_canonical(payload.state);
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
    if version != SNAPSHOT_VERSION {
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

    let payload: SnapshotFile<C> = postcard::from_bytes(body)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let mut state = OptionState::from_canonical(payload.state);
    state.trim_terminal_on_load();
    Ok(Some((
        payload.meta,
        state,
        Arc::<[u8]>::from(body.to_vec()),
    )))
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
