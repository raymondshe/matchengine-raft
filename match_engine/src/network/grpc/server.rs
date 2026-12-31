//! gRPC server side of the Raft transport.
//!
//! The service is deliberately thin: it decodes one envelope, calls the same
//! `Raft` API the HTTP handlers call, and encodes the result. Consensus
//! semantics stay in openraft.

use std::path::Path;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Instant;

use futures::Stream;
use futures::StreamExt;
use openraft::alias::SnapshotMetaOf;
use openraft::alias::SnapshotOf;
use openraft::alias::VoteOf;
use openraft::errors::NetworkError;
use openraft::errors::StreamingError;
use openraft::raft::AppendEntriesRequest;
use openraft::raft::SnapshotResponse;
use openraft::raft::StreamAppendError;
use openraft::raft::StreamAppendResult;
use openraft::raft::TransferLeaderRequest;
use openraft::raft::VoteRequest;
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;
use tonic::Request;
use tonic::Response;
use tonic::Status;
use tonic::Streaming;

use crate::MatchEngineRaft;
use crate::MatchEngineTypeConfig;
use crate::network::MAX_SNAPSHOT_BYTES;
use crate::network::grpc::decode;
use crate::network::grpc::encode;
use crate::network::grpc::metrics::TransportMetrics;
use crate::network::grpc::pb::AppendRequest;
use crate::network::grpc::pb::AppendResponse;
use crate::network::grpc::pb::SnapshotChunk;
use crate::network::grpc::pb::TransferLeaderCall;
use crate::network::grpc::pb::TransferLeaderResponse as PbTransferLeaderResponse;
use crate::network::grpc::pb::VoteCallRequest;
use crate::network::grpc::pb::VoteCallResponse;
use crate::network::grpc::pb::raft_service_server::RaftService;
#[cfg(debug_assertions)]
use crate::network::partition::PartitionControl;
use crate::store::state_machine::STAGING_FILE_PREFIX;
use crate::store::state_machine::SnapshotData;
use crate::store::state_machine::StagedSnapshot;
use matchengine_service::Hop;
use matchengine_service::LatencyMetrics;

pub struct RaftGrpcService {
    raft: MatchEngineRaft,
    /// Directory for snapshot bodies received from the leader.
    snapshot_staging_dir: PathBuf,
    transport: Arc<TransportMetrics>,
    latency: Option<Arc<LatencyMetrics>>,
    /// Largest snapshot body this node accepts from a peer.
    max_snapshot_bytes: usize,
    /// Debug-only synthetic network partition shared with the client factory.
    #[cfg(debug_assertions)]
    partition: Arc<PartitionControl>,
}

impl RaftGrpcService {
    pub fn new(
        raft: MatchEngineRaft,
        snapshot_staging_dir: impl Into<PathBuf>,
        transport: Arc<TransportMetrics>,
    ) -> Self {
        Self {
            raft,
            snapshot_staging_dir: snapshot_staging_dir.into(),
            transport,
            latency: None,
            max_snapshot_bytes: MAX_SNAPSHOT_BYTES,
            #[cfg(debug_assertions)]
            partition: PartitionControl::new(),
        }
    }

    /// Attaches per-hop latency histograms to the Raft transport server.
    pub fn with_latency(mut self, latency: Arc<LatencyMetrics>) -> Self {
        self.latency = Some(latency);
        self
    }

    /// Sets the maximum snapshot body accepted from a peer.
    pub fn with_max_snapshot_bytes(mut self, max_snapshot_bytes: usize) -> Self {
        self.max_snapshot_bytes = max_snapshot_bytes;
        self
    }

    /// Shares the debug-only partition flag with the node's client factory.
    #[cfg(debug_assertions)]
    pub fn with_partition(mut self, partition: Arc<PartitionControl>) -> Self {
        self.partition = partition;
        self
    }

    #[cfg(debug_assertions)]
    fn reject_if_partitioned(&self) -> Result<(), Status> {
        if self.partition.is_isolated() {
            Err(Status::unavailable(PartitionControl::rejected_message()))
        } else {
            Ok(())
        }
    }
}

