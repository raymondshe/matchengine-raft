//! Product-generic Raft gRPC transport shared by the spot, perpetual and
//! options ledgers.
//!
//! The protobuf envelopes are identical across products; only the proto
//! package name differs, so each product keeps its own package path
//! (`matchengine.ledger.raft.v1`, `matchengine.perp.raft.v1`,
//! `matchengine.options.raft.v1`) while this module owns the transport,
//! channel profiles, stream-append piping, snapshot chunking/staging and the
//! tonic service implementation.
//!
//! Payloads are postcard-encoded openraft types; protobuf is only the gRPC
//! envelope.

use std::io;
use std::marker::PhantomData;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::Stream;
use futures::StreamExt;
use openraft::BasicNode;
use openraft::OptionalSend;
use openraft::Raft;
use openraft::RaftTypeConfig;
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
use openraft::storage::RaftStateMachine;
use openraft::type_config::alias::SnapshotMetaOf;
use openraft::type_config::alias::SnapshotOf;
use openraft::type_config::alias::VoteOf;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_stream::wrappers::ReceiverStream;
use tonic::Request;
use tonic::Response;
use tonic::Status;
use tonic::Streaming;
use tonic::transport::Channel;
use tonic::transport::Endpoint;
use tonic::transport::Server;
use tonic::transport::server::TcpIncoming;

use crate::network::NoopNetworkFactory;

fn postcard_bytes<T: serde::Serialize>(value: &T) -> Result<Bytes, postcard::Error> {
    postcard::to_allocvec(value).map(Bytes::from)
}

/// Zero-copy `Bytes` view over an `Arc<[u8]>` snapshot body.
struct SharedBytes(Arc<[u8]>);

impl AsRef<[u8]> for SharedBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

// There is no package-independent module path for `tonic::include_proto!`;
// the three generated packages live in their own Rust modules. The proto
// package names are unchanged from the pre-extraction per-crate files so the
// gRPC service paths stay identical.
pub mod pb_ledger {
    tonic::include_proto!("matchengine.ledger.raft.v1");
}

pub mod pb_perp {
    tonic::include_proto!("matchengine.perp.raft.v1");
}

pub mod pb_options {
    tonic::include_proto!("matchengine.options.raft.v1");
}

pub mod pb_delivery {
    tonic::include_proto!("matchengine.delivery.raft.v1");
}

pub const MAX_MESSAGE_SIZE: usize = 64 * 1024 * 1024;
const SNAPSHOT_CHUNK_SIZE: usize = 256 * 1024;
const SNAPSHOT_CHUNK_SIZE_MAX: usize = 8 * 1024 * 1024;
/// Default cap on one received snapshot body. Perp and options ledgers can
/// raise this with `--max-snapshot-bytes` for a 1M-position cell.
pub const MAX_SNAPSHOT_BYTES: usize = 256 * 1024 * 1024;
const STREAM_APPEND_CHANNEL_SIZE: usize = 64;
const HTTP2_STREAM_WINDOW: u32 = 1024 * 1024;
const HTTP2_CONNECTION_WINDOW: u32 = 4 * 1024 * 1024;
const HTTP2_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);
const HTTP2_KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(3);

/// The three Raft connections OpenRaft asks the factory for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RaftChannelRole {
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

impl RaftChannelRole {
    fn profile(self) -> ChannelProfile {
        match self {
            Self::Replication => REPLICATION_PROFILE,
            Self::Heartbeat => HEARTBEAT_PROFILE,
            Self::Snapshot => SNAPSHOT_PROFILE,
        }
    }
}

