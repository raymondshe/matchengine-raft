//! Minimal internal ledger gRPC client.

use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use matchengine_ledger_kit::grpc_client::GrpcClientProfile;
use tokio::sync::RwLock;
use tonic::transport::Channel;
use tonic::transport::Endpoint;

use crate::api::pb::AccountRequest;
use crate::api::pb::AddLearnerRequest;
use crate::api::pb::AwaitPendingRequest;
use crate::api::pb::ChangeMembershipRequest;
use crate::api::pb::CursorRequest;
use crate::api::pb::GridCandidatesRequest;
use crate::api::pb::GridTransfersRequest;
use crate::api::pb::GridsRequest;
use crate::api::pb::InitRequest;
use crate::api::pb::ListOrdersRequest;
use crate::api::pb::Member;
use crate::api::pb::OrderRequest;
use crate::api::pb::OrdersByIdRequest;
use crate::api::pb::OutboxClaimRequest;
use crate::api::pb::OutboxRequest;
use crate::api::pb::OutboxResponse;
use crate::api::pb::PendingAmendsRequest;
use crate::api::pb::ProjectionFeedRequest;
use crate::api::pb::ProjectionSnapshotRequest;
use crate::api::pb::SequenceRequest;
use crate::api::pb::StateDigestRequest;
use crate::api::pb::SubmitBatchRequest;
use crate::api::pb::SubmitBatchResponse;
use crate::api::pb::SubmitRequest;
use crate::api::pb::TargetStatusRequest;
use crate::api::pb::TransferLeaderRequest;
use crate::api::pb::WaitOrdersRequest;
use crate::api::pb::ledger_api_client::LedgerApiClient;
use crate::network::grpc::MAX_MESSAGE_SIZE;
use crate::projection::ProjectionFeedPage;
use crate::projection::ProjectionSnapshot;
use crate::projection::ProjectionSnapshotChunk;
use crate::types::AccountView;
use crate::types::LedgerCommand;
use crate::types::LedgerResponse;
use crate::types::OrderId;
use crate::types::OrderView;
use crate::types::OutboxRecord;
use crate::types::TargetStatus;
use crate::wire::BufferPool;
use crate::wire::Bytes;
use crate::wire::WireError;
use crate::wire::decode_command;
use crate::wire::decode_response;
use crate::wire::decode_value;
use crate::wire::encode_command_pooled;
use crate::wire::encode_value_pooled;

#[derive(Debug)]
pub enum ClientError {
    Transport(String),
    Status(tonic::Status),
    Wire(WireError),
    Decode(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(message) => write!(f, "ledger transport: {message}"),
            Self::Status(status) => write!(f, "ledger status: {status}"),
            Self::Wire(error) => write!(f, "ledger wire: {error}"),
            Self::Decode(message) => write!(f, "ledger decode: {message}"),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<WireError> for ClientError {
    fn from(error: WireError) -> Self {
        Self::Wire(error)
    }
}

impl From<tonic::Status> for ClientError {
    fn from(status: tonic::Status) -> Self {
        Self::Status(status)
    }
}

/// Where local ledger queries are served.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LedgerReadMode {
    /// Prefer the cached leader (the pre-offload behavior).
    #[default]
    Leader,
    /// Prefer the configured endpoint (a multi-voter Service spreads reads
    /// across voters). Writes still follow the leader. A query that cannot
    /// satisfy its `min_seq` barrier follows one leader hint for that read.
    PreferFollower,
}

/// A leader-aware client. Writes follow a follower's `not leader` hint and
/// cache the leader. Reads use [`LedgerReadMode`]; every response advances a
/// monotonic `last_seq`, which is sent as a read-your-writes barrier so a
/// follower cannot serve state older than a write this client already saw.
pub struct LedgerClient {
    inner: LedgerApiClient<Channel>,
    leader: Arc<RwLock<Option<LeaderClient>>>,
    read_mode: LedgerReadMode,
    last_seq: AtomicU64,
    buffers: BufferPool,
}

struct LeaderClient {
    client: LedgerApiClient<Channel>,
}

impl LedgerClient {
    pub async fn connect(addr: SocketAddr) -> Result<Self, ClientError> {
        Self::connect_uri(&addr.to_string()).await
    }

    /// Connects to a ledger endpoint expressed as `host:port` or an
    /// `http(s)://` URI. Unlike [`Self::connect`], this accepts Kubernetes
    /// service DNS names.
    pub async fn connect_uri(uri: &str) -> Result<Self, ClientError> {
        let endpoint = endpoint(uri)?;
        let channel = endpoint
            .connect()
            .await
            .map_err(|error| ClientError::Transport(error.to_string()))?;
        Ok(Self::from_channel(channel))
    }

    /// Creates a lazy channel. The first RPC opens the connection; callers can
    /// build a client from synchronous startup code.
    pub fn connect_lazy(addr: SocketAddr) -> Result<Self, ClientError> {
        Self::connect_lazy_uri(&addr.to_string())
    }