/// Checks the next received snapshot size against the transport cap.
fn next_snapshot_len(
    received: u64,
    chunk_len: usize,
    max_snapshot_bytes: usize,
) -> Result<u64, Status> {
    let next = received
        .checked_add(chunk_len as u64)
        .ok_or_else(|| Status::resource_exhausted("snapshot size overflow"))?;
    if next > max_snapshot_bytes as u64 {
        return Err(Status::resource_exhausted(format!(
            "snapshot exceeds {max_snapshot_bytes} bytes"
        )));
    }
    Ok(next)
}

static NEXT_STAGING_FILE: AtomicU64 = AtomicU64::new(0);

/// Debug-only gRPC status injection for the Raft append handlers (RAFT-E16).
///
/// `MATCHENGINE_TEST_GRPC_STATUS_CODE=<tonic Code as u8>` makes the unary
/// `AppendEntries` handler return `Status::new(code, "injected")` before
/// touching Raft, and makes `AppendStream` fail each incoming request with
/// that status (checking only the handshake would leave an already-open
/// replication stream healthy). `0` (`OK`) is ignored.
/// The optional `MATCHENGINE_TEST_GRPC_STATUS_TARGET=<substring>` scopes the
/// hook to the server whose **own** HTTP address (looked up from Raft
/// membership) contains the substring; the variable is process-wide, so this
/// is what lets an in-process test fail exactly one peer. With no target the
/// hook applies to every serving node. Both variables default to unset/inert
/// and are compiled out of release builds; production behavior is unchanged.
///
/// Only append handlers are injected: on stable openraft replication and
/// heartbeats both use `AppendStream`, and unary `AppendEntries` is the other
/// path that exercises the same `RPCTypes::AppendEntries` status mapping on the
/// client (`Unavailable` -> `Unreachable`, `DeadlineExceeded` -> `Timeout`,
/// everything else -> `Network`). Vote/PreVote are deliberately left alone so
/// an injected follower cannot disrupt elections.
#[cfg(debug_assertions)]
static INJECTED_STATUS_COUNT: AtomicU64 = AtomicU64::new(0);

#[cfg(debug_assertions)]
fn debug_code_from_u8(code: u8) -> Option<tonic::Code> {
    match code {
        0 => None, // OK is not an error; leave the hook inert.
        1 => Some(tonic::Code::Cancelled),
        2 => Some(tonic::Code::Unknown),
        3 => Some(tonic::Code::InvalidArgument),
        4 => Some(tonic::Code::DeadlineExceeded),
        5 => Some(tonic::Code::NotFound),
        6 => Some(tonic::Code::AlreadyExists),
        7 => Some(tonic::Code::PermissionDenied),
        8 => Some(tonic::Code::ResourceExhausted),
        9 => Some(tonic::Code::FailedPrecondition),
        10 => Some(tonic::Code::Aborted),
        11 => Some(tonic::Code::OutOfRange),
        12 => Some(tonic::Code::Unimplemented),
        13 => Some(tonic::Code::Internal),
        14 => Some(tonic::Code::Unavailable),
        15 => Some(tonic::Code::DataLoss),
        16 => Some(tonic::Code::Unauthenticated),
        _ => None,
    }
}

fn maybe_injected_status(raft: &MatchEngineRaft, handler: &str) -> Option<Status> {
    #[cfg(debug_assertions)]
    {
        use openraft::async_runtime::WatchReceiver as _;

        let code = std::env::var("MATCHENGINE_TEST_GRPC_STATUS_CODE")
            .ok()?
            .parse::<u8>()
            .ok()
            .and_then(debug_code_from_u8)?;

        let target = std::env::var("MATCHENGINE_TEST_GRPC_STATUS_TARGET").ok();
        let metrics = raft.metrics();
        let metrics = metrics.borrow_watched();
        let own_addr = metrics
            .membership_config
            .membership()
            .get_node(&metrics.id)
            .map(|node| node.addr.clone());
        if let Some(target) = &target
            && !target.is_empty()
            && !own_addr
                .as_deref()
                .is_some_and(|addr| addr.contains(target.as_str()))
        {
            return None;
        }

        tracing::debug!(
            node = metrics.id,
            handler,
            ?code,
            ?own_addr,
            ?target,
            "injecting gRPC status for edge-case test"
        );
        INJECTED_STATUS_COUNT.fetch_add(1, Ordering::Relaxed);
        Some(Status::new(code, "injected"))
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = (raft, handler);
        None
    }
}

