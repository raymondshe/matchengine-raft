//! gRPC Raft transport for the ledger.
//!
//! This slice implements unary AppendEntries/Vote/PreVote and leaves snapshot
//! installation for the next slice. Payloads are postcard-encoded openraft
//! types; protobuf is only the gRPC envelope.

use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures::Stream;
use futures::StreamExt;
use openraft::BasicNode;
use openraft::OptionalSend;
use openraft::base::BoxFuture;
use openraft::base::BoxStream;
use openraft::error::NetworkError;
use openraft::error::RPCError;
use openraft::error::RaftError;
use openraft::error::ReplicationClosed;
use openraft::error::StreamingError;
use openraft::error::Timeout;
use openraft::error::Unreachable;
use openraft::network::RPCOption;
use openraft::network::RaftNetworkFactory;
use openraft::network::RaftNetworkV2;
use openraft::raft::AppendEntriesRequest;
use openraft::raft::AppendError;
use openraft::raft::AppendResult;
use openraft::raft::SnapshotResponse;
use openraft::raft::StreamAppendError;
use openraft::raft::StreamAppendResult;
use openraft::raft::TransferLeaderRequest;
use openraft::raft::TransferLeaderResponse;
use openraft::raft::VoteRequest;
use openraft::raft::VoteResponse;
use openraft::type_config::alias::SnapshotOf;
use openraft::type_config::alias::VoteOf;
use openraft_legacy::network_v1::AppendEntriesResponse;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::Request;
use tonic::Response;
use tonic::Status;
use tonic::Streaming;
use tonic::transport::Channel;
use tonic::transport::Endpoint;
use tonic::transport::Server;

use crate::LedgerRaft;
use crate::LedgerTypeConfig;
use crate::network::NoopNetworkFactory;

pub mod pb {
    tonic::include_proto!("matchengine.options.raft.v1");
}

use pb::AppendRequest;
use pb::AppendResponse;
use pb::SnapshotChunk;
use pb::SnapshotResponse as PbSnapshotResponse;
use pb::TransferLeaderCall;
use pb::TransferLeaderResponse as PbTransferLeaderResponse;
use pb::VoteCallRequest;
use pb::VoteCallResponse;
use pb::ledger_raft_service_client::LedgerRaftServiceClient;
use pb::ledger_raft_service_server::LedgerRaftService;
use pb::ledger_raft_service_server::LedgerRaftServiceServer;

pub const MAX_MESSAGE_SIZE: usize = 64 * 1024 * 1024;
const SNAPSHOT_CHUNK_SIZE: usize = 256 * 1024;
const SNAPSHOT_CHUNK_SIZE_MAX: usize = 8 * 1024 * 1024;
/// Default cap on one received snapshot body. The option ledger can raise this
/// with `--max-snapshot-bytes` for a 1M-position cell.
pub const MAX_SNAPSHOT_BYTES: usize = 256 * 1024 * 1024;
const STREAM_APPEND_CHANNEL_SIZE: usize = 64;
const HTTP2_STREAM_WINDOW: u32 = 1024 * 1024;
const HTTP2_CONNECTION_WINDOW: u32 = 4 * 1024 * 1024;
const HTTP2_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);
const HTTP2_KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(3);

/// The three Raft connections OpenRaft asks the factory for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LedgerChannelRole {
    Replication,
    Heartbeat,
    Snapshot,
}

#[derive(Debug, Clone, Copy)]
struct ChannelProfile {
    connect_timeout: Duration,
    stream_window: u32,
    connection_window: u32,
    keepalive_interval: Duration,
    keepalive_timeout: Duration,
}

const REPLICATION_PROFILE: ChannelProfile = ChannelProfile {
    connect_timeout: Duration::from_secs(2),
    stream_window: HTTP2_STREAM_WINDOW,
    connection_window: HTTP2_CONNECTION_WINDOW,
    keepalive_interval: HTTP2_KEEPALIVE_INTERVAL,
    keepalive_timeout: HTTP2_KEEPALIVE_TIMEOUT,
};

const HEARTBEAT_PROFILE: ChannelProfile = ChannelProfile {
    connect_timeout: Duration::from_secs(2),
    stream_window: 256 * 1024,
    connection_window: 1024 * 1024,
    keepalive_interval: HTTP2_KEEPALIVE_INTERVAL,
    keepalive_timeout: HTTP2_KEEPALIVE_TIMEOUT,
};