    /// Lazy variant of [`Self::connect_uri`].
    pub fn connect_lazy_uri(uri: &str) -> Result<Self, ClientError> {
        let endpoint = endpoint(uri)?;
        Ok(Self::from_channel(endpoint.connect_lazy()))
    }

    fn from_channel(channel: Channel) -> Self {
        Self {
            inner: api_client(channel),
            leader: Arc::new(RwLock::new(None)),
            read_mode: LedgerReadMode::Leader,
            last_seq: AtomicU64::new(0),
            buffers: BufferPool::default(),
        }
    }

    /// Selects where local queries are served. The default remains leader-first
    /// for callers that have not opted into read offload.
    pub fn with_read_mode(mut self, policy: LedgerReadMode) -> Self {
        self.read_mode = policy;
        self
    }

    pub fn read_mode(&self) -> LedgerReadMode {
        self.read_mode
    }

    /// State-sequence watermark this client has observed. Write responses and
    /// query views both report the post-apply state sequence. Query methods
    /// send it as the `min_seq` barrier.
    pub fn last_seq(&self) -> u64 {
        self.last_seq.load(Ordering::Acquire)
    }

    fn note_seq(&self, seq: u64) {
        self.last_seq.fetch_max(seq, Ordering::AcqRel);
    }

    /// Records the state watermark a write response proves. Every command
    /// reports the post-apply watermark, including the `Batch` wrapper, so no
    /// adjustment is needed.
    fn note_response(&self, response: &LedgerResponse) {
        self.note_seq(response.seq);
    }

    pub async fn submit(&mut self, command: &LedgerCommand) -> Result<LedgerResponse, ClientError> {
        let payload = encode_command_pooled(command, &self.buffers)?;
        self.submit_payload(payload).await
    }

    /// Submits a command through a cloned tonic client. Unlike [`Self::submit`],
    /// this takes `&self`, so one BFF can issue concurrent requests without a
    /// process-wide mutex. The pooled payload is cheap to clone across leader
    /// retries and recycles its buffer when the RPC finishes.
    pub async fn submit_shared(
        &self,
        command: &LedgerCommand,
    ) -> Result<LedgerResponse, ClientError> {
        let payload = encode_command_pooled(command, &self.buffers)?;
        self.submit_payload(payload).await
    }

    /// Submits 1..=128 commands as one `LedgerCommand::Batch` entry. The
    /// responses are returned in request order. This is the client-side batch
    /// entry point: one RPC and one Raft entry for the caller's whole batch.
    pub async fn submit_batch(
        &mut self,
        commands: &[LedgerCommand],
    ) -> Result<Vec<LedgerResponse>, ClientError> {
        self.submit_batch_shared(commands).await
    }

    /// Shared-client variant of [`Self::submit_batch`] for a BFF that fans one
    /// logical batch onto one connection.
    pub async fn submit_batch_shared(
        &self,
        commands: &[LedgerCommand],
    ) -> Result<Vec<LedgerResponse>, ClientError> {
        let mut payloads = Vec::with_capacity(commands.len());
        for command in commands {
            payloads.push(encode_command_pooled(command, &self.buffers)?);
        }
        let expected = payloads.len();
        let response = self
            .submit_batch_request(&SubmitBatchRequest { commands: payloads })
            .await?;
        if response.responses.len() != expected {
            return Err(ClientError::Decode(format!(
                "ledger batch returned {} responses for {expected} commands",
                response.responses.len()
            )));
        }
        let mut decoded = Vec::with_capacity(expected);
        for bytes in &response.responses {
            decoded.push(decode_response(bytes)?);
        }
        for item in &decoded {
            self.note_response(item);
        }
        // The wrapper reports the post-apply watermark, which may be ahead of
        // a sub-response's consumed sequence.
        self.note_seq(response.seq);
        Ok(decoded)
    }

    /// Sends one `SubmitBatch` request, following one leader hint like
    /// [`Self::submit_payload`].
    async fn submit_batch_request(
        &self,
        request: &SubmitBatchRequest,
    ) -> Result<SubmitBatchResponse, ClientError> {
        if let Some(mut client) = self.cached_leader().await {
            match client.submit_batch(request.clone()).await {
                Ok(response) => return Ok(response.into_inner()),
                Err(status) => {
                    let follow = Self::is_not_leader(&status);
                    self.clear_leader().await;
                    if !follow && !Self::is_transport(&status) {
                        return Err(ClientError::Status(status));
                    }
                }
            }
        }

        let mut base = self.inner.clone();
        match base.submit_batch(request.clone()).await {
            Ok(response) => Ok(response.into_inner()),
            Err(status) => {
                if !Self::is_not_leader(&status) {
                    return Err(ClientError::Status(status));
                }
                let Some(addr) = Self::leader_hint(&status).1 else {
                    return Err(ClientError::Status(status));
                };
                let endpoint = endpoint(&addr)?;
                let mut client = api_client(endpoint.connect_lazy());
                let response = client.submit_batch(request.clone()).await?.into_inner();
                *self.leader.write().await = Some(LeaderClient { client });
                Ok(response)
            }
        }
    }