/// Debug-only count of statuses injected by [`maybe_injected_status`].
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn injected_status_count() -> u64 {
    INJECTED_STATUS_COUNT.load(Ordering::Relaxed)
}

/// At most four snapshot streams may stage at once, bounding disk usage to
/// 4 × MAX_SNAPSHOT_BYTES even if many peers (or an attacker with gRPC access)
/// open streams concurrently.
static SNAPSHOT_STREAM_PERMITS: Semaphore = Semaphore::const_new(4);

/// Streams received snapshot chunks into a staging file.
///
/// The file is created with `create_new` under the state machine's snapshot
/// directory and removed on drop unless [`SnapshotStaging::finish`] hands it to
/// a [`StagedSnapshot`] for installation.
struct SnapshotStaging {
    path: PathBuf,
    file: Option<tokio::fs::File>,
    len: u64,
    hasher: crc32fast::Hasher,
    keep: bool,
}

impl SnapshotStaging {
    async fn create(dir: &Path) -> Result<Self, Status> {
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|e| Status::internal(format!("create snapshot staging directory: {e}")))?;
        let sequence = NEXT_STAGING_FILE.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or_default();
        let path = dir.join(format!(
            "{STAGING_FILE_PREFIX}{}-{sequence}-{nanos}.tmp",
            std::process::id()
        ));
        let file = tokio::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .await
            .map_err(|e| Status::internal(format!("create snapshot staging file: {e}")))?;
        Ok(Self {
            path,
            file: Some(file),
            len: 0,
            hasher: crc32fast::Hasher::new(),
            keep: false,
        })
    }

    async fn push(&mut self, chunk: &[u8], max_snapshot_bytes: usize) -> Result<(), Status> {
        let next = next_snapshot_len(self.len, chunk.len(), max_snapshot_bytes)?;
        let file = self
            .file
            .as_mut()
            .expect("snapshot staging file is open until finish");
        file.write_all(chunk)
            .await
            .map_err(|e| Status::internal(format!("write staged snapshot: {e}")))?;
        self.hasher.update(chunk);
        self.len = next;
        Ok(())
    }

    async fn finish(mut self) -> Result<StagedSnapshot, Status> {
        let mut file = self
            .file
            .take()
            .expect("snapshot staging file is open until finish");
        file.flush()
            .await
            .map_err(|e| Status::internal(format!("flush staged snapshot: {e}")))?;
        drop(file);
        self.keep = true;
        Ok(StagedSnapshot::new(
            self.path.clone(),
            self.len,
            self.hasher.clone().finalize(),
        ))
    }
}

impl Drop for SnapshotStaging {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Test-only pause after a snapshot chunk is received.
///
/// Debug builds only. `MATCHENGINE_TEST_SNAPSHOT_INSTALL_DELAY_MS` slows a
/// learner's install so a test can kill it mid-stream; the marker file lets the
/// test wait until the first chunk has arrived. Release builds compile this out.
#[cfg(debug_assertions)]
async fn maybe_delay_snapshot_install() {
    let Some(millis) = std::env::var("MATCHENGINE_TEST_SNAPSHOT_INSTALL_DELAY_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    else {
        return;
    };
    if let Ok(marker) = std::env::var("MATCHENGINE_TEST_SNAPSHOT_INSTALL_MARKER") {
        let _ = tokio::fs::write(marker, b"installing").await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(millis)).await;
}

#[tonic::async_trait]
impl RaftService for RaftGrpcService {
    type AppendStreamStream =
        Pin<Box<dyn Stream<Item = Result<AppendResponse, Status>> + Send + 'static>>;