/// Conversion hooks between the product's generated protobuf messages and the
/// neutral byte payloads carried by the shared transport.
pub trait RaftGrpcProto: Send + Sync + Sized + 'static {
    type AppendRequest: Send + Sync + prost::Message + Default + 'static;
    type AppendResponse: Send + Sync + prost::Message + Default + 'static;
    type VoteRequest: Send + Sync + prost::Message + Default + 'static;
    type VoteResponse: Send + Sync + prost::Message + Default + 'static;
    type SnapshotChunk: Send + Sync + prost::Message + Default + 'static;
    type SnapshotResponse: Send + Sync + prost::Message + Default + 'static;
    type TransferLeaderCall: Send + Sync + prost::Message + Default + 'static;
    type TransferLeaderResponse: Send + Sync + prost::Message + Default + 'static;
    type Client: RaftGrpcClient<Self>;

    fn append_request(payload: Bytes) -> Self::AppendRequest;
    fn append_request_payload(request: &Self::AppendRequest) -> &[u8];
    fn append_response(payload: Bytes) -> Self::AppendResponse;
    fn append_response_payload(response: &Self::AppendResponse) -> &[u8];

    fn vote_request(payload: Bytes) -> Self::VoteRequest;
    fn vote_response(payload: Bytes) -> Self::VoteResponse;
    fn vote_response_payload(response: &Self::VoteResponse) -> &[u8];

    fn snapshot_chunk(
        vote: Bytes,
        meta: Bytes,
        data: Bytes,
        offset: u64,
        done: bool,
    ) -> Self::SnapshotChunk;
    fn snapshot_chunk_parts(chunk: Self::SnapshotChunk) -> (Bytes, Bytes, Bytes, u64, bool);
    fn snapshot_response(payload: Bytes) -> Self::SnapshotResponse;
    fn snapshot_response_payload(response: &Self::SnapshotResponse) -> &[u8];

    fn transfer_leader_call(payload: Bytes) -> Self::TransferLeaderCall;
    fn transfer_leader_response(payload: Bytes) -> Self::TransferLeaderResponse;
    fn transfer_leader_response_payload(response: &Self::TransferLeaderResponse) -> &[u8];
}

/// Byte-payload client over one product's generated tonic client.
#[async_trait]
pub trait RaftGrpcClient<P: RaftGrpcProto>: Send + 'static {
    fn new(channel: Channel) -> Self;

    async fn append_entries(
        &mut self,
        request: P::AppendRequest,
    ) -> Result<Response<P::AppendResponse>, Status>;

    async fn append_stream(
        &mut self,
        request: ReceiverStream<P::AppendRequest>,
    ) -> Result<Response<Streaming<P::AppendResponse>>, Status>;

    async fn vote(&mut self, request: P::VoteRequest) -> Result<Response<P::VoteResponse>, Status>;

    async fn pre_vote(
        &mut self,
        request: P::VoteRequest,
    ) -> Result<Response<P::VoteResponse>, Status>;

    async fn install_snapshot(
        &mut self,
        request: ReceiverStream<P::SnapshotChunk>,
    ) -> Result<Response<P::SnapshotResponse>, Status>;

    async fn transfer_leader(
        &mut self,
        request: P::TransferLeaderCall,
    ) -> Result<Response<P::TransferLeaderResponse>, Status>;
}

/// Raft peer network over tonic. Each peer gets one lazy channel per role so a
/// snapshot cannot head-of-line-block replication or a heartbeat.
pub struct RaftGrpcNetwork<C: RaftTypeConfig, P> {
    local_id: C::NodeId,
    target: C::NodeId,
    channel: Result<Channel, String>,
    _marker: PhantomData<fn() -> P>,
}

pub struct RaftGrpcNetworkFactory<C: RaftTypeConfig, P> {
    local_id: C::NodeId,
    _marker: PhantomData<fn() -> P>,
}

impl<C: RaftTypeConfig, P> RaftGrpcNetworkFactory<C, P> {
    pub fn new(local_id: C::NodeId) -> Self {
        Self {
            local_id,
            _marker: PhantomData,
        }
    }
}

impl<C, P> RaftGrpcNetworkFactory<C, P>
where
    C: RaftTypeConfig<Node = BasicNode>,
    P: RaftGrpcProto,
{
    fn new_with_role(
        &self,
        target: C::NodeId,
        node: &C::Node,
        role: RaftChannelRole,
    ) -> RaftGrpcNetwork<C, P> {
        let channel = make_channel(&node.addr, role.profile());
        RaftGrpcNetwork {
            local_id: self.local_id.clone(),
            target,
            channel,
            _marker: PhantomData,
        }
    }
}