const SNAPSHOT_PROFILE: ChannelProfile = ChannelProfile {
    connect_timeout: Duration::from_secs(5),
    stream_window: HTTP2_STREAM_WINDOW,
    connection_window: HTTP2_CONNECTION_WINDOW,
    keepalive_interval: Duration::from_secs(10),
    keepalive_timeout: Duration::from_secs(5),
};

impl LedgerChannelRole {
    fn profile(self) -> ChannelProfile {
        match self {
            Self::Replication => REPLICATION_PROFILE,
            Self::Heartbeat => HEARTBEAT_PROFILE,
            Self::Snapshot => SNAPSHOT_PROFILE,
        }
    }
}

/// Raft peer network over tonic. Each peer gets one lazy channel per role so a
/// snapshot cannot head-of-line-block replication or a heartbeat.
pub struct LedgerGrpcNetwork {
    local_id: u64,
    target: u64,
    channel: Result<Channel, String>,
}

pub struct LedgerGrpcNetworkFactory {
    local_id: u64,
}

impl LedgerGrpcNetworkFactory {
    pub fn new(local_id: u64) -> Self {
        Self { local_id }
    }

    fn new_with_role(
        &self,
        target: u64,
        node: &BasicNode,
        role: LedgerChannelRole,
    ) -> LedgerGrpcNetwork {
        let channel = make_channel(&node.addr, role.profile());
        LedgerGrpcNetwork {
            local_id: self.local_id,
            target,
            channel,
        }
    }
}

impl RaftNetworkFactory<LedgerTypeConfig> for LedgerGrpcNetworkFactory {
    type Network = LedgerGrpcNetwork;

    async fn new_client(&mut self, target: u64, node: &BasicNode) -> Self::Network {
        self.new_with_role(target, node, LedgerChannelRole::Replication)
    }

    async fn new_heartbeat_client(&mut self, target: u64, node: &BasicNode) -> Self::Network {
        self.new_with_role(target, node, LedgerChannelRole::Heartbeat)
    }

    async fn new_snapshot_client(&mut self, target: u64, node: &BasicNode) -> Self::Network {
        self.new_with_role(target, node, LedgerChannelRole::Snapshot)
    }
}

fn make_channel(addr: &str, profile: ChannelProfile) -> Result<Channel, String> {
    let endpoint = Endpoint::from_shared(format!("http://{addr}"))
        .map_err(|error| format!("invalid ledger Raft endpoint for `{addr}`: {error}"))?
        .connect_timeout(profile.connect_timeout)
        .tcp_nodelay(true)
        .initial_stream_window_size(profile.stream_window)
        .initial_connection_window_size(profile.connection_window)
        .http2_keep_alive_interval(profile.keepalive_interval)
        .keep_alive_timeout(profile.keepalive_timeout)
        .keep_alive_while_idle(true);
    Ok(endpoint.connect_lazy())
}

impl LedgerGrpcNetwork {
    fn client(&self) -> Result<LedgerRaftServiceClient<Channel>, RPCError<LedgerTypeConfig>> {
        let channel = self
            .channel
            .clone()
            .map_err(|error| RPCError::Unreachable(Unreachable::from_string(error)))?;
        Ok(LedgerRaftServiceClient::new(channel)
            .max_decoding_message_size(MAX_MESSAGE_SIZE)
            .max_encoding_message_size(MAX_MESSAGE_SIZE))
    }

    async fn unary<T, F>(
        &self,
        action: openraft::network::RPCTypes,
        ttl: Duration,
        future: F,
    ) -> Result<T, RPCError<LedgerTypeConfig>>
    where
        F: std::future::Future<Output = Result<tonic::Response<T>, Status>>,
    {
        match tokio::time::timeout(ttl, future).await {
            Err(_) => Err(RPCError::Timeout(Timeout {
                action,
                id: self.local_id,
                target: self.target,
                timeout: ttl,
            })),
            Ok(Err(status)) => Err(map_status(status, action, ttl, self.local_id, self.target)),
            Ok(Ok(response)) => Ok(response.into_inner()),
        }
    }
}