    async fn append_entries(
        &self,
        request: Request<AppendRequest>,
    ) -> Result<Response<AppendResponse>, Status> {
        let started = std::time::Instant::now();
        #[cfg(debug_assertions)]
        self.reject_if_partitioned()?;
        if let Some(status) = maybe_injected_status(&self.raft, "append_entries") {
            return Err(status);
        }
        let req: AppendEntriesRequest<MatchEngineTypeConfig> =
            decode(&request.into_inner().payload)
                .map_err(|e| Status::invalid_argument(format!("decode AppendEntries: {e}")))?;

        let result = self
            .raft
            .append_entries(req)
            .await
            .map(|result| result.map_err(StreamAppendError::from));
        let payload = encode(&result)
            .map_err(|e| Status::internal(format!("encode AppendEntries response: {e}")))?;
        if let Some(latency) = &self.latency {
            latency.record(Hop::RaftAppendRpc, started.elapsed());
        }

        Ok(Response::new(AppendResponse { payload }))
    }

    async fn vote(
        &self,
        request: Request<VoteCallRequest>,
    ) -> Result<Response<VoteCallResponse>, Status> {
        #[cfg(debug_assertions)]
        self.reject_if_partitioned()?;
        let req: VoteRequest<MatchEngineTypeConfig> = decode(&request.into_inner().payload)
            .map_err(|e| Status::invalid_argument(format!("decode Vote: {e}")))?;

        let result = self.raft.vote(req).await;
        let payload =
            encode(&result).map_err(|e| Status::internal(format!("encode Vote response: {e}")))?;

        Ok(Response::new(VoteCallResponse { payload }))
    }

    async fn pre_vote(
        &self,
        request: Request<VoteCallRequest>,
    ) -> Result<Response<VoteCallResponse>, Status> {
        #[cfg(debug_assertions)]
        self.reject_if_partitioned()?;
        let req: VoteRequest<MatchEngineTypeConfig> = decode(&request.into_inner().payload)
            .map_err(|e| Status::invalid_argument(format!("decode PreVote: {e}")))?;

        let result = self.raft.pre_vote(req).await;
        let payload = encode(&result)
            .map_err(|e| Status::internal(format!("encode PreVote response: {e}")))?;

        Ok(Response::new(VoteCallResponse { payload }))
    }

    async fn transfer_leader(
        &self,
        request: Request<TransferLeaderCall>,
    ) -> Result<Response<PbTransferLeaderResponse>, Status> {
        #[cfg(debug_assertions)]
        self.reject_if_partitioned()?;
        let req: TransferLeaderRequest<MatchEngineTypeConfig> =
            decode(&request.into_inner().payload)
                .map_err(|e| Status::invalid_argument(format!("decode TransferLeader: {e}")))?;

        let result = self.raft.handle_transfer_leader(req).await;
        let payload = encode(&result)
            .map_err(|e| Status::internal(format!("encode TransferLeader response: {e}")))?;

        Ok(Response::new(PbTransferLeaderResponse { payload }))
    }