    async fn cached_leader(&self) -> Option<LedgerApiClient<Channel>> {
        self.leader
            .read()
            .await
            .as_ref()
            .map(|entry| entry.client.clone())
    }

    async fn clear_leader(&self) {
        *self.leader.write().await = None;
    }

    fn is_not_leader(status: &tonic::Status) -> bool {
        status.code() == tonic::Code::FailedPrecondition && Self::leader_hint(status).1.is_some()
    }

    fn is_transport(status: &tonic::Status) -> bool {
        matches!(
            status.code(),
            tonic::Code::Unavailable
                | tonic::Code::Cancelled
                | tonic::Code::Unknown
                | tonic::Code::DeadlineExceeded
        )
    }

    /// Sends one encoded command, following one leader hint when the serving
    /// node is a follower. The cache makes subsequent writes go straight to the
    /// leader; a leader change clears it on the next redirect.
    async fn submit_payload(&self, payload: Bytes) -> Result<LedgerResponse, ClientError> {
        if let Some(mut client) = self.cached_leader().await {
            match client
                .submit(SubmitRequest {
                    command: payload.clone(),
                })
                .await
            {
                Ok(response) => {
                    let decoded = decode_response(&response.into_inner().response)
                        .map_err(ClientError::Wire)?;
                    self.note_response(&decoded);
                    return Ok(decoded);
                }
                Err(status) => {
                    let follow = Self::is_not_leader(&status);
                    self.clear_leader().await;
                    if !follow && !Self::is_transport(&status) {
                        return Err(ClientError::Status(status));
                    }
                }
            }
        }

        let mut base = self.inner.clone();
        match base
            .submit(SubmitRequest {
                command: payload.clone(),
            })
            .await
        {
            Ok(response) => {
                let decoded =
                    decode_response(&response.into_inner().response).map_err(ClientError::Wire)?;
                self.note_response(&decoded);
                Ok(decoded)
            }
            Err(status) => {
                if !Self::is_not_leader(&status) {
                    return Err(ClientError::Status(status));
                }
                let Some(addr) = Self::leader_hint(&status).1 else {
                    return Err(ClientError::Status(status));
                };
                let endpoint = endpoint(&addr)?;
                let mut client = api_client(endpoint.connect_lazy());
                let response = client
                    .submit(SubmitRequest {
                        command: payload.clone(),
                    })
                    .await?;
                let decoded =
                    decode_response(&response.into_inner().response).map_err(ClientError::Wire)?;
                self.note_response(&decoded);
                *self.leader.write().await = Some(LeaderClient { client });
                Ok(decoded)
            }
        }
    }

    async fn read_client(&self) -> LedgerApiClient<Channel> {
        if self.read_mode == LedgerReadMode::PreferFollower {
            return self.inner.clone();
        }
        self.cached_leader()
            .await
            .unwrap_or_else(|| self.inner.clone())
    }

    async fn read_leader(
        &self,
        status: tonic::Status,
    ) -> Result<LedgerApiClient<Channel>, ClientError> {
        self.redirect_leader(status).await
    }

    pub async fn account(&mut self, user: u64, asset: u32) -> Result<AccountView, ClientError> {
        self.account_shared(user, asset).await
    }

    /// Shared-client variant for concurrent balance reads. The query carries
    /// the client's high-water sequence so a follower cannot serve a balance
    /// older than a write this client already observed.
    pub async fn account_shared(&self, user: u64, asset: u32) -> Result<AccountView, ClientError> {
        self.account_shared_at(user, asset, self.last_seq()).await
    }

    pub async fn account_shared_at(
        &self,
        user: u64,
        asset: u32,
        min_seq: u64,
    ) -> Result<AccountView, ClientError> {
        let request = AccountRequest {
            user,
            asset,
            min_seq,
        };
        let mut client = self.read_client().await;
        match client.get_account(request).await {
            Ok(response) => {
                let view: AccountView =
                    decode_value(&response.into_inner().payload).map_err(ClientError::Wire)?;
                self.note_seq(view.seq);
                Ok(view)
            }
            Err(status) => {
                let mut leader = self.read_leader(status).await?;
                let response = leader.get_account(request).await?;
                let view: AccountView =
                    decode_value(&response.into_inner().payload).map_err(ClientError::Wire)?;
                self.note_seq(view.seq);
                Ok(view)
            }
        }
    }