impl RaftNetworkV2<LedgerTypeConfig> for LedgerGrpcNetwork {
    type SnapshotData = std::sync::Arc<[u8]>;

    async fn append_entries(
        &mut self,
        rpc: AppendEntriesRequest<LedgerTypeConfig>,
        option: RPCOption,
    ) -> Result<AppendResult<LedgerTypeConfig>, RPCError<LedgerTypeConfig>> {
        let prev_log_id = rpc.prev_log_id;
        let last_log_id = rpc.entries.last().map(|entry| entry.log_id).or(prev_log_id);
        let payload = postcard::to_allocvec(&rpc)
            .map_err(|error| RPCError::Network(NetworkError::new(&error)))?;
        let mut client = self.client()?;
        let response = self
            .unary(
                openraft::network::RPCTypes::AppendEntries,
                option.soft_ttl(),
                client.append_entries(AppendRequest { payload }),
            )
            .await?;
        let result: Result<AppendEntriesResponse<LedgerTypeConfig>, RaftError<LedgerTypeConfig>> =
            postcard::from_bytes(&response.payload)
                .map_err(|error| RPCError::Network(NetworkError::new(&error)))?;
        result
            .map(|response| response.into_append_result(prev_log_id, last_log_id))
            .map_err(|error| RPCError::Network(NetworkError::new(&error)))
    }