    async fn install_snapshot(
        &self,
        request: Request<Streaming<SnapshotChunk>>,
    ) -> Result<Response<crate::network::grpc::pb::SnapshotResponse>, Status> {
        #[cfg(debug_assertions)]
        self.reject_if_partitioned()?;
        let started = Instant::now();
        let mut stream = request.into_inner();
        #[cfg(debug_assertions)]
        let partition = self.partition.clone();

        let _permit = SNAPSHOT_STREAM_PERMITS
            .acquire()
            .await
            .map_err(|_| Status::unavailable("snapshot install overloaded"))?;
        let mut staging = SnapshotStaging::create(&self.snapshot_staging_dir).await?;
        let mut vote: Option<VoteOf<MatchEngineTypeConfig>> = None;
        let mut meta: Option<SnapshotMetaOf<MatchEngineTypeConfig>> = None;
        let mut complete = false;

        while let Some(chunk) = stream.message().await? {
            #[cfg(debug_assertions)]
            if partition.is_isolated() {
                return Err(Status::unavailable(PartitionControl::rejected_message()));
            }
            if !chunk.vote.is_empty() {
                vote =
                    Some(decode(&chunk.vote).map_err(|e| {
                        Status::invalid_argument(format!("decode snapshot vote: {e}"))
                    })?);
            }
            if !chunk.meta.is_empty() {
                meta =
                    Some(decode(&chunk.meta).map_err(|e| {
                        Status::invalid_argument(format!("decode snapshot meta: {e}"))
                    })?);
            }
            if chunk.offset != staging.len {
                return Err(Status::invalid_argument(format!(
                    "snapshot chunk offset {}, expected {}",
                    chunk.offset, staging.len
                )));
            }

            if !chunk.data.is_empty()
                && let Err(status) = staging.push(&chunk.data, self.max_snapshot_bytes).await
            {
                self.transport.record_snapshot_received(
                    started.elapsed(),
                    usize::try_from(staging.len).unwrap_or(usize::MAX),
                    false,
                );
                return Err(status);
            }

            #[cfg(debug_assertions)]
            maybe_delay_snapshot_install().await;

            if chunk.done {
                complete = true;
                break;
            }
        }

        if !complete {
            return Err(Status::cancelled(
                "snapshot stream ended before the terminal chunk; snapshot discarded",
            ));
        }

        let (vote, meta) = match (vote, meta) {
            (Some(vote), Some(meta)) => (vote, meta),
            _ => {
                return Err(Status::invalid_argument(
                    "snapshot stream is missing the first chunk's vote or meta",
                ));
            }
        };

        let staged = staging.finish().await?;
        let snapshot_bytes = staged.len() as usize;
        let snapshot = SnapshotOf::<MatchEngineTypeConfig, SnapshotData> {
            meta,
            snapshot: SnapshotData::Staged(Arc::new(staged)),
        };

        let result: Result<
            SnapshotResponse<MatchEngineTypeConfig>,
            StreamingError<MatchEngineTypeConfig>,
        > = match self.raft.install_full_snapshot(vote, snapshot).await {
            Ok(resp) => Ok(resp),
            Err(e) => Err(StreamingError::Network(NetworkError::new(&e))),
        };
        self.transport
            .record_snapshot_received(started.elapsed(), snapshot_bytes, result.is_ok());

        let payload = encode(&result)
            .map_err(|e| Status::internal(format!("encode snapshot response: {e}")))?;

        Ok(Response::new(crate::network::grpc::pb::SnapshotResponse {
            payload,
        }))
    }