    /// Canonical logical state digest for backup/restore drills.
    pub async fn state_digest(
        &self,
    ) -> Result<matchengine_raft::store::backup::StateDigest, ClientError> {
        let request = StateDigestRequest {
            min_seq: self.last_seq(),
            leader_only: false,
        };
        let mut client = self.read_client().await;
        match client.get_state_digest(request).await {
            Ok(response) => {
                let digest: matchengine_raft::store::backup::StateDigest =
                    decode_value(&response.into_inner().payload).map_err(ClientError::Wire)?;
                self.note_seq(digest.seq);
                Ok(digest)
            }
            Err(status) => {
                let mut leader = self.read_leader(status).await?;
                let response = leader.get_state_digest(request).await?;
                let digest: matchengine_raft::store::backup::StateDigest =
                    decode_value(&response.into_inner().payload).map_err(ClientError::Wire)?;
                self.note_seq(digest.seq);
                Ok(digest)
            }
        }
    }

    /// Reads an account with an explicit read-your-writes barrier. The
    /// stronger of `min_seq` and this client's observed sequence is used.
    pub async fn account_with_min_seq(
        &self,
        user: u64,
        asset: u32,
        min_seq: u64,
    ) -> Result<AccountView, ClientError> {
        self.account_shared_at(user, asset, min_seq.max(self.last_seq()))
            .await
    }

    pub async fn order_by_sequence(
        &mut self,
        target: u64,
        sequence: u64,
    ) -> Result<Option<OrderView>, ClientError> {
        self.order_by_sequence_shared(target, sequence).await
    }

    /// Shared-client variant for concurrent BFF reads.
    pub async fn order_by_sequence_shared(
        &self,
        target: u64,
        sequence: u64,
    ) -> Result<Option<OrderView>, ClientError> {
        self.order_by_sequence_shared_at(target, sequence, self.last_seq())
            .await
    }

    pub async fn order_by_sequence_shared_at(
        &self,
        target: u64,
        sequence: u64,
        min_seq: u64,
    ) -> Result<Option<OrderView>, ClientError> {
        self.order_by_sequence_inner(target, sequence, min_seq, false)
            .await
    }

    /// Resolve an engine sequence on the leader. Cancel/amend use this because
    /// a lagging follower may not have the bind yet.
    pub async fn order_by_sequence_shared_leader(
        &self,
        target: u64,
        sequence: u64,
    ) -> Result<Option<OrderView>, ClientError> {
        self.order_by_sequence_inner(target, sequence, self.last_seq(), true)
            .await
    }

    async fn order_by_sequence_inner(
        &self,
        target: u64,
        sequence: u64,
        min_seq: u64,
        leader_only: bool,
    ) -> Result<Option<OrderView>, ClientError> {
        let request = SequenceRequest {
            target,
            sequence,
            min_seq,
            leader_only,
        };
        let mut client = self.read_client().await;
        match client.get_order_by_sequence(request).await {
            Ok(response) => decode_value(&response.into_inner().payload).map_err(ClientError::Wire),
            Err(status) => {
                let mut leader = self.read_leader(status).await?;
                let response = leader.get_order_by_sequence(request).await?;
                decode_value(&response.into_inner().payload).map_err(ClientError::Wire)
            }
        }
    }

    pub async fn cursor(
        &mut self,
        target: u64,
        engine_id: u64,
    ) -> Result<Option<matchengine_raft::match_result::EventId>, ClientError> {
        self.cursor_at(target, engine_id, self.last_seq()).await
    }

    pub async fn cursor_at(
        &self,
        target: u64,
        engine_id: u64,
        min_seq: u64,
    ) -> Result<Option<matchengine_raft::match_result::EventId>, ClientError> {
        let request = CursorRequest {
            target,
            engine: engine_id,
            min_seq,
        };
        let mut client = self.read_client().await;
        match client.get_cursor(request).await {
            Ok(response) => decode_value(&response.into_inner().payload).map_err(ClientError::Wire),
            Err(status) => {
                let mut leader = self.read_leader(status).await?;
                let response = leader.get_cursor(request).await?;
                decode_value(&response.into_inner().payload).map_err(ClientError::Wire)
            }
        }
    }