    /// Pipelined AppendEntries over one bidirectional gRPC stream.
    ///
    /// Requests are fed independently from responses, so the follower can
    /// process request N while request N+1 is in flight. The in-flight counter
    /// keeps an idle heartbeat from timing out while waiting for the next
    /// request to be produced.
    fn stream_append<'s, S>(
        &'s mut self,
        input: S,
        option: RPCOption,
    ) -> BoxFuture<
        's,
        Result<
            BoxStream<'s, Result<AppendResult<LedgerTypeConfig>, RPCError<LedgerTypeConfig>>>,
            RPCError<LedgerTypeConfig>,
        >,
    >
    where
        S: Stream<Item = AppendEntriesRequest<LedgerTypeConfig>> + OptionalSend + Unpin + 'static,
    {
        Box::pin(async move {
            let mut client = self.client()?;
            let ttl = option.soft_ttl();
            let local_id = self.local_id;
            let target = self.target;
            let (tx, rx) = mpsc::channel::<AppendRequest>(STREAM_APPEND_CHANNEL_SIZE);
            let inflight = std::sync::Arc::new(AtomicUsize::new(0));
            let inflight_feed = inflight.clone();

            tokio::spawn(async move {
                let mut input = input;
                while let Some(req) = input.next().await {
                    match postcard::to_allocvec(&req) {
                        Ok(payload) => {
                            inflight_feed.fetch_add(1, Ordering::SeqCst);
                            if tx.send(AppendRequest { payload }).await.is_err() {
                                inflight_feed.fetch_sub(1, Ordering::SeqCst);
                                break;
                            }
                        }
                        Err(error) => {
                            tracing::error!(%error, "failed to encode streamed ledger AppendEntries");
                            break;
                        }
                    }
                }
            });

            let response = tokio::time::timeout(ttl, client.append_stream(ReceiverStream::new(rx)))
                .await
                .map_err(|_| {
                    RPCError::Timeout(Timeout {
                        action: openraft::network::RPCTypes::AppendEntries,
                        id: local_id,
                        target,
                        timeout: ttl,
                    })
                })?
                .map_err(|status| {
                    map_status(
                        status,
                        openraft::network::RPCTypes::AppendEntries,
                        ttl,
                        local_id,
                        target,
                    )
                })?;

            let mut stream = response.into_inner();
            let out = async_stream::stream! {
                loop {
                    let next = if inflight.load(Ordering::SeqCst) > 0 {
                        match tokio::time::timeout(ttl, stream.next()).await {
                            Ok(next) => next,
                            Err(_) => {
                                yield Err(RPCError::Timeout(Timeout {
                                    action: openraft::network::RPCTypes::AppendEntries,
                                    id: local_id,
                                    target,
                                    timeout: ttl,
                                }));
                                break;
                            }
                        }
                    } else {
                        stream.next().await
                    };

                    match next {
                        None => break,
                        Some(Err(status)) => {
                            yield Err(map_status(
                                status,
                                openraft::network::RPCTypes::AppendEntries,
                                ttl,
                                local_id,
                                target,
                            ));
                            break;
                        }
                        Some(Ok(msg)) => {
                            decrement_inflight(&inflight);
                            let result: Result<
                                StreamAppendResult<LedgerTypeConfig>,
                                RPCError<LedgerTypeConfig>,
                            > = postcard::from_bytes(&msg.payload)
                                .map_err(|error| RPCError::Network(NetworkError::new(&error)));
                            match result {
                                Ok(result) => yield Ok(result.map_err(AppendError::from)),
                                Err(error) => {
                                    yield Err(error);
                                    break;
                                }
                            }
                        }
                    }
                }
            };
            let out: BoxStream<
                's,
                Result<AppendResult<LedgerTypeConfig>, RPCError<LedgerTypeConfig>>,
            > = Box::pin(out);
            Ok(out)
        })
    }

    async fn vote(
        &mut self,
        rpc: VoteRequest<LedgerTypeConfig>,
        option: RPCOption,
    ) -> Result<VoteResponse<LedgerTypeConfig>, RPCError<LedgerTypeConfig>> {
        let payload = postcard::to_allocvec(&rpc)
            .map_err(|error| RPCError::Network(NetworkError::new(&error)))?;
        let mut client = self.client()?;
        let response = self
            .unary(
                openraft::network::RPCTypes::Vote,
                option.soft_ttl(),
                client.vote(VoteCallRequest { payload }),
            )
            .await?;
        let result: Result<VoteResponse<LedgerTypeConfig>, RaftError<LedgerTypeConfig>> =
            postcard::from_bytes(&response.payload)
                .map_err(|error| RPCError::Network(NetworkError::new(&error)))?;
        result.map_err(|error| RPCError::Network(NetworkError::new(&error)))
    }

    async fn pre_vote(
        &mut self,
        rpc: VoteRequest<LedgerTypeConfig>,
        option: RPCOption,
    ) -> Result<VoteResponse<LedgerTypeConfig>, RPCError<LedgerTypeConfig>> {
        let payload = postcard::to_allocvec(&rpc)
            .map_err(|error| RPCError::Network(NetworkError::new(&error)))?;
        let mut client = self.client()?;
        let response = self
            .unary(
                openraft::network::RPCTypes::Vote,
                option.soft_ttl(),
                client.pre_vote(VoteCallRequest { payload }),
            )
            .await?;
        let result: Result<VoteResponse<LedgerTypeConfig>, RaftError<LedgerTypeConfig>> =
            postcard::from_bytes(&response.payload)
                .map_err(|error| RPCError::Network(NetworkError::new(&error)))?;
        result.map_err(|error| RPCError::Network(NetworkError::new(&error)))
    }

    async fn transfer_leader(
        &mut self,
        req: TransferLeaderRequest<LedgerTypeConfig>,
        option: RPCOption,
    ) -> Result<TransferLeaderResponse<LedgerTypeConfig>, RPCError<LedgerTypeConfig>> {
        let payload = postcard::to_allocvec(&req)
            .map_err(|error| RPCError::Network(NetworkError::new(&error)))?;
        let mut client = self.client()?;
        let response = self
            .unary(
                openraft::network::RPCTypes::TransferLeader,
                option.soft_ttl(),
                client.transfer_leader(TransferLeaderCall { payload }),
            )
            .await?;
        let result: Result<
            TransferLeaderResponse<LedgerTypeConfig>,
            openraft::error::Fatal<LedgerTypeConfig>,
        > = postcard::from_bytes(&response.payload)
            .map_err(|error| RPCError::Network(NetworkError::new(&error)))?;
        result.map_err(|error| RPCError::Network(NetworkError::new(&error)))
    }

    async fn full_snapshot(
        &mut self,
        vote: VoteOf<LedgerTypeConfig>,
        snapshot: SnapshotOf<LedgerTypeConfig, Self::SnapshotData>,
        cancel: impl std::future::Future<Output = ReplicationClosed> + openraft::OptionalSend + 'static,
        option: RPCOption,
    ) -> Result<SnapshotResponse<LedgerTypeConfig>, StreamingError<LedgerTypeConfig>> {
        let vote_bytes = postcard::to_allocvec(&vote)
            .map_err(|error| StreamingError::Network(NetworkError::new(&error)))?;
        let meta_bytes = postcard::to_allocvec(&snapshot.meta)
            .map_err(|error| StreamingError::Network(NetworkError::new(&error)))?;
        let data = snapshot.snapshot;
        let chunk_size = option
            .snapshot_chunk_size()
            .filter(|size| *size > 0)
            .unwrap_or(SNAPSHOT_CHUNK_SIZE)
            .min(SNAPSHOT_CHUNK_SIZE_MAX);
        let (tx, rx) = mpsc::channel(4);

        tokio::spawn(async move {
            let mut cancel = std::pin::pin!(cancel);
            let mut offset = 0usize;
            let mut first = true;
            if data.is_empty() {
                let _ = tx
                    .send(SnapshotChunk {
                        vote: vote_bytes,
                        meta: meta_bytes,
                        data: Vec::new(),
                        offset: 0,
                        done: true,
                    })
                    .await;
                return;
            }
            while offset < data.len() {
                let end = (offset + chunk_size).min(data.len());
                let chunk = SnapshotChunk {
                    vote: if first {
                        vote_bytes.clone()
                    } else {
                        Vec::new()
                    },
                    meta: if first {
                        meta_bytes.clone()
                    } else {
                        Vec::new()
                    },
                    data: data[offset..end].to_vec(),
                    offset: offset as u64,
                    done: end == data.len(),
                };
                first = false;
                tokio::select! {
                    result = tx.send(chunk) => {
                        if result.is_err() {
                            return;
                        }
                    }
                    reason = &mut cancel => {
                        let _ = reason;
                        return;
                    }
                }
                offset = end;
            }
        });

        let mut client = self.client()?;
        let response = self
            .unary(
                openraft::network::RPCTypes::InstallSnapshot,
                Duration::from_secs(30),
                client.install_snapshot(ReceiverStream::new(rx)),
            )
            .await
            .map_err(StreamingError::from)?;
        let result: Result<SnapshotResponse<LedgerTypeConfig>, RaftError<LedgerTypeConfig>> =
            postcard::from_bytes(&response.payload)
                .map_err(|error| StreamingError::Network(NetworkError::new(&error)))?;
        result.map_err(|error| StreamingError::Network(NetworkError::new(&error)))
    }
}

