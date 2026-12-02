//! gRPC Raft transport for the ledger.
//!
//! This slice implements unary AppendEntries/Vote/PreVote and leaves snapshot
//! installation for the next slice. Payloads are postcard-encoded openraft
//! types; protobuf is only the gRPC envelope.

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use futures::StreamExt;
use openraft::BasicNode;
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
use openraft::raft::AppendEntriesResponse;
use openraft::raft::AppendResult;
use openraft::raft::SnapshotResponse;
use openraft::raft::VoteRequest;
use openraft::raft::VoteResponse;
use openraft::type_config::alias::SnapshotOf;
use openraft::type_config::alias::VoteOf;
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
    tonic::include_proto!("matchengine.ledger.raft.v1");
}

use pb::AppendRequest;
use pb::AppendResponse;
use pb::SnapshotChunk;
use pb::SnapshotResponse as PbSnapshotResponse;
use pb::VoteCallRequest;
use pb::VoteCallResponse;
use pb::ledger_raft_service_client::LedgerRaftServiceClient;
use pb::ledger_raft_service_server::LedgerRaftService;
use pb::ledger_raft_service_server::LedgerRaftServiceServer;

pub const MAX_MESSAGE_SIZE: usize = 64 * 1024 * 1024;
const SNAPSHOT_CHUNK_SIZE: usize = 256 * 1024;
const MAX_SNAPSHOT_BYTES: usize = 256 * 1024 * 1024;

/// Raft peer network over tonic. One lazy channel per peer is enough for the
/// first transport slice; role-specific channels are a later optimization.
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
}

impl RaftNetworkFactory<LedgerTypeConfig> for LedgerGrpcNetworkFactory {
    type Network = LedgerGrpcNetwork;

    async fn new_client(&mut self, target: u64, node: &BasicNode) -> Self::Network {
        let channel = Endpoint::from_shared(format!("http://{}", node.addr))
            .map(|endpoint| endpoint.tcp_nodelay(true).connect_lazy())
            .map_err(|error| error.to_string());
        LedgerGrpcNetwork {
            local_id: self.local_id,
            target,
            channel,
        }
    }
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

    async fn full_snapshot(
        &mut self,
        vote: VoteOf<LedgerTypeConfig>,
        snapshot: SnapshotOf<LedgerTypeConfig, Self::SnapshotData>,
        cancel: impl std::future::Future<Output = ReplicationClosed> + openraft::OptionalSend + 'static,
        _option: RPCOption,
    ) -> Result<SnapshotResponse<LedgerTypeConfig>, StreamingError<LedgerTypeConfig>> {
        let vote_bytes = postcard::to_allocvec(&vote)
            .map_err(|error| StreamingError::Network(NetworkError::new(&error)))?;
        let meta_bytes = postcard::to_allocvec(&snapshot.meta)
            .map_err(|error| StreamingError::Network(NetworkError::new(&error)))?;
        let data = snapshot.snapshot;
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
                let end = (offset + SNAPSHOT_CHUNK_SIZE).min(data.len());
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
}

impl LedgerRaftGrpcService {
    pub fn new(raft: LedgerRaft) -> Self {
        Self { raft }
    }
}

#[tonic::async_trait]
impl LedgerRaftService for LedgerRaftGrpcService {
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
            if body.len() + chunk.data.len() > MAX_SNAPSHOT_BYTES {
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
        let _ = self.join.await;
    }
}

/// Binds and serves the ledger Raft gRPC transport.
pub async fn spawn_server(raft: LedgerRaft, addr: SocketAddr) -> io::Result<RaftServerHandle> {
    let listener = TcpListener::bind(addr).await?;
    let addr = listener.local_addr()?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let service = LedgerRaftGrpcService::new(raft);

    let join = tokio::spawn(async move {
        Server::builder()
            .add_service(LedgerRaftServiceServer::new(service))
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