    /// Replicated close-only gate for one engine target. `None` means the
    /// target is open; `Some(status)` carries the close-only flag, reason and
    /// the sequence that set it.
    pub async fn target_status(&self, target: u64) -> Result<Option<TargetStatus>, ClientError> {
        let request = TargetStatusRequest {
            target,
            min_seq: self.last_seq(),
        };
        let mut client = self.read_client().await;
        let response = match client.get_target_status(request).await {
            Ok(response) => response.into_inner(),
            Err(status) => {
                let mut leader = self.read_leader(status).await?;
                leader.get_target_status(request).await?.into_inner()
            }
        };
        self.note_seq(response.seq);
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    /// Reads a user's grid strategies plus the replicated policy, advancing the
    /// client watermark to the response sequence.
    pub async fn list_grids_shared(
        &self,
        user: u64,
        min_seq: u64,
    ) -> Result<crate::grid::GridListView, ClientError> {
        let request = GridsRequest { user, min_seq };
        let mut client = self.read_client().await;
        let response = match client.list_grids(request).await {
            Ok(response) => response.into_inner(),
            Err(status) => {
                let mut leader = self.read_leader(status).await?;
                leader.list_grids(request).await?.into_inner()
            }
        };
        self.note_seq(response.seq);
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    /// Paged observer candidates for one target. Follows follower redirects
    /// and advances the client's read-your-writes watermark.
    pub async fn grid_decision_candidates(
        &self,
        target: u64,
        after_strategy_id: u64,
        limit: u32,
    ) -> Result<crate::grid::GridCandidatePage, ClientError> {
        let request = GridCandidatesRequest {
            target,
            after_strategy_id,
            limit,
            min_seq: self.last_seq(),
        };
        let mut client = self.read_client().await;
        let response = match client.grid_decision_candidates(request).await {
            Ok(response) => response.into_inner(),
            Err(status) => {
                let mut leader = self.read_leader(status).await?;
                leader.grid_decision_candidates(request).await?.into_inner()
            }
        };
        self.note_seq(response.seq);
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    /// Chronological parent/strategy transfer audit rows for one grid.
    pub async fn list_grid_transfers_shared(
        &self,
        user: u64,
        strategy_id: u64,
    ) -> Result<Vec<crate::grid::GridTransferRecord>, ClientError> {
        let request = GridTransfersRequest {
            user,
            strategy_id,
            min_seq: self.last_seq(),
        };
        let mut client = self.read_client().await;
        let response = match client.list_grid_transfers(request).await {
            Ok(response) => response.into_inner(),
            Err(status) => {
                let mut leader = self.read_leader(status).await?;
                leader.list_grid_transfers(request).await?.into_inner()
            }
        };
        self.note_seq(response.seq);
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    pub async fn order(&mut self, order_id: OrderId) -> Result<Option<OrderView>, ClientError> {
        self.order_shared(order_id).await
    }

    /// Shared-client variant for concurrent BFF status reads.
    pub async fn order_shared(&self, order_id: OrderId) -> Result<Option<OrderView>, ClientError> {
        self.order_shared_at(order_id, self.last_seq()).await
    }

    pub async fn order_shared_at(
        &self,
        order_id: OrderId,
        min_seq: u64,
    ) -> Result<Option<OrderView>, ClientError> {
        self.order_inner(order_id, min_seq, false).await
    }

    /// Status reads that must observe the leader's current intent state.
    pub async fn order_shared_leader(
        &self,
        order_id: OrderId,
    ) -> Result<Option<OrderView>, ClientError> {
        self.order_inner(order_id, self.last_seq(), true).await
    }

    /// Batch intent read for a claimed dispatcher page. One RPC and one
    /// ledger state-lock acquisition return the views in request order.
    pub async fn orders(
        &self,
        order_ids: &[OrderId],
    ) -> Result<Vec<Option<OrderView>>, ClientError> {
        let mut encoded = Vec::with_capacity(order_ids.len());
        for order_id in order_ids {
            encoded.push(encode_value_pooled(order_id, &self.buffers)?);
        }
        let request = OrdersByIdRequest {
            order_ids: encoded,
            min_seq: self.last_seq(),
            leader_only: false,
        };
        let mut client = self.read_client().await;
        let response = match client.get_orders(request.clone()).await {
            Ok(response) => response.into_inner(),
            Err(status) => {
                let mut leader = self.read_leader(status).await?;
                leader.get_orders(request).await?.into_inner()
            }
        };
        self.note_seq(response.seq);
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    async fn order_inner(
        &self,
        order_id: OrderId,
        min_seq: u64,
        leader_only: bool,
    ) -> Result<Option<OrderView>, ClientError> {
        let request = OrderRequest {
            order_id: encode_value_pooled(&order_id, &self.buffers)?,
            min_seq,
            leader_only,
        };
        let mut client = self.read_client().await;
        match client.get_order(request.clone()).await {
            Ok(response) => decode_value(&response.into_inner().payload).map_err(ClientError::Wire),
            Err(status) => {
                let mut leader = self.read_leader(status).await?;
                let response = leader.get_order(request).await?;
                decode_value(&response.into_inner().payload).map_err(ClientError::Wire)
            }
        }
    }

    /// Compact order projection for reconciliation. The returned sequence is
    /// the applied ledger watermark at read time.
    pub async fn list_orders(
        &self,
        target: crate::types::TargetId,
        include_terminal: bool,
        limit: u32,
        min_seq: u64,
    ) -> Result<(Vec<crate::types::ReconcileOrder>, u64), ClientError> {
        let request = ListOrdersRequest {
            target,
            include_terminal,
            limit,
            min_seq: min_seq.max(self.last_seq()),
        };
        let mut client = self.read_client().await;
        let response = match client.list_orders(request).await {
            Ok(response) => response,
            Err(status) => self.read_leader(status).await?.list_orders(request).await?,
        }
        .into_inner();
        let orders: Vec<crate::types::ReconcileOrder> =
            decode_value(&response.payload).map_err(ClientError::Wire)?;
        self.note_seq(response.seq);
        Ok((orders, response.seq))
    }

    /// Fetches committed projection entries after `after_seq`, or a full
    /// snapshot when the checkpoint is outside the ledger journal window.
    /// Additive read; an older server returns Unimplemented.
    pub async fn projection_feed(
        &self,
        after_seq: u64,
        limit: u32,
    ) -> Result<ProjectionFeedPage, ClientError> {
        let request = ProjectionFeedRequest { after_seq, limit };
        let mut client = self.read_client().await;
        let response = match client.projection_feed(request).await {
            Ok(response) => response.into_inner(),
            Err(status) => {
                let mut leader = self.read_leader(status).await?;
                leader.projection_feed(request).await?.into_inner()
            }
        };
        let mut page: ProjectionFeedPage =
            decode_value(&response.payload).map_err(ClientError::Wire)?;
        if page.needs_snapshot() {
            let mut snapshot_seq = 0u64;
            let mut offset = 0u64;
            let mut bytes = Vec::new();
            loop {
                let chunk = self.projection_snapshot_chunk(snapshot_seq, offset).await?;
                if snapshot_seq == 0 || snapshot_seq != chunk.seq || offset != chunk.offset {
                    snapshot_seq = chunk.seq;
                    bytes.clear();
                }
                bytes.extend_from_slice(&chunk.data);
                if let Some(next) = chunk.next_offset {
                    offset = next;
                    continue;
                }
                let snapshot: ProjectionSnapshot =
                    postcard::from_bytes(&bytes).map_err(|error| {
                        ClientError::Decode(format!("projection snapshot: {error}"))
                    })?;
                if snapshot.seq != snapshot_seq {
                    return Err(ClientError::Decode(
                        "projection snapshot sequence mismatch".to_string(),
                    ));
                }
                page.snapshot = Some(snapshot);
                break;
            }
        }
        self.note_seq(page.head_seq);
        Ok(page)
    }

    async fn projection_snapshot_chunk(
        &self,
        snapshot_seq: u64,
        offset: u64,
    ) -> Result<ProjectionSnapshotChunk, ClientError> {
        let request = ProjectionSnapshotRequest {
            snapshot_seq,
            offset,
            max_bytes: 4 * 1024 * 1024,
        };
        let mut client = self.read_client().await;
        let response = match client.projection_snapshot(request).await {
            Ok(response) => response.into_inner(),
            Err(status) => {
                let mut leader = self.read_leader(status).await?;
                leader.projection_snapshot(request).await?.into_inner()
            }
        };
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    pub async fn pending_outbox(&mut self, limit: u32) -> Result<Vec<OutboxRecord>, ClientError> {
        self.pending_outbox_at(limit, self.last_seq()).await
    }

    pub async fn pending_outbox_at(
        &self,
        limit: u32,
        min_seq: u64,
    ) -> Result<Vec<OutboxRecord>, ClientError> {
        let request = OutboxRequest { limit, min_seq };
        let mut client = self.read_client().await;
        match client.pending_outbox(request).await {
            Ok(response) => self.decode_outbox(response.into_inner()),
            Err(status) => {
                let mut leader = self.read_leader(status).await?;
                let response = leader.pending_outbox(request).await?;
                self.decode_outbox(response.into_inner())
            }
        }
    }

    fn decode_outbox(&self, response: OutboxResponse) -> Result<Vec<OutboxRecord>, ClientError> {
        self.note_seq(response.seq);
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    /// Waits up to `wait_ms` for a claimable pending outbox record, then
    /// returns the page. The server anchors the optional `min_seq` barrier once
    /// and wakes on the applied-sequence watch; this is not a Raft write.
    pub async fn await_pending(
        &self,
        worker: u64,
        now_ms: u64,
        limit: u32,
        targets: &[u64],
        wait_ms: u64,
    ) -> Result<Vec<OutboxRecord>, ClientError> {
        let request = AwaitPendingRequest {
            worker,
            now_ms,
            limit,
            targets: targets.to_vec(),
            wait_ms,
            min_seq: self.last_seq(),
        };
        let mut client = self.read_client().await;
        match client.await_pending(request.clone()).await {
            Ok(response) => self.decode_outbox(response.into_inner()),
            Err(status) => {
                let mut leader = self.read_leader(status).await?;
                let response = leader.await_pending(request).await?;
                self.decode_outbox(response.into_inner())
            }
        }
    }

    /// Waits up to each item's `wait_ms` for its completion predicate on the
    /// applied-sequence watch, then returns one view per item in request
    /// order. The response watermark advances `last_seq` as a read
    /// read-your-writes barrier. Additive: callers fall back to polling on
    /// `Unimplemented`.
    pub async fn wait_orders(
        &self,
        waits: &[crate::types::WaitOrder],
    ) -> Result<Vec<Option<OrderView>>, ClientError> {
        if waits.is_empty() {
            return Ok(Vec::new());
        }
        let payload = encode_value_pooled(&waits, &self.buffers)?;
        let request = WaitOrdersRequest {
            payload,
            min_seq: self.last_seq(),
        };
        let mut client = self.read_client().await;
        let response = match client.wait_orders(request.clone()).await {
            Ok(response) => response.into_inner(),
            Err(status) => {
                let mut leader = self.read_leader(status).await?;
                leader.wait_orders(request).await?.into_inner()
            }
        };
        self.note_seq(response.seq);
        let views: Vec<Option<OrderView>> =
            decode_value(&response.payload).map_err(ClientError::Wire)?;
        if views.len() != waits.len() {
            return Err(ClientError::Decode(format!(
                "WaitOrders returned {} views for {} waits",
                views.len(),
                waits.len()
            )));
        }
        Ok(views)
    }

    /// Non-terminal intents whose dispatched amend is still awaiting ordered
    /// event confirmation. Additive read; older servers return Unimplemented.
    pub async fn pending_amends(&self, limit: u32) -> Result<Vec<OrderView>, ClientError> {
        let request = PendingAmendsRequest {
            limit,
            min_seq: self.last_seq(),
        };
        let mut client = self.read_client().await;
        let response = match client.pending_amends(request).await {
            Ok(response) => response.into_inner(),
            Err(status) => {
                let mut leader = self.read_leader(status).await?;
                leader.pending_amends(request).await?.into_inner()
            }
        };
        self.note_seq(response.seq);
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    /// Claims one page of pending outbox records for this dispatcher. Claims
    /// are replicated writes; the client follows one leader hint.
    pub async fn claim_outbox(
        &self,
        worker: u64,
        now_ms: u64,
        lease_ms: u64,
        limit: u32,
        targets: &[u64],
    ) -> Result<Vec<OutboxRecord>, ClientError> {
        let request = OutboxClaimRequest {
            worker,
            now_ms,
            lease_ms,
            limit,
            targets: targets.to_vec(),
        };
        // A cached leader may have been deleted by a rollout. Drop it on
        // `Unavailable` and re-resolve through the configured Service, matching
        // the submit path.
        if let Some(mut client) = self.cached_leader().await {
            match client.claim_outbox(request.clone()).await {
                Ok(response) => {
                    return self.decode_outbox(response.into_inner());
                }
                Err(status) => {
                    let follow = Self::is_not_leader(&status);
                    self.clear_leader().await;
                    if !follow && !Self::is_transport(&status) {
                        return Err(ClientError::Status(status));
                    }
                }
            }
        }

        let mut base = self.inner.clone();
        match base.claim_outbox(request.clone()).await {
            Ok(response) => self.decode_outbox(response.into_inner()),
            Err(status) => {
                let mut leader = self.redirect_leader(status).await?;
                let response = leader.claim_outbox(request).await?;
                let records = self.decode_outbox(response.into_inner())?;
                *self.leader.write().await = Some(LeaderClient { client: leader });
                Ok(records)
            }
        }
    }

    /// Initializes a fresh cluster. Requires the full voter set; the ledger API
    /// rejects an empty request so a typo cannot create an accidental one-node
    /// cluster.
    pub async fn admin_init(&self, members: &[(u64, String)]) -> Result<(), ClientError> {
        let request = InitRequest {
            members: members
                .iter()
                .map(|(id, addr)| Member {
                    id: *id,
                    addr: addr.clone(),
                })
                .collect(),
        };
        let mut client = self.read_client().await;
        match client.init(request.clone()).await {
            Ok(_) => Ok(()),
            Err(status) => {
                let mut leader = self.redirect_leader(status).await?;
                leader.init(request).await.map_err(ClientError::Status)?;
                *self.leader.write().await = Some(LeaderClient { client: leader });
                Ok(())
            }
        }
    }

    pub async fn admin_add_learner(
        &self,
        id: u64,
        addr: &str,
        blocking: bool,
    ) -> Result<(), ClientError> {
        let request = AddLearnerRequest {
            id,
            addr: addr.to_string(),
            blocking,
        };
        let mut client = self.read_client().await;
        match client.add_learner(request.clone()).await {
            Ok(_) => Ok(()),
            Err(status) => {
                let mut leader = self.redirect_leader(status).await?;
                leader
                    .add_learner(request)
                    .await
                    .map_err(ClientError::Status)?;
                *self.leader.write().await = Some(LeaderClient { client: leader });
                Ok(())
            }
        }
    }

    pub async fn admin_change_membership(&self, voters: &[u64]) -> Result<(), ClientError> {
        let request = ChangeMembershipRequest {
            voters: voters.to_vec(),
            retain: false,
        };
        let mut client = self.read_client().await;
        match client.change_membership(request.clone()).await {
            Ok(_) => Ok(()),
            Err(status) => {
                let mut leader = self.redirect_leader(status).await?;
                leader
                    .change_membership(request)
                    .await
                    .map_err(ClientError::Status)?;
                *self.leader.write().await = Some(LeaderClient { client: leader });
                Ok(())
            }
        }
    }

    pub async fn admin_transfer_leader(&self, id: u64) -> Result<(), ClientError> {
        let request = TransferLeaderRequest { id };
        let mut client = self.read_client().await;
        match client.transfer_leader(request).await {
            Ok(_) => Ok(()),
            Err(status) => {
                let mut leader = self.redirect_leader(status).await?;
                leader
                    .transfer_leader(request)
                    .await
                    .map_err(ClientError::Status)?;
                *self.leader.write().await = Some(LeaderClient { client: leader });
                Ok(())
            }
        }
    }

    async fn redirect_leader(
        &self,
        status: tonic::Status,
    ) -> Result<LedgerApiClient<Channel>, ClientError> {
        if Self::is_not_leader(&status)
            && let Some(addr) = Self::leader_hint(&status).1
        {
            let endpoint = endpoint(&addr)?;
            return Ok(api_client(endpoint.connect_lazy()));
        }
        // A leader that was replaced can fail with Unavailable/Unknown and no
        // redirect metadata. The cached client is then pinned to a pod IP that
        // no longer exists, so drop it and retry once against the configured
        // seed endpoint (a Service DNS name, which re-resolves on reconnect).
        if Self::is_transport(&status) {
            self.clear_leader().await;
            return Ok(self.inner.clone());
        }
        Err(ClientError::Status(status))
    }

    /// Returns the leader hint from a redirect/status, if present.
    pub fn leader_hint(status: &tonic::Status) -> (Option<u64>, Option<String>) {
        let id = status
            .metadata()
            .get("leader-id")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse().ok());
        let addr = status
            .metadata()
            .get("leader-addr")
            .and_then(|value| value.to_str().ok())
            .map(ToOwned::to_owned);
        (id, addr)
    }
}

fn api_client(channel: Channel) -> LedgerApiClient<Channel> {
    LedgerApiClient::new(channel)
        .max_decoding_message_size(MAX_MESSAGE_SIZE)
        .max_encoding_message_size(MAX_MESSAGE_SIZE)
}

fn endpoint(uri: &str) -> Result<Endpoint, ClientError> {
    GrpcClientProfile::default()
        .endpoint(uri)
        .map_err(ClientError::Transport)
}

/// Re-exported for callers that build commands from a wire payload.
pub fn command_from_wire(bytes: &[u8]) -> Result<LedgerCommand, WireError> {
    decode_command(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::LedgerOutcome;

    #[tokio::test]
    async fn response_watermarks_track_single_commands_and_batches() {
        let client = LedgerClient::connect_lazy_uri("http://127.0.0.1:1").unwrap();

        // A single command at seq 9 reports the post-apply watermark itself.
        client.note_response(&LedgerResponse {
            seq: 9,
            outcome: LedgerOutcome::Empty,
            records: Vec::new(),
            batch: Vec::new(),
        });
        assert_eq!(client.last_seq(), 9);

        // A batch also reports the post-apply watermark (12 after three
        // commands), not the sequence of its last sub-command.
        client.note_response(&LedgerResponse {
            seq: 12,
            outcome: LedgerOutcome::Batch { applied: 3 },
            records: Vec::new(),
            batch: Vec::new(),
        });
        assert_eq!(client.last_seq(), 12);
    }

    #[tokio::test]
    async fn leader_cache_survives_a_redirect_but_not_a_transport_failure() {
        let client = LedgerClient::connect_lazy_uri("http://127.0.0.1:1").unwrap();

        // A follower's not-leader status carries the leader address; the read
        // fallback follows it without touching the cache.
        let mut redirect = tonic::Status::failed_precondition("not leader");
        redirect
            .metadata_mut()
            .insert("leader-addr", "http://127.0.0.1:3".parse().unwrap());
        let hinted = client.redirect_leader(redirect).await.unwrap();
        drop(hinted);

        // A replaced leader pod fails without redirect metadata. The cached
        // client must be dropped so the next call retries the seed endpoint
        // (Service DNS) instead of the dead pod IP forever.
        let dead = api_client(endpoint("http://127.0.0.1:2").unwrap().connect_lazy());
        *client.leader.write().await = Some(LeaderClient { client: dead });
        let fallback = client
            .redirect_leader(tonic::Status::unavailable("leader pod replaced"))
            .await
            .expect("a transport failure must fall back to the seed");
        drop(fallback);
        assert!(
            client.leader.read().await.is_none(),
            "the dead leader must be evicted from the cache"
        );

        // A half-open HTTP/2 connection fails with DeadlineExceeded rather than
        // Unavailable; it must evict the cached leader too.
        *client.leader.write().await = Some(LeaderClient {
            client: api_client(endpoint("http://127.0.0.1:2").unwrap().connect_lazy()),
        });
        let fallback = client
            .redirect_leader(tonic::Status::deadline_exceeded("leader timed out"))
            .await
            .expect("a timed-out leader must fall back to the seed");
        drop(fallback);
        assert!(
            client.leader.read().await.is_none(),
            "a timed-out leader must be evicted from the cache"
        );
    }
}