/// Decrements the in-flight append count without the deprecated
/// `fetch_update` on newer toolchains.
fn decrement_inflight(inflight: &AtomicUsize) {
    let mut current = inflight.load(Ordering::SeqCst);
    while let Some(next) = current.checked_sub(1) {
        match inflight.compare_exchange(current, next, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return,
            Err(actual) => current = actual,
        }
    }
}

fn map_status(
    status: Status,
    action: openraft::network::RPCTypes,
    ttl: Duration,
    id: u64,
    target: u64,
) -> RPCError<LedgerTypeConfig> {
    match status.code() {
        tonic::Code::Unavailable => RPCError::Unreachable(Unreachable::new(&status)),
        tonic::Code::DeadlineExceeded => RPCError::Timeout(Timeout {
            action,
            id,
            target,
            timeout: ttl,
        }),
        _ => RPCError::Network(NetworkError::new(&status)),
    }
}

pub struct LedgerRaftGrpcService {
    raft: LedgerRaft,
    max_snapshot_bytes: usize,
}

impl LedgerRaftGrpcService {
    pub fn new(raft: LedgerRaft, max_snapshot_bytes: usize) -> Self {
        Self {
            raft,
            max_snapshot_bytes,
        }
    }
}

#[tonic::async_trait]
impl LedgerRaftService for LedgerRaftGrpcService {
    type AppendStreamStream =
        Pin<Box<dyn Stream<Item = Result<AppendResponse, Status>> + Send + 'static>>;