impl<C, P> RaftNetworkFactory<C> for RaftGrpcNetworkFactory<C, P>
where
    C: RaftTypeConfig<Node = BasicNode>,
    P: RaftGrpcProto,
{
    type Network = RaftGrpcNetwork<C, P>;

    async fn new_client(&mut self, target: C::NodeId, node: &C::Node) -> Self::Network {
        self.new_with_role(target, node, RaftChannelRole::Replication)
    }

    async fn new_heartbeat_client(&mut self, target: C::NodeId, node: &C::Node) -> Self::Network {
        self.new_with_role(target, node, RaftChannelRole::Heartbeat)
    }

    async fn new_snapshot_client(&mut self, target: C::NodeId, node: &C::Node) -> Self::Network {
        self.new_with_role(target, node, RaftChannelRole::Snapshot)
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

impl<C, P> RaftGrpcNetwork<C, P>
where
    C: RaftTypeConfig<Node = BasicNode>,
    P: RaftGrpcProto,
{
    fn client(&self) -> Result<P::Client, RPCError<C>> {
        let channel = self
            .channel
            .clone()
            .map_err(|error| RPCError::Unreachable(Unreachable::from_string(error)))?;
        Ok(P::Client::new(channel))
    }

    async fn unary<T, F>(
        &self,
        action: openraft::network::RPCTypes,
        ttl: Duration,
        future: F,
    ) -> Result<T, RPCError<C>>
    where
        F: std::future::Future<Output = Result<Response<T>, Status>>,
    {
        match tokio::time::timeout(ttl, future).await {
            Err(_) => Err(RPCError::Timeout(Timeout {
                action,
                id: self.local_id.clone(),
                target: self.target.clone(),
                timeout: ttl,
            })),
            Ok(Err(status)) => Err(map_status(
                status,
                action,
                ttl,
                self.local_id.clone(),
                self.target.clone(),
            )),
            Ok(Ok(response)) => Ok(response.into_inner()),
        }
    }
}

impl<C, P> RaftNetworkV2<C> for RaftGrpcNetwork<C, P>
where
    C: RaftTypeConfig<Node = BasicNode>,
    P: RaftGrpcProto,
{
    type SnapshotData = Arc<[u8]>;

    async fn append_entries(
        &mut self,
        rpc: AppendEntriesRequest<C>,
        option: RPCOption,
    ) -> Result<AppendResult<C>, RPCError<C>> {
        let payload =
            postcard_bytes(&rpc).map_err(|error| RPCError::Network(NetworkError::new(&error)))?;
        let mut client = self.client()?;
        let response = self
            .unary(
                openraft::network::RPCTypes::AppendEntries,
                option.soft_ttl(),
                client.append_entries(P::append_request(payload)),
            )
            .await?;
        let result: Result<StreamAppendResult<C>, RaftError<C>> =
            postcard::from_bytes(P::append_response_payload(&response))
                .map_err(|error| RPCError::Network(NetworkError::new(&error)))?;
        match result {
            Ok(result) => Ok(result.map_err(AppendError::from)),
            Err(error) => Err(RPCError::Network(NetworkError::new(&error))),
        }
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
    ) -> BoxFuture<'s, Result<BoxStream<'s, Result<AppendResult<C>, RPCError<C>>>, RPCError<C>>>
    where
        S: Stream<Item = AppendEntriesRequest<C>> + OptionalSend + Unpin + 'static,
    {
        Box::pin(async move {
            let mut client = self.client()?;
            let ttl = option.soft_ttl();
            let local_id = self.local_id.clone();
            let target = self.target.clone();
            let (tx, rx) = mpsc::channel::<P::AppendRequest>(STREAM_APPEND_CHANNEL_SIZE);
            let inflight = Arc::new(AtomicUsize::new(0));
            let inflight_feed = inflight.clone();

            tokio::spawn(async move {
                let mut input = input;
                while let Some(req) = input.next().await {
                    match postcard_bytes(&req) {
                        Ok(payload) => {
                            inflight_feed.fetch_add(1, Ordering::SeqCst);
                            if tx.send(P::append_request(payload)).await.is_err() {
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
                        id: local_id.clone(),
                        target: target.clone(),
                        timeout: ttl,
                    })
                })?
                .map_err(|status| {
                    map_status(
                        status,
                        openraft::network::RPCTypes::AppendEntries,
                        ttl,
                        local_id.clone(),
                        target.clone(),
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
                                    id: local_id.clone(),
                                    target: target.clone(),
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
                                local_id.clone(),
                                target.clone(),
                            ));
                            break;
                        }
                        Some(Ok(msg)) => {
                            decrement_inflight(&inflight);
                            let result: Result<StreamAppendResult<C>, RPCError<C>> =
                                postcard::from_bytes(P::append_response_payload(&msg))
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
            let out: BoxStream<'s, Result<AppendResult<C>, RPCError<C>>> = Box::pin(out);
            Ok(out)
        })
    }

    async fn vote(
        &mut self,
        rpc: VoteRequest<C>,
        option: RPCOption,
    ) -> Result<VoteResponse<C>, RPCError<C>> {
        let payload =
            postcard_bytes(&rpc).map_err(|error| RPCError::Network(NetworkError::new(&error)))?;
        let mut client = self.client()?;
        let response = self
            .unary(
                openraft::network::RPCTypes::Vote,
                option.soft_ttl(),
                client.vote(P::vote_request(payload)),
            )
            .await?;
        let result: Result<VoteResponse<C>, RaftError<C>> =
            postcard::from_bytes(P::vote_response_payload(&response))
                .map_err(|error| RPCError::Network(NetworkError::new(&error)))?;
        result.map_err(|error| RPCError::Network(NetworkError::new(&error)))
    }

    async fn pre_vote(
        &mut self,
        rpc: VoteRequest<C>,
        option: RPCOption,
    ) -> Result<VoteResponse<C>, RPCError<C>> {
        let payload =
            postcard_bytes(&rpc).map_err(|error| RPCError::Network(NetworkError::new(&error)))?;
        let mut client = self.client()?;
        let response = self
            .unary(
                openraft::network::RPCTypes::Vote,
                option.soft_ttl(),
                client.pre_vote(P::vote_request(payload)),
            )
            .await?;
        let result: Result<VoteResponse<C>, RaftError<C>> =
            postcard::from_bytes(P::vote_response_payload(&response))
                .map_err(|error| RPCError::Network(NetworkError::new(&error)))?;
        result.map_err(|error| RPCError::Network(NetworkError::new(&error)))
    }

    async fn transfer_leader(
        &mut self,
        req: TransferLeaderRequest<C>,
        option: RPCOption,
    ) -> Result<TransferLeaderResponse<C>, RPCError<C>> {
        let payload =
            postcard_bytes(&req).map_err(|error| RPCError::Network(NetworkError::new(&error)))?;
        let mut client = self.client()?;
        let response = self
            .unary(
                openraft::network::RPCTypes::TransferLeader,
                option.soft_ttl(),
                client.transfer_leader(P::transfer_leader_call(payload)),
            )
            .await?;
        let result: Result<TransferLeaderResponse<C>, openraft::error::Fatal<C>> =
            postcard::from_bytes(P::transfer_leader_response_payload(&response))
                .map_err(|error| RPCError::Network(NetworkError::new(&error)))?;
        result.map_err(|error| RPCError::Network(NetworkError::new(&error)))
    }

    async fn full_snapshot(
        &mut self,
        vote: VoteOf<C>,
        snapshot: SnapshotOf<C, Self::SnapshotData>,
        cancel: impl std::future::Future<Output = ReplicationClosed> + openraft::OptionalSend + 'static,
        option: RPCOption,
    ) -> Result<SnapshotResponse<C>, StreamingError<C>> {
        let vote_bytes = postcard_bytes(&vote)
            .map_err(|error| StreamingError::Network(NetworkError::new(&error)))?;
        let meta_bytes = postcard_bytes(&snapshot.meta)
            .map_err(|error| StreamingError::Network(NetworkError::new(&error)))?;
        let data = Bytes::from_owner(SharedBytes(snapshot.snapshot));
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
                    .send(P::snapshot_chunk(
                        vote_bytes,
                        meta_bytes,
                        Bytes::new(),
                        0,
                        true,
                    ))
                    .await;
                return;
            }
            while offset < data.len() {
                let end = (offset + chunk_size).min(data.len());
                let chunk = P::snapshot_chunk(
                    if first {
                        vote_bytes.clone()
                    } else {
                        Bytes::new()
                    },
                    if first {
                        meta_bytes.clone()
                    } else {
                        Bytes::new()
                    },
                    data.slice(offset..end),
                    offset as u64,
                    end == data.len(),
                );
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
        let result: Result<SnapshotResponse<C>, RaftError<C>> =
            postcard::from_bytes(P::snapshot_response_payload(&response))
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

fn map_status<C: RaftTypeConfig>(
    status: Status,
    action: openraft::network::RPCTypes,
    ttl: Duration,
    id: C::NodeId,
    target: C::NodeId,
) -> RPCError<C> {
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

/// Generic Raft gRPC service implementation.
pub struct RaftGrpcService<C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    raft: Raft<C, SM>,
    max_snapshot_bytes: usize,
}

impl<C, SM> Clone for RaftGrpcService<C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    fn clone(&self) -> Self {
        Self {
            raft: self.raft.clone(),
            max_snapshot_bytes: self.max_snapshot_bytes,
        }
    }
}

impl<C, SM> RaftGrpcService<C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C, SnapshotData = Arc<[u8]>>,
{
    pub fn new(raft: Raft<C, SM>, max_snapshot_bytes: usize) -> Self {
        Self {
            raft,
            max_snapshot_bytes: max_snapshot_bytes.max(1),
        }
    }

    async fn append_entries_payload(&self, payload: Bytes) -> Result<Bytes, Status> {
        let rpc: AppendEntriesRequest<C> = postcard::from_bytes(&payload)
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        let result = self
            .raft
            .append_entries(rpc)
            .await
            .map(|result| result.map_err(StreamAppendError::from));
        postcard_bytes(&result).map_err(|error| Status::internal(error.to_string()))
    }

    async fn append_stream_payload<P: RaftGrpcProto>(
        &self,
        mut inbound: Streaming<P::AppendRequest>,
    ) -> Result<
        Pin<Box<dyn Stream<Item = Result<P::AppendResponse, Status>> + Send + 'static>>,
        Status,
    > {
        let raft = self.raft.clone();
        let (tx, rx) = mpsc::channel(STREAM_APPEND_CHANNEL_SIZE);

        tokio::spawn(async move {
            let requests = async_stream::stream! {
                loop {
                    match inbound.message().await {
                        Ok(Some(msg)) => {
                            match postcard::from_bytes::<AppendEntriesRequest<C>>(
                                P::append_request_payload(&msg),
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
                        let wire: StreamAppendResult<C> = result.map_err(StreamAppendError::from);
                        match postcard_bytes(&wire) {
                            Ok(payload) => Ok(P::append_response(payload)),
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

        Ok(Box::pin(ReceiverStream::new(rx)))
    }

    async fn vote_payload(&self, payload: Bytes) -> Result<Bytes, Status> {
        let rpc: VoteRequest<C> = postcard::from_bytes(&payload)
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        let result = self.raft.vote(rpc).await;
        postcard_bytes(&result).map_err(|error| Status::internal(error.to_string()))
    }

    async fn pre_vote_payload(&self, payload: Bytes) -> Result<Bytes, Status> {
        let rpc: VoteRequest<C> = postcard::from_bytes(&payload)
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        let result = self.raft.pre_vote(rpc).await;
        postcard_bytes(&result).map_err(|error| Status::internal(error.to_string()))
    }

    async fn transfer_leader_payload(&self, payload: Bytes) -> Result<Bytes, Status> {
        let rpc: TransferLeaderRequest<C> = postcard::from_bytes(&payload)
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        let result = self.raft.handle_transfer_leader(rpc).await;
        postcard_bytes(&result).map_err(|error| Status::internal(error.to_string()))
    }

    async fn install_snapshot_payload<P: RaftGrpcProto>(
        &self,
        mut stream: Streaming<P::SnapshotChunk>,
    ) -> Result<Bytes, Status> {
        let mut vote_bytes: Option<Bytes> = None;
        let mut meta_bytes: Option<Bytes> = None;
        let mut body = Vec::new();
        let mut done = false;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|error| Status::internal(error.to_string()))?;
            let (vote, meta, data, offset, is_done) = P::snapshot_chunk_parts(chunk);
            if offset as usize != body.len() {
                return Err(Status::invalid_argument("snapshot offset mismatch"));
            }
            if body.len() + data.len() > self.max_snapshot_bytes {
                return Err(Status::resource_exhausted("snapshot exceeds limit"));
            }
            if vote_bytes.is_none() && !vote.is_empty() {
                vote_bytes = Some(vote);
            }
            if meta_bytes.is_none() && !meta.is_empty() {
                meta_bytes = Some(meta);
            }
            body.extend_from_slice(&data);
            if is_done {
                done = true;
                break;
            }
        }
        if !done {
            return Err(Status::invalid_argument(
                "snapshot stream ended before the terminal chunk",
            ));
        }
        let vote: VoteOf<C> = postcard::from_bytes(
            vote_bytes
                .as_deref()
                .ok_or_else(|| Status::invalid_argument("snapshot missing vote"))?,
        )
        .map_err(|error| Status::invalid_argument(error.to_string()))?;
        let meta: SnapshotMetaOf<C> = postcard::from_bytes(
            meta_bytes
                .as_deref()
                .ok_or_else(|| Status::invalid_argument("snapshot missing meta"))?,
        )
        .map_err(|error| Status::invalid_argument(error.to_string()))?;
        let snapshot = SnapshotOf::<C, Arc<[u8]>> {
            meta,
            snapshot: Arc::<[u8]>::from(body),
        };
        let result: Result<SnapshotResponse<C>, RaftError<C>> = self
            .raft
            .install_full_snapshot(vote, snapshot)
            .await
            .map_err(RaftError::Fatal);
        postcard_bytes(&result).map_err(|error| Status::internal(error.to_string()))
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

macro_rules! define_raft_grpc {
    ($module:ident, $proto:ident, $client:ident, $pb:ident) => {
        pub struct $proto;

        pub struct $client {
            inner: $pb::ledger_raft_service_client::LedgerRaftServiceClient<Channel>,
        }

        impl RaftGrpcProto for $proto {
            type AppendRequest = $pb::AppendRequest;
            type AppendResponse = $pb::AppendResponse;
            type VoteRequest = $pb::VoteCallRequest;
            type VoteResponse = $pb::VoteCallResponse;
            type SnapshotChunk = $pb::SnapshotChunk;
            type SnapshotResponse = $pb::SnapshotResponse;
            type TransferLeaderCall = $pb::TransferLeaderCall;
            type TransferLeaderResponse = $pb::TransferLeaderResponse;
            type Client = $client;

            fn append_request(payload: Bytes) -> Self::AppendRequest {
                $pb::AppendRequest { payload }
            }

            fn append_request_payload(request: &Self::AppendRequest) -> &[u8] {
                &request.payload
            }

            fn append_response(payload: Bytes) -> Self::AppendResponse {
                $pb::AppendResponse { payload }
            }

            fn append_response_payload(response: &Self::AppendResponse) -> &[u8] {
                &response.payload
            }

            fn vote_request(payload: Bytes) -> Self::VoteRequest {
                $pb::VoteCallRequest { payload }
            }

            fn vote_response(payload: Bytes) -> Self::VoteResponse {
                $pb::VoteCallResponse { payload }
            }

            fn vote_response_payload(response: &Self::VoteResponse) -> &[u8] {
                &response.payload
            }

            fn snapshot_chunk(
                vote: Bytes,
                meta: Bytes,
                data: Bytes,
                offset: u64,
                done: bool,
            ) -> Self::SnapshotChunk {
                $pb::SnapshotChunk {
                    vote,
                    meta,
                    data,
                    offset,
                    done,
                }
            }

            fn snapshot_chunk_parts(
                chunk: Self::SnapshotChunk,
            ) -> (Bytes, Bytes, Bytes, u64, bool) {
                (chunk.vote, chunk.meta, chunk.data, chunk.offset, chunk.done)
            }

            fn snapshot_response(payload: Bytes) -> Self::SnapshotResponse {
                $pb::SnapshotResponse { payload }
            }

            fn snapshot_response_payload(response: &Self::SnapshotResponse) -> &[u8] {
                &response.payload
            }

            fn transfer_leader_call(payload: Bytes) -> Self::TransferLeaderCall {
                $pb::TransferLeaderCall { payload }
            }

            fn transfer_leader_response(payload: Bytes) -> Self::TransferLeaderResponse {
                $pb::TransferLeaderResponse { payload }
            }

            fn transfer_leader_response_payload(response: &Self::TransferLeaderResponse) -> &[u8] {
                &response.payload
            }
        }

        impl $client {
            fn connect(channel: Channel) -> Self {
                Self {
                    inner: $pb::ledger_raft_service_client::LedgerRaftServiceClient::new(channel)
                        .max_decoding_message_size(MAX_MESSAGE_SIZE)
                        .max_encoding_message_size(MAX_MESSAGE_SIZE),
                }
            }
        }

        #[async_trait]
        impl RaftGrpcClient<$proto> for $client {
            fn new(channel: Channel) -> Self {
                Self::connect(channel)
            }

            async fn append_entries(
                &mut self,
                request: <$proto as RaftGrpcProto>::AppendRequest,
            ) -> Result<Response<<$proto as RaftGrpcProto>::AppendResponse>, Status> {
                self.inner.append_entries(request).await
            }

            async fn append_stream(
                &mut self,
                request: ReceiverStream<<$proto as RaftGrpcProto>::AppendRequest>,
            ) -> Result<Response<Streaming<<$proto as RaftGrpcProto>::AppendResponse>>, Status>
            {
                self.inner.append_stream(request).await
            }

            async fn vote(
                &mut self,
                request: <$proto as RaftGrpcProto>::VoteRequest,
            ) -> Result<Response<<$proto as RaftGrpcProto>::VoteResponse>, Status> {
                self.inner.vote(request).await
            }

            async fn pre_vote(
                &mut self,
                request: <$proto as RaftGrpcProto>::VoteRequest,
            ) -> Result<Response<<$proto as RaftGrpcProto>::VoteResponse>, Status> {
                self.inner.pre_vote(request).await
            }

            async fn install_snapshot(
                &mut self,
                request: ReceiverStream<<$proto as RaftGrpcProto>::SnapshotChunk>,
            ) -> Result<Response<<$proto as RaftGrpcProto>::SnapshotResponse>, Status> {
                self.inner.install_snapshot(request).await
            }

            async fn transfer_leader(
                &mut self,
                request: <$proto as RaftGrpcProto>::TransferLeaderCall,
            ) -> Result<Response<<$proto as RaftGrpcProto>::TransferLeaderResponse>, Status> {
                self.inner.transfer_leader(request).await
            }
        }

        #[tonic::async_trait]
        impl<C, SM> $pb::ledger_raft_service_server::LedgerRaftService for RaftGrpcService<C, SM>
        where
            C: RaftTypeConfig,
            SM: RaftStateMachine<C, SnapshotData = Arc<[u8]>>,
        {
            type AppendStreamStream =
                Pin<Box<dyn Stream<Item = Result<$pb::AppendResponse, Status>> + Send + 'static>>;

            async fn append_entries(
                &self,
                request: Request<$pb::AppendRequest>,
            ) -> Result<Response<$pb::AppendResponse>, Status> {
                let payload = self
                    .append_entries_payload(request.into_inner().payload)
                    .await?;
                Ok(Response::new($pb::AppendResponse { payload }))
            }

            async fn append_stream(
                &self,
                request: Request<Streaming<$pb::AppendRequest>>,
            ) -> Result<Response<Self::AppendStreamStream>, Status> {
                let stream = self
                    .append_stream_payload::<$proto>(request.into_inner())
                    .await?;
                Ok(Response::new(stream))
            }

            async fn vote(
                &self,
                request: Request<$pb::VoteCallRequest>,
            ) -> Result<Response<$pb::VoteCallResponse>, Status> {
                let payload = self.vote_payload(request.into_inner().payload).await?;
                Ok(Response::new($pb::VoteCallResponse { payload }))
            }

            async fn pre_vote(
                &self,
                request: Request<$pb::VoteCallRequest>,
            ) -> Result<Response<$pb::VoteCallResponse>, Status> {
                let payload = self.pre_vote_payload(request.into_inner().payload).await?;
                Ok(Response::new($pb::VoteCallResponse { payload }))
            }

            async fn install_snapshot(
                &self,
                request: Request<Streaming<$pb::SnapshotChunk>>,
            ) -> Result<Response<$pb::SnapshotResponse>, Status> {
                let payload = self
                    .install_snapshot_payload::<$proto>(request.into_inner())
                    .await?;
                Ok(Response::new($pb::SnapshotResponse { payload }))
            }

            async fn transfer_leader(
                &self,
                request: Request<$pb::TransferLeaderCall>,
            ) -> Result<Response<$pb::TransferLeaderResponse>, Status> {
                let payload = self
                    .transfer_leader_payload(request.into_inner().payload)
                    .await?;
                Ok(Response::new($pb::TransferLeaderResponse { payload }))
            }
        }

        pub mod $module {
            use super::*;

            /// Binds and serves the ledger Raft gRPC transport for this
            /// product's proto package.
            pub async fn spawn_server<C, SM>(
                raft: Raft<C, SM>,
                addr: SocketAddr,
                max_snapshot_bytes: usize,
            ) -> io::Result<RaftServerHandle>
            where
                C: RaftTypeConfig,
                SM: RaftStateMachine<C, SnapshotData = Arc<[u8]>>,
            {
                let listener = TcpListener::bind(addr).await?;
                let addr = listener.local_addr()?;
                let (shutdown_tx, shutdown_rx) = oneshot::channel();
                let service = RaftGrpcService::new(raft, max_snapshot_bytes);

                let join = tokio::spawn(async move {
                    Server::builder()
                        .initial_stream_window_size(Some(HTTP2_STREAM_WINDOW))
                        .initial_connection_window_size(Some(HTTP2_CONNECTION_WINDOW))
                        .http2_keepalive_interval(Some(HTTP2_KEEPALIVE_INTERVAL))
                        .http2_keepalive_timeout(Some(HTTP2_KEEPALIVE_TIMEOUT))
                        .add_service(
                            $pb::ledger_raft_service_server::LedgerRaftServiceServer::new(service)
                                .max_decoding_message_size(MAX_MESSAGE_SIZE)
                                .max_encoding_message_size(MAX_MESSAGE_SIZE),
                        )
                        .serve_with_incoming_shutdown(
                            TcpIncoming::from(listener).with_nodelay(Some(true)),
                            async {
                                let _ = shutdown_rx.await;
                            },
                        )
                        .await
                        .map_err(|error| io::Error::other(error.to_string()))
                });

                Ok(RaftServerHandle {
                    addr,
                    shutdown: shutdown_tx,
                    join,
                })
            }
        }
    };
}

define_raft_grpc!(ledger_raft, LedgerRaftProto, LedgerRaftClient, pb_ledger);
define_raft_grpc!(perp_raft, PerpRaftProto, PerpRaftClient, pb_perp);
define_raft_grpc!(
    options_raft,
    OptionsRaftProto,
    OptionsRaftClient,
    pb_options
);
define_raft_grpc!(
    delivery_raft,
    DeliveryRaftProto,
    DeliveryRaftClient,
    pb_delivery
);

/// Re-export for tests that only need a no-op network.
pub fn noop_factory() -> NoopNetworkFactory {
    NoopNetworkFactory
}
