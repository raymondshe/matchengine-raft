//! Raft state machine backed by a persistent ledger snapshot.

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

use crate::LedgerTypeConfig;
use crate::state::CanonicalState;
use crate::state::LedgerState;
use crate::types::AccountView;
use crate::types::LedgerResponse;
use crate::types::OrderId;
use crate::types::OrderView;
use crate::types::OutboxRecord;
use crate::types::TargetId;

const SNAPSHOT_FILE: &str = "current.snap";
const SNAPSHOT_MAGIC: &[u8; 8] = b"MRLGSNAP";
const SNAPSHOT_VERSION: u32 = 4;
const SNAPSHOT_HEADER_LEN: usize = SNAPSHOT_MAGIC.len() + 4 + 4;

#[derive(Debug)]
pub struct StoredSnapshot {
    pub meta: SnapshotMetaOf<LedgerTypeConfig>,
    pub data: Arc<[u8]>,
}

struct Inner {
    state: LedgerState,
    last_applied_log: Option<LogIdOf<LedgerTypeConfig>>,
    last_membership: StoredMembershipOf<LedgerTypeConfig>,
    current_snapshot: Option<StoredSnapshot>,
}

/// Replicated ledger state machine. Cloning shares the same state and is used
/// by OpenRaft's snapshot builder.
#[derive(Clone)]
pub struct LedgerStateMachine {
    dir: PathBuf,
    inner: Arc<Mutex<Inner>>,
}

#[derive(Serialize, Deserialize)]
#[serde(bound = "")]
struct SnapshotFile<C: RaftTypeConfig> {
    meta: SnapshotMetaOf<C>,
    state: CanonicalState,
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

        Ok(Self {
            dir,
            inner: Arc::new(Mutex::new(Inner {
                state,
                last_applied_log,
                last_membership,
                current_snapshot,
            })),
        })
    }

    pub async fn state(&self) -> LedgerState {
        self.inner.lock().await.state.clone()
    }

    pub async fn ledger_seq(&self) -> u64 {
        self.inner.lock().await.state.seq()
    }

    /// Cheap scalar counts for the status listener; does not clone the state.
    pub async fn stats(&self) -> crate::state::LedgerStats {
        self.inner.lock().await.state.stats()
    }

    /// Reads one account without cloning the full ledger state.
    pub async fn account_view(&self, user: u64, asset: u32) -> AccountView {
        self.inner.lock().await.state.account_view(user, asset)
    }

    /// Reads one order intent and its outbox states.
    pub async fn order_view(&self, order_id: OrderId) -> Option<OrderView> {
        self.inner.lock().await.state.order_view(order_id)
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

    /// Pending outbox records in dispatch order.
    pub async fn pending_outbox(&self, limit: usize) -> Vec<OutboxRecord> {
        self.inner.lock().await.state.pending_outbox(limit)
    }

    /// Claims pending outbox records for one dispatcher. Lease state lives only
    /// in this process and is intentionally absent from snapshots.
    pub async fn claim_outbox(
        &self,
        worker: u64,
        now_ms: u64,
        lease_ms: u64,
        limit: usize,
        targets: &[TargetId],
    ) -> Vec<OutboxRecord> {
        self.inner
            .lock()
            .await
            .state
            .claim_outbox(worker, now_ms, lease_ms, limit, targets)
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
        let write_state = state.clone();
        let data = tokio::task::spawn_blocking(move || {
            let bytes = encode_snapshot(&write_meta, &write_state)?;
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
            let response = {
                let mut inner = self.inner.lock().await;
                inner.last_applied_log = Some(entry.log_id);

                match &entry.payload {
                    EntryPayload::Blank => LedgerResponse::none(),
                    EntryPayload::Normal(command) => {
                        // Do not run the O(n) structural validation here: the
                        // command-level checks enforce the touched invariants,
                        // and full validation runs on snapshot/startup/tests.
                        inner.state.apply(command)
                    }
                    EntryPayload::Membership(membership) => {
                        inner.last_membership =
                            StoredMembership::new(Some(entry.log_id), membership.clone());
                        LedgerResponse::none()
                    }
                }
            };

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
            let state = decode_snapshot::<LedgerTypeConfig>(&bytes)?;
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
    if version != SNAPSHOT_VERSION {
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

    let payload: SnapshotFile<C> = postcard::from_bytes(body)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok(Some((
        payload.meta,
        LedgerState::from_canonical(payload.state),
        Arc::<[u8]>::from(body.to_vec()),
    )))
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}