    async fn append_entries(
        &self,
        request: Request<AppendRequest>,
    ) -> Result<Response<AppendResponse>, Status> {
        let rpc: AppendEntriesRequest<LedgerTypeConfig> =
            postcard::from_bytes(&request.into_inner().payload)
                .map_err(|error| Status::invalid_argument(error.to_string()))?;
        let result = self
            .raft
            .append_entries(rpc)
            .await
            .map(AppendEntriesResponse::from);
        let payload =
            postcard::to_allocvec(&result).map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(AppendResponse { payload }))
    }

    async fn append_stream(
        &self,
        request: Request<Streaming<AppendRequest>>,
    ) -> Result<Response<Self::AppendStreamStream>, Status> {
        let raft = self.raft.clone();
        let mut inbound = request.into_inner();
        let (tx, rx) = mpsc::channel(STREAM_APPEND_CHANNEL_SIZE);

        tokio::spawn(async move {
            let requests = async_stream::stream! {
                loop {
                    match inbound.message().await {
                        Ok(Some(msg)) => {
                            match postcard::from_bytes::<AppendEntriesRequest<LedgerTypeConfig>>(
                                &msg.payload,
                            ) {
                                Ok(request) => {
                                    yield request
                                }
                                Err(error) => {
                                    tracing::warn!(%error, "failed to decode streamed ledger AppendEntries");
                                    break;
                                }
                            }
                        }
                        Ok(None) => break,
                        Err(error) => {
                            tracing::warn!(%error, "failed to read ledger AppendEntries stream");
                            break;
                        }
                    }
                }
            };
            let mut results = Box::pin(raft.stream_append(requests));
            while let Some(item) = results.next().await {
                let out = match item {
                    Ok(result) => {
                        let wire: StreamAppendResult<LedgerTypeConfig> =
                            result.map_err(StreamAppendError::from);
                        match postcard::to_allocvec(&wire) {
                            Ok(payload) => Ok(AppendResponse { payload }),
                            Err(error) => Err(Status::internal(format!(
                                "encode streamed ledger AppendEntries response: {error}"
                            ))),
                        }
                    }
                    Err(fatal) => Err(Status::internal(format!(
                        "ledger stream append failed: {fatal}"
                    ))),
                };
                let fatal = out.is_err();
                if tx.send(out).await.is_err() || fatal {
                    return;
                }
            }
        });

        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }

    async fn transfer_leader(
        &self,
        request: Request<TransferLeaderCall>,
    ) -> Result<Response<PbTransferLeaderResponse>, Status> {
        let rpc: TransferLeaderRequest<LedgerTypeConfig> =
            postcard::from_bytes(&request.into_inner().payload)
                .map_err(|error| Status::invalid_argument(error.to_string()))?;
        let result = self.raft.handle_transfer_leader(rpc).await;
        let payload =
            postcard::to_allocvec(&result).map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(PbTransferLeaderResponse { payload }))
    }

    async fn vote(
        &self,
        request: Request<VoteCallRequest>,
    ) -> Result<Response<VoteCallResponse>, Status> {
        let rpc: VoteRequest<LedgerTypeConfig> =
            postcard::from_bytes(&request.into_inner().payload)
                .map_err(|error| Status::invalid_argument(error.to_string()))?;
        let result = self.raft.vote(rpc).await;
        let payload =
            postcard::to_allocvec(&result).map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(VoteCallResponse { payload }))
    }

    async fn pre_vote(
        &self,
        request: Request<VoteCallRequest>,
    ) -> Result<Response<VoteCallResponse>, Status> {
        let rpc: VoteRequest<LedgerTypeConfig> =
            postcard::from_bytes(&request.into_inner().payload)
                .map_err(|error| Status::invalid_argument(error.to_string()))?;
        let result = self.raft.pre_vote(rpc).await;
        let payload =
            postcard::to_allocvec(&result).map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(VoteCallResponse { payload }))
    }

    async fn install_snapshot(
        &self,
        request: Request<Streaming<SnapshotChunk>>,
    ) -> Result<Response<PbSnapshotResponse>, Status> {
        let mut stream = request.into_inner();
        let mut vote_bytes: Option<Vec<u8>> = None;
        let mut meta_bytes: Option<Vec<u8>> = None;
        let mut body = Vec::new();
        let mut done = false;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|error| Status::internal(error.to_string()))?;
            if chunk.offset as usize != body.len() {
                return Err(Status::invalid_argument("snapshot offset mismatch"));
            }
            if body.len() + chunk.data.len() > self.max_snapshot_bytes {
                return Err(Status::resource_exhausted("snapshot exceeds limit"));
            }
            if vote_bytes.is_none() && !chunk.vote.is_empty() {
                vote_bytes = Some(chunk.vote);
            }
            if meta_bytes.is_none() && !chunk.meta.is_empty() {
                meta_bytes = Some(chunk.meta);
            }
            body.extend_from_slice(&chunk.data);
            if chunk.done {
                done = true;
                break;
            }
        }
        if !done {
            return Err(Status::invalid_argument(
                "snapshot stream ended before the terminal chunk",
            ));
        }
        let vote: VoteOf<LedgerTypeConfig> = postcard::from_bytes(
            vote_bytes
                .as_deref()
                .ok_or_else(|| Status::invalid_argument("snapshot missing vote"))?,
        )
        .map_err(|error| Status::invalid_argument(error.to_string()))?;
        let meta: openraft::alias::SnapshotMetaOf<LedgerTypeConfig> = postcard::from_bytes(
            meta_bytes
                .as_deref()
                .ok_or_else(|| Status::invalid_argument("snapshot missing meta"))?,
        )
        .map_err(|error| Status::invalid_argument(error.to_string()))?;
        let snapshot = SnapshotOf::<LedgerTypeConfig, _> {
            meta,
            snapshot: std::sync::Arc::<[u8]>::from(body),
        };
        let result: Result<SnapshotResponse<LedgerTypeConfig>, RaftError<LedgerTypeConfig>> = self
            .raft
            .install_full_snapshot(vote, snapshot)
            .await
            .map_err(RaftError::Fatal);
        let payload =
            postcard::to_allocvec(&result).map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(PbSnapshotResponse { payload }))
    }
}