    /// One response per request, in order. `Raft::stream_append` pipelines
    /// requests into the core, so the follower flushes logs without waiting for
    /// a round trip per append.
    async fn append_stream(
        &self,
        request: Request<Streaming<AppendRequest>>,
    ) -> Result<Response<Self::AppendStreamStream>, Status> {
        #[cfg(debug_assertions)]
        self.reject_if_partitioned()?;
        // Check the hook on every request of an *already open* stream: rejecting
        // only the handshake leaves an existing replication stream healthy, so
        // the leader would keep replicating through it and the status mapping
        // would never be exercised.
        tracing::debug!("gRPC AppendEntries stream opened");

        let raft = self.raft.clone();
        let hook_raft = self.raft.clone();
        #[cfg(debug_assertions)]
        let partition = self.partition.clone();
        let mut inbound = request.into_inner();
        // Run the request decoder and response pump inside the response stream
        // tonic already drives. Spawning a task plus an mpsc channel for every
        // heartbeat stream added allocation and wakeup overhead to every replica.
        let out = async_stream::stream! {
            let stream_error: Arc<Mutex<Option<Status>>> = Arc::new(Mutex::new(None));
            let error_slot = stream_error.clone();

            let requests = async_stream::stream! {
                loop {
                    match inbound.message().await {
                        Ok(Some(msg)) => match decode::<AppendEntriesRequest<MatchEngineTypeConfig>>(&msg.payload) {
                            Ok(req) => {
                                #[cfg(debug_assertions)]
                                if partition.is_isolated() {
                                    *error_slot.lock().unwrap() = Some(Status::unavailable(
                                        PartitionControl::rejected_message(),
                                    ));
                                    break;
                                }
                                if let Some(status) = maybe_injected_status(&hook_raft, "append_stream") {
                                    *error_slot.lock().unwrap() = Some(status);
                                    break;
                                }
                                yield req
                            }
                            Err(e) => {
                                *error_slot.lock().unwrap() =
                                    Some(Status::invalid_argument(format!("decode streamed AppendEntries: {e}")));
                                break;
                            }
                        },
                        Ok(None) => break,
                        Err(e) => {
                            *error_slot.lock().unwrap() =
                                Some(Status::invalid_argument(format!("read AppendEntries stream: {e}")));
                            break;
                        }
                    }
                }
            };

            let mut results = Box::pin(raft.stream_append(requests));

            while let Some(item) = results.next().await {
                let out: Result<AppendResponse, Status> = match item {
                    Ok(result) => {
                        let wire: StreamAppendResult<MatchEngineTypeConfig> =
                            result.map_err(StreamAppendError::from);
                        match encode(&wire) {
                            Ok(payload) => Ok(AppendResponse { payload }),
                            Err(e) => Err(Status::internal(format!(
                                "encode streamed AppendEntries response: {e}"
                            ))),
                        }
                    }
                    Err(fatal) => Err(Status::internal(format!(
                        "raft stream append failed: {fatal}"
                    ))),
                };
                let fatal = out.is_err();
                yield out;
                if fatal {
                    return;
                }
            }

            let error = { stream_error.lock().unwrap().take() };
            if let Some(status) = error {
                yield Err(status);
            }
        };

        Ok(Response::new(Box::pin(out)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_size_is_capped_before_writing() {
        assert_eq!(4, next_snapshot_len(0, 4, MAX_SNAPSHOT_BYTES).unwrap());
        assert_eq!(
            MAX_SNAPSHOT_BYTES as u64,
            next_snapshot_len(MAX_SNAPSHOT_BYTES as u64 - 1, 1, MAX_SNAPSHOT_BYTES).unwrap()
        );
        assert!(next_snapshot_len(MAX_SNAPSHOT_BYTES as u64, 1, MAX_SNAPSHOT_BYTES).is_err());
        assert!(next_snapshot_len(u64::MAX, 1, MAX_SNAPSHOT_BYTES).is_err());
        assert_eq!(4, next_snapshot_len(0, 4, 4).unwrap());
        assert!(next_snapshot_len(4, 1, 4).is_err());
    }

    #[tokio::test]
    async fn snapshot_chunks_are_streamed_to_a_verified_staging_file() {
        let dir = std::env::temp_dir().join(format!(
            "matchengine-snapshot-staging-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let mut staging = SnapshotStaging::create(&dir).await.unwrap();
        staging.push(b"hello ", MAX_SNAPSHOT_BYTES).await.unwrap();
        staging.push(b"world", MAX_SNAPSHOT_BYTES).await.unwrap();
        let staged = staging.finish().await.unwrap();

        assert_eq!(11, staged.len());
        assert_eq!(b"hello world".as_slice(), staged.read_verified().unwrap());
        assert_eq!(
            crc32fast::hash(b"hello world"),
            staged.crc32(),
            "the staged body carries its checksum"
        );

        let path = staged.path().to_path_buf();
        drop(staged);
        assert!(!path.exists(), "the staging file is removed on drop");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_partial_receive_removes_its_staging_file() {
        let dir = std::env::temp_dir().join(format!(
            "matchengine-snapshot-staging-partial-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let path = {
            let mut staging = SnapshotStaging::create(&dir).await.unwrap();
            staging.push(b"partial", MAX_SNAPSHOT_BYTES).await.unwrap();
            let path = staging.path.clone();
            drop(staging);
            path
        };
        assert!(!path.exists(), "an incomplete receive leaves no file");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