pub struct RaftServerHandle {
    pub addr: SocketAddr,
    shutdown: oneshot::Sender<()>,
    join: JoinHandle<io::Result<()>>,
}

impl RaftServerHandle {
    pub async fn shutdown(self) {
        let _ = self.shutdown.send(());
        let mut join = self.join;
        // A long-lived AppendStream keeps the HTTP/2 connection active after the
        // listener stops accepting. Drain for a bounded interval, then abort so
        // a deposed peer cannot hold the process in shutdown.
        if tokio::time::timeout(Duration::from_secs(5), &mut join)
            .await
            .is_err()
        {
            tracing::warn!("ledger Raft gRPC server did not drain; aborting");
            join.abort();
        }
    }
}

/// Binds and serves the ledger Raft gRPC transport.
pub async fn spawn_server(raft: LedgerRaft, addr: SocketAddr) -> io::Result<RaftServerHandle> {
    spawn_server_with_snapshot_limit(raft, addr, MAX_SNAPSHOT_BYTES).await
}

/// Serves the Raft transport with an explicit received-snapshot cap.
pub async fn spawn_server_with_snapshot_limit(
    raft: LedgerRaft,
    addr: SocketAddr,
    max_snapshot_bytes: usize,
) -> io::Result<RaftServerHandle> {
    let listener = TcpListener::bind(addr).await?;
    let addr = listener.local_addr()?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let service = LedgerRaftGrpcService::new(raft, max_snapshot_bytes.max(1));

    let join = tokio::spawn(async move {
        Server::builder()
            .initial_stream_window_size(Some(HTTP2_STREAM_WINDOW))
            .initial_connection_window_size(Some(HTTP2_CONNECTION_WINDOW))
            .http2_keepalive_interval(Some(HTTP2_KEEPALIVE_INTERVAL))
            .http2_keepalive_timeout(Some(HTTP2_KEEPALIVE_TIMEOUT))
            .add_service(
                LedgerRaftServiceServer::new(service)
                    .max_decoding_message_size(MAX_MESSAGE_SIZE)
                    .max_encoding_message_size(MAX_MESSAGE_SIZE),
            )
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = shutdown_rx.await;
            })
            .await
            .map_err(|error| io::Error::other(error.to_string()))
    });

    Ok(RaftServerHandle {
        addr,
        shutdown: shutdown_tx,
        join,
    })
}

/// Re-export for tests that only need a no-op network.
pub fn noop_factory() -> NoopNetworkFactory {
    NoopNetworkFactory
}
