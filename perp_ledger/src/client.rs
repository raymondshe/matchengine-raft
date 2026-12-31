//! Leader-aware perp-ledger gRPC client.
//!
//! Writes are versioned postcard commands; the small read surface is the
//! `Read` JSON key API plus the typed `GetAccount`/`GetOrder` RPCs. Writes
//! follow a follower's `leader-addr` redirect and cache the leader; a dead
//! cached leader falls back to the configured member set. Reads carry the last
//! applied sequence as `min_seq` so a lagging follower redirects instead of
//! serving stale state.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;

use matchengine_ledger_kit::grpc_client::GrpcClientProfile;
use tokio::sync::RwLock;
use tonic::Code;
use tonic::transport::Channel;
use tonic::transport::Endpoint;

use crate::api::pb::AccountRequest;
use crate::api::pb::AddLearnerRequest;
use crate::api::pb::AwaitPendingRequest;
use crate::api::pb::ChangeMembershipRequest;
use crate::api::pb::CursorRequest;
use crate::api::pb::OrderRequest;
use crate::api::pb::OrdersRequest;
use crate::api::pb::OutboxRequest;
use crate::api::pb::ProjectionFeedRequest;
use crate::api::pb::ProjectionSnapshotRequest;
use crate::api::pb::ReadRequest;
use crate::api::pb::SequenceRequest;
use crate::api::pb::SubmitBatchRequest;
use crate::api::pb::SubmitRequest;
use crate::api::pb::TransferLeaderRequest;
use crate::api::pb::UserStateRequest;
use crate::api::pb::WaitOrdersRequest;
use crate::api::pb::ledger_api_client::LedgerApiClient;
use crate::network::grpc::MAX_MESSAGE_SIZE;
use crate::projection::ProjectionFeedPage;
use crate::projection::ProjectionSnapshot;
use crate::projection::ProjectionSnapshotChunk;
use crate::types::AccountView;
use crate::types::AssetId;
use crate::types::BridgeBacking;
use crate::types::BridgeDirection;
use crate::types::BridgeState;
use crate::types::BridgeStats;
use crate::types::BridgeTransfer;
use crate::types::BridgeTransferView;
use crate::types::FundingState;
use crate::types::FundingSweep;
use crate::types::InstrumentId;
use crate::types::InstrumentRiskView;
use crate::types::InstrumentSpec;
use crate::types::InsuranceFund;
use crate::types::MarkPoint;
use crate::types::OrderId;
use crate::types::OrderView;
use crate::types::OutboxRecord;
use crate::types::PerpCommand;
use crate::types::PerpResponse;
use crate::types::PositionRisk;
use crate::types::PositionView;
use crate::types::TargetId;
use crate::types::TransferId;
use crate::types::UserId;
use crate::types::UserStateView;
use crate::wire::BufferPool;
use crate::wire::WireError;
use crate::wire::decode_response;
use crate::wire::decode_value;
use crate::wire::encode_command_pooled;
use crate::wire::encode_value_pooled;
use matchengine_raft::match_result::EventId;
use matchengine_raft::order_book::Fixed;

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
            Self::Transport(message) => write!(f, "perp-ledger transport: {message}"),
            Self::Status(status) => write!(f, "perp-ledger status: {status}"),
            Self::Wire(error) => write!(f, "perp-ledger wire: {error}"),
            Self::Decode(message) => write!(f, "perp-ledger decode: {message}"),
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

/// Deterministic client key shared by retries of one logical order.
pub fn client_key(user: UserId, target: TargetId, client_order_id: &str) -> u128 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&user.to_le_bytes());
    hasher.update(&target.to_le_bytes());
    hasher.update(client_order_id.as_bytes());
    let hash = hasher.finalize();
    u128::from_le_bytes(hash.as_bytes()[..16].try_into().expect("16-byte hash")).max(1)
}

struct LeaderClient {
    client: LedgerApiClient<Channel>,
}

/// Leader-aware perp-ledger client. Writes follow a follower's `not leader`
/// hint and cache the leader; a dead cached leader falls back to the configured
/// member set. Local reads carry the last applied sequence as a
/// read-your-writes barrier, so a lagging follower redirects to the leader
/// instead of serving stale state.
#[derive(Clone)]
pub struct PerpLedgerClient {
    members: Arc<Vec<LedgerApiClient<Channel>>>,
    next_member: Arc<AtomicUsize>,
    leader: Arc<RwLock<Option<LeaderClient>>>,
    last_seq: Arc<AtomicU64>,
    buffers: BufferPool,
}

impl PerpLedgerClient {
    /// Connects lazily to one member (a Service DNS name or a voter address).
    pub fn connect_lazy_uri(uri: &str) -> Result<Self, ClientError> {
        Self::connect_lazy_uris(&[uri.to_string()])
    }

    /// Connects lazily to a set of voters. Writes and leader-only reads use the
    /// redirect hint; a transport failure advances to the next member.
    pub fn connect_lazy_uris(uris: &[String]) -> Result<Self, ClientError> {
        if uris.is_empty() {
            return Err(ClientError::Transport(
                "at least one perp ledger member is required".to_string(),
            ));
        }
        let members = uris
            .iter()
            .map(|uri| {
                let endpoint = endpoint(uri)?;
                Ok(api_client(endpoint.connect_lazy()))
            })
            .collect::<Result<Vec<_>, ClientError>>()?;
        Ok(Self {
            members: Arc::new(members),
            next_member: Arc::new(AtomicUsize::new(0)),
            leader: Arc::new(RwLock::new(None)),
            last_seq: Arc::new(AtomicU64::new(0)),
            buffers: BufferPool::default(),
        })
    }

    /// Highest applied sequence observed by this client. Read requests send it
    /// as `min_seq` so a follower cannot serve state older than a write this
    /// client already saw.
    pub fn last_seq(&self) -> u64 {
        self.last_seq.load(Ordering::Acquire)
    }

    fn note_seq(&self, seq: u64) {
        self.last_seq.fetch_max(seq, Ordering::AcqRel);
    }

    fn note_response(&self, response: &PerpResponse) {
        self.note_seq(response.seq);
    }

    fn next_seed(&self) -> LedgerApiClient<Channel> {
        let index = self.next_member.fetch_add(1, Ordering::Relaxed) % self.members.len();
        self.members[index].clone()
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
        status.code() == Code::FailedPrecondition && Self::leader_hint(status).1.is_some()
    }

    fn is_transport(status: &tonic::Status) -> bool {
        matches!(
            status.code(),
            Code::Unavailable | Code::Cancelled | Code::Unknown | Code::DeadlineExceeded
        )
    }

    /// A failed attempt may be retried against another member/election round.
    fn retryable(status: &tonic::Status) -> bool {
        Self::is_transport(status) || status.code() == Code::FailedPrecondition
    }

    /// Returns the `(leader-id, leader-addr)` metadata from a redirect.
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

    async fn redirect_leader(
        &self,
        status: tonic::Status,
    ) -> Result<LedgerApiClient<Channel>, ClientError> {
        if Self::is_not_leader(&status)
            && let Some(addr) = Self::leader_hint(&status).1
        {
            let endpoint = endpoint(&addr)?;
            let client = api_client(endpoint.connect_lazy());
            *self.leader.write().await = Some(LeaderClient {
                client: client.clone(),
            });
            return Ok(client);
        }
        if Self::is_transport(&status) {
            self.clear_leader().await;
            return Ok(self.next_seed());
        }
        Err(ClientError::Status(status))
    }

    /// Runs one request against the cached leader or the member set, following
    /// a redirect hint and retrying transient precondition/transport errors.
    ///
    /// A hint can be stale: the node that advertised it may have lost
    /// leadership or died between the hint and the follow-up call. In that
    /// case the client clears the cached leader and falls back to the member
    /// set instead of surfacing the first `not leader` status. The deadline is
    /// deliberately longer than one election round so a CI runner under load
    /// does not turn a normal post-kill election into a client failure.
    async fn with_leader<T, F, Fut>(&self, mut call: F) -> Result<T, ClientError>
    where
        F: FnMut(LedgerApiClient<Channel>) -> Fut,
        Fut: std::future::Future<Output = Result<T, tonic::Status>>,
    {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut backoff_ms = 25u64;
        let mut last_error: Option<ClientError> = None;

        // Try the cached leader first, then fall through to the member set.
        if let Some(client) = self.cached_leader().await {
            match call(client).await {
                Ok(value) => return Ok(value),
                Err(status) => {
                    self.clear_leader().await;
                    if !Self::retryable(&status) {
                        return Err(ClientError::Status(status));
                    }
                    if Self::is_not_leader(&status) {
                        match self.redirect_leader(status.clone()).await {
                            Ok(leader) => match call(leader).await {
                                Ok(value) => return Ok(value),
                                Err(status) => {
                                    self.clear_leader().await;
                                    if !Self::retryable(&status) {
                                        return Err(ClientError::Status(status));
                                    }
                                    last_error = Some(ClientError::Status(status));
                                }
                            },
                            Err(error) => last_error = Some(error),
                        }
                    } else {
                        last_error = Some(ClientError::Status(status));
                    }
                }
            }
        }

        loop {
            for _ in 0..self.members.len() {
                let client = self.next_seed();
                match call(client).await {
                    Ok(value) => return Ok(value),
                    Err(status) => {
                        if Self::is_not_leader(&status) {
                            match self.redirect_leader(status.clone()).await {
                                Ok(leader) => match call(leader).await {
                                    Ok(value) => return Ok(value),
                                    Err(status) => {
                                        self.clear_leader().await;
                                        if !Self::retryable(&status) {
                                            return Err(ClientError::Status(status));
                                        }
                                        last_error = Some(ClientError::Status(status));
                                    }
                                },
                                Err(error) => last_error = Some(error),
                            }
                        } else if Self::retryable(&status) {
                            last_error = Some(ClientError::Status(status));
                        } else {
                            return Err(ClientError::Status(status));
                        }
                    }
                }
            }
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
            backoff_ms = (backoff_ms * 2).min(800);
        }
        Err(last_error.unwrap_or_else(|| {
            ClientError::Transport("perp ledger member set is empty".to_string())
        }))
    }

    pub async fn submit(&self, command: &PerpCommand) -> Result<PerpResponse, ClientError> {
        let payload = encode_command_pooled(command, &self.buffers)?;
        let response = self
            .with_leader(|mut client| {
                let request = SubmitRequest {
                    command: payload.clone(),
                };
                async move { client.submit(request).await }
            })
            .await?
            .into_inner();
        let response = decode_response(&response.response).map_err(ClientError::Wire)?;
        self.note_response(&response);
        Ok(response)
    }

    pub async fn credit_collateral(
        &self,
        transfer_id: TransferId,
        user: UserId,
        asset: AssetId,
        amount: Fixed,
    ) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::CreditCollateral {
            transfer_id,
            user,
            asset,
            amount,
        })
        .await
    }

    pub async fn debit_collateral(
        &self,
        transfer_id: TransferId,
        user: UserId,
        asset: AssetId,
        amount: Fixed,
    ) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::DebitCollateral {
            transfer_id,
            user,
            asset,
            amount,
        })
        .await
    }

    pub async fn submit_batch(
        &self,
        commands: &[PerpCommand],
    ) -> Result<Vec<PerpResponse>, ClientError> {
        let mut payloads = Vec::with_capacity(commands.len());
        for command in commands {
            payloads.push(encode_command_pooled(command, &self.buffers)?);
        }
        let response = self
            .with_leader(|mut client| {
                let request = SubmitBatchRequest {
                    commands: payloads.clone(),
                };
                async move { client.submit_batch(request).await }
            })
            .await?
            .into_inner();
        self.note_seq(response.seq);
        response
            .responses
            .iter()
            .map(|bytes| decode_response(bytes).map_err(ClientError::Wire))
            .collect()
    }

    /// Add one Raft learner; the call is leader-routed like a write.
    pub async fn add_learner(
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
        self.with_leader(|mut client| {
            let request = request.clone();
            async move { client.add_learner(request).await }
        })
        .await?;
        Ok(())
    }

    /// Replace the voter set. Learners must already be registered.
    pub async fn change_membership(&self, voters: &[u64], retain: bool) -> Result<(), ClientError> {
        let request = ChangeMembershipRequest {
            voters: voters.to_vec(),
            retain,
        };
        self.with_leader(|mut client| {
            let request = request.clone();
            async move { client.change_membership(request).await }
        })
        .await?;
        Ok(())
    }

    /// Ask the current leader to transfer leadership to `id`.
    pub async fn transfer_leader(&self, id: u64) -> Result<(), ClientError> {
        let request = TransferLeaderRequest { id };
        self.with_leader(|mut client| async move { client.transfer_leader(request).await })
            .await?;
        Ok(())
    }

    pub async fn account(&self, user: UserId, asset: u32) -> Result<AccountView, ClientError> {
        let response = self
            .with_leader(|mut client| {
                let request = AccountRequest {
                    user,
                    asset,
                    min_seq: self.last_seq(),
                };
                async move { client.get_account(request).await }
            })
            .await?
            .into_inner();
        let view: AccountView = decode_value(&response.payload).map_err(ClientError::Wire)?;
        self.note_seq(view.seq);
        Ok(view)
    }

    /// One coherent per-user read for the BFF poll path. The ledger applies
    /// the request under one state lock, so account, positions, conditionals,
    /// transfers and risk all reflect the same sequence.
    pub async fn user_state(
        &self,
        user: UserId,
        asset: u32,
        instrument: u32,
        conditional_limit: usize,
        transfer_limit: usize,
    ) -> Result<UserStateView, ClientError> {
        let response = self
            .with_leader(|mut client| {
                let request = UserStateRequest {
                    user,
                    asset,
                    instrument,
                    conditional_limit: u32::try_from(conditional_limit.clamp(1, 256))
                        .unwrap_or(256),
                    transfer_limit: u32::try_from(transfer_limit.clamp(1, 4096)).unwrap_or(4096),
                    min_seq: self.last_seq(),
                    leader_only: false,
                };
                async move { client.get_user_state(request).await }
            })
            .await?
            .into_inner();
        self.note_seq(response.seq);
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    pub async fn order(&self, order_id: OrderId) -> Result<Option<OrderView>, ClientError> {
        let order_id = encode_value_pooled(&order_id, &self.buffers)?;
        let response = self
            .with_leader(|mut client| {
                let request = OrderRequest {
                    order_id: order_id.clone(),
                    min_seq: self.last_seq(),
                    leader_only: false,
                };
                async move { client.get_order(request).await }
            })
            .await?
            .into_inner();
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    /// Batched order read for dispatcher pages and BFF batch waits. Falls back
    /// to bounded-concurrency single-order reads against an older voter that
    /// does not implement `GetOrders`.
    pub async fn orders(
        &self,
        order_ids: &[OrderId],
    ) -> Result<Vec<Option<OrderView>>, ClientError> {
        self.orders_after(order_ids, self.last_seq()).await
    }

    /// Batched order read with an explicit applied-sequence barrier.
    pub async fn orders_after(
        &self,
        order_ids: &[OrderId],
        min_seq: u64,
    ) -> Result<Vec<Option<OrderView>>, ClientError> {
        const BATCH: usize = 512;
        const FALLBACK_CONCURRENCY: usize = 16;
        let mut output = Vec::with_capacity(order_ids.len());
        for chunk in order_ids.chunks(BATCH) {
            let payload = encode_value_pooled(&chunk, &self.buffers)?;
            let response = self
                .with_leader(|mut client| {
                    let request = OrdersRequest {
                        order_ids: payload.clone(),
                        min_seq,
                        leader_only: false,
                    };
                    async move { client.get_orders(request).await }
                })
                .await;
            match response {
                Ok(response) => {
                    let views: Vec<Option<OrderView>> =
                        decode_value(&response.into_inner().payload).map_err(ClientError::Wire)?;
                    if views.len() != chunk.len() {
                        return Err(ClientError::Decode(format!(
                            "GetOrders returned {} views for {} ids",
                            views.len(),
                            chunk.len()
                        )));
                    }
                    output.extend(views);
                }
                Err(ClientError::Status(status)) if status.code() == Code::Unimplemented => {
                    for ids in chunk.chunks(FALLBACK_CONCURRENCY) {
                        let reads = ids.iter().copied().map(|order_id| self.order(order_id));
                        for view in futures::future::join_all(reads).await {
                            output.push(view?);
                        }
                    }
                }
                Err(error) => return Err(error),
            }
        }
        Ok(output)
    }

    pub async fn order_by_sequence(
        &self,
        target: TargetId,
        sequence: u64,
    ) -> Result<Option<OrderView>, ClientError> {
        let response = self
            .with_leader(|mut client| {
                let request = SequenceRequest {
                    target,
                    sequence,
                    min_seq: self.last_seq(),
                    leader_only: false,
                };
                async move { client.get_order_by_sequence(request).await }
            })
            .await?
            .into_inner();
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    pub async fn order_by_client_key(
        &self,
        user: u64,
        client_key: u128,
    ) -> Result<Option<OrderView>, ClientError> {
        let value = self
            .read_json(&format!("order_by_client_key:{user}:{client_key}"))
            .await?;
        if value.is_null() {
            return Ok(None);
        }
        let json: crate::types::OrderViewJson = serde_json::from_value(value)
            .map_err(|error| ClientError::Decode(error.to_string()))?;
        OrderView::try_from(json)
            .map(Some)
            .map_err(ClientError::Decode)
    }

    /// Newest-first retained order history for one user.
    pub async fn orders_for_user(
        &self,
        user: u64,
        before_seq: u64,
        limit: usize,
    ) -> Result<Vec<OrderView>, ClientError> {
        let limit = limit.clamp(1, 1_000);
        let key = if before_seq == u64::MAX {
            format!("orders:{user}:{limit}")
        } else {
            format!("orders_before:{user}:{before_seq}:{limit}")
        };
        let value = self.read_json(&key).await?;
        let rows: Vec<crate::types::OrderViewJson> = serde_json::from_value(value)
            .map_err(|error| ClientError::Decode(error.to_string()))?;
        rows.into_iter()
            .map(OrderView::try_from)
            .collect::<Result<Vec<_>, _>>()
            .map_err(ClientError::Decode)
    }

    /// Fetches committed projection entries after `after_seq`, or a full
    /// snapshot when the checkpoint is outside the bounded journal window.
    pub async fn projection_feed(
        &self,
        after_seq: u64,
        limit: u32,
    ) -> Result<ProjectionFeedPage, ClientError> {
        let response = self
            .with_leader(|mut client| {
                let request = ProjectionFeedRequest { after_seq, limit };
                async move { client.projection_feed(request).await }
            })
            .await?
            .into_inner();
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
                        ClientError::Decode(format!("perp projection snapshot: {error}"))
                    })?;
                if snapshot.seq != snapshot_seq {
                    return Err(ClientError::Decode(
                        "perp projection snapshot sequence mismatch".to_string(),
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
        let response = self
            .with_leader(|mut client| {
                let request = ProjectionSnapshotRequest {
                    snapshot_seq,
                    offset,
                    max_bytes: 4 * 1024 * 1024,
                };
                async move { client.projection_snapshot(request).await }
            })
            .await?
            .into_inner();
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    pub async fn pending_outbox(&self, limit: usize) -> Result<Vec<OutboxRecord>, ClientError> {
        let response = self
            .with_leader(|mut client| {
                let request = OutboxRequest {
                    limit: limit.clamp(1, 4096) as u32,
                    min_seq: self.last_seq(),
                };
                async move { client.pending_outbox(request).await }
            })
            .await?
            .into_inner();
        self.note_seq(response.seq);
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    /// Waits up to `wait_ms` for a claimable outbox page. This is a local
    /// read (the server watches its applied sequence), so an idle dispatcher
    /// can wait without committing a replicated `ClaimOutbox`.
    pub async fn await_pending(
        &self,
        worker: u64,
        now_ms: u64,
        wait_ms: u64,
        limit: u32,
        targets: &[TargetId],
    ) -> Result<Vec<OutboxRecord>, ClientError> {
        let response = self
            .with_leader(|mut client| {
                let request = AwaitPendingRequest {
                    worker,
                    now_ms,
                    limit,
                    targets: targets.to_vec(),
                    wait_ms,
                    min_seq: self.last_seq(),
                };
                async move { client.await_pending(request).await }
            })
            .await?
            .into_inner();
        self.note_seq(response.seq);
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    /// Waits up to each item's `wait_ms` for its completion predicate on the
    /// applied-sequence watch, then returns one view per item in request
    /// order. Additive: callers fall back to polling on `Unimplemented`.
    pub async fn wait_orders(
        &self,
        waits: &[crate::types::WaitOrder],
    ) -> Result<Vec<Option<OrderView>>, ClientError> {
        if waits.is_empty() {
            return Ok(Vec::new());
        }
        let payload = encode_value_pooled(&waits, &self.buffers)?;
        let response = self
            .with_leader(|mut client| {
                let request = WaitOrdersRequest {
                    payload: payload.clone(),
                    min_seq: self.last_seq(),
                };
                async move { client.wait_orders(request).await }
            })
            .await?
            .into_inner();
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

    pub async fn cursor(
        &self,
        target: TargetId,
        engine_id: u64,
    ) -> Result<Option<EventId>, ClientError> {
        let response = self
            .with_leader(|mut client| {
                let request = CursorRequest {
                    target,
                    engine: engine_id,
                    min_seq: self.last_seq(),
                };
                async move { client.get_cursor(request).await }
            })
            .await?
            .into_inner();
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    pub async fn read_json(&self, key: &str) -> Result<serde_json::Value, ClientError> {
        let response = self
            .with_leader(|mut client| {
                let request = ReadRequest {
                    key: key.to_string(),
                    min_seq: self.last_seq(),
                };
                async move { client.read(request).await }
            })
            .await?
            .into_inner();
        self.note_seq(response.seq);
        serde_json::from_slice(&response.payload)
            .map_err(|error| ClientError::Decode(error.to_string()))
    }

    /// Remaining collateral held by one order hold (`None` when the hold is
    /// fully consumed or unknown).
    pub async fn hold_remaining(
        &self,
        hold_id: crate::types::HoldId,
    ) -> Result<Option<Fixed>, ClientError> {
        let value = self.read_json(&format!("hold:{hold_id}")).await?;
        if value.is_null() {
            return Ok(None);
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|error| ClientError::Decode(error.to_string()))
    }

    pub async fn instrument(
        &self,
        instrument: InstrumentId,
    ) -> Result<Option<InstrumentSpec>, ClientError> {
        let value = self.read_json(&format!("instrument:{instrument}")).await?;
        if value.is_null() {
            return Ok(None);
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|error| ClientError::Decode(error.to_string()))
    }

    pub async fn position(
        &self,
        user: UserId,
        instrument: InstrumentId,
    ) -> Result<Option<PositionView>, ClientError> {
        let value = self
            .read_json(&format!("position:{user}:{instrument}"))
            .await?;
        if value.is_null() {
            return Ok(None);
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|error| ClientError::Decode(error.to_string()))
    }

    pub async fn positions(&self, user: UserId) -> Result<Vec<PositionView>, ClientError> {
        let value = self.read_json(&format!("positions:{user}")).await?;
        serde_json::from_value(value).map_err(|error| ClientError::Decode(error.to_string()))
    }

    pub async fn mark(
        &self,
        instrument: InstrumentId,
    ) -> Result<Option<crate::types::MarkPoint>, ClientError> {
        let value = self.read_json(&format!("mark:{instrument}")).await?;
        if value.is_null() {
            return Ok(None);
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|error| ClientError::Decode(error.to_string()))
    }

    pub async fn risk(
        &self,
        user: UserId,
        instrument: InstrumentId,
        mark: Option<Fixed>,
    ) -> Result<Option<PositionRisk>, ClientError> {
        let key = match mark {
            Some(mark) => format!("risk:{user}:{instrument}:{mark}"),
            None => format!("risk:{user}:{instrument}"),
        };
        let value = self.read_json(&key).await?;
        if value.is_null() {
            return Ok(None);
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|error| ClientError::Decode(error.to_string()))
    }

    pub async fn instrument_risk(
        &self,
        instrument: InstrumentId,
    ) -> Result<Option<InstrumentRiskView>, ClientError> {
        let value = self
            .read_json(&format!("instrument_risk:{instrument}"))
            .await?;
        if value.is_null() {
            return Ok(None);
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|error| ClientError::Decode(error.to_string()))
    }

    pub async fn liquidations(
        &self,
        instrument: InstrumentId,
        mark: Fixed,
        limit: usize,
    ) -> Result<Vec<PositionRisk>, ClientError> {
        let value = self
            .read_json(&format!("liquidations:{instrument}:{mark}:{limit}"))
            .await?;
        serde_json::from_value(value).map_err(|error| ClientError::Decode(error.to_string()))
    }

    pub async fn risk_orders(
        &self,
        instrument: InstrumentId,
        limit: usize,
    ) -> Result<Vec<crate::types::RiskOrderView>, ClientError> {
        let value = self
            .read_json(&format!("risk_orders:{instrument}:{limit}"))
            .await?;
        serde_json::from_value(value).map_err(|error| ClientError::Decode(error.to_string()))
    }

    pub async fn backstop(&self, asset: u32) -> Result<serde_json::Value, ClientError> {
        self.read_json(&format!("backstop:{asset}")).await
    }

    pub async fn funding(
        &self,
        instrument: InstrumentId,
    ) -> Result<Option<FundingState>, ClientError> {
        let value = self.read_json(&format!("funding:{instrument}")).await?;
        if value.is_null() {
            return Ok(None);
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|error| ClientError::Decode(error.to_string()))
    }

    pub async fn funding_sweep(
        &self,
        instrument: InstrumentId,
        epoch: u64,
    ) -> Result<Option<FundingSweep>, ClientError> {
        let value = self
            .read_json(&format!("funding_sweep:{instrument}:{epoch}"))
            .await?;
        if value.is_null() {
            return Ok(None);
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|error| ClientError::Decode(error.to_string()))
    }

    pub async fn insurance(&self, pool: u32) -> Result<Option<InsuranceFund>, ClientError> {
        let value = self.read_json(&format!("insurance:{pool}")).await?;
        if value.is_null() {
            return Ok(None);
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|error| ClientError::Decode(error.to_string()))
    }

    pub async fn claim_outbox(
        &self,
        worker: u64,
        now_ms: u64,
        lease_ms: u64,
        limit: u32,
        targets: &[TargetId],
    ) -> Result<Vec<OutboxRecord>, ClientError> {
        let response = self
            .with_leader(|mut client| {
                let request = crate::api::pb::OutboxClaimRequest {
                    worker,
                    now_ms,
                    lease_ms,
                    limit,
                    targets: targets.to_vec(),
                };
                async move { client.claim_outbox(request).await }
            })
            .await?
            .into_inner();
        self.note_seq(response.seq);
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    pub async fn place_intent(&self, command: PerpCommand) -> Result<PerpResponse, ClientError> {
        self.submit(&command).await
    }

    pub async fn place_conditional(
        &self,
        command: PerpCommand,
    ) -> Result<PerpResponse, ClientError> {
        self.submit(&command).await
    }

    pub async fn bind(
        &self,
        order_id: OrderId,
        engine_id: u64,
        engine_sequence: u64,
    ) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::BindPerpOrder {
            order_id,
            engine_id,
            engine_sequence,
            cell: 0,
        })
        .await
    }

    pub async fn reject(&self, order_id: OrderId) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::RejectPerpOrder { order_id })
            .await
    }

    pub async fn cancel_intent(&self, order_id: OrderId) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::CancelPerpIntent { order_id })
            .await
    }

    pub async fn amend_intent(
        &self,
        order_id: OrderId,
        new_price: Fixed,
        new_volume: Fixed,
        new_hold_amount: Fixed,
    ) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::AmendPerpIntent {
            order_id,
            new_price,
            new_volume,
            new_hold_amount,
        })
        .await
    }

    pub async fn confirm_amend(&self, order_id: OrderId) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::ConfirmAmend { order_id }).await
    }

    pub async fn reject_amend(&self, order_id: OrderId) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::RejectAmend { order_id }).await
    }

    pub async fn cancel_order(&self, order_id: OrderId) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::CancelPerpOrder { order_id })
            .await
    }

    pub async fn apply_events(
        &self,
        target: TargetId,
        engine_id: u64,
        events: std::sync::Arc<Vec<crate::types::PerpEvent>>,
    ) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::ApplyPerpEvents {
            target,
            engine_id,
            events,
        })
        .await
    }

    pub async fn apply_postings(
        &self,
        target: TargetId,
        engine_id: u64,
        cursor: EventId,
        postings: Vec<crate::types::PerpPosting>,
    ) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::ApplyPerpPostings {
            target,
            engine_id,
            cursor,
            postings,
        })
        .await
    }

    pub async fn begin_bridge_transfer(
        &self,
        transfer_id: TransferId,
        user: UserId,
        asset: AssetId,
        amount: Fixed,
        direction: BridgeDirection,
        now_ms: u64,
    ) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::BeginBridgeTransfer {
            transfer_id,
            user,
            asset,
            amount,
            direction,
            now_ms,
        })
        .await
    }

    pub async fn advance_bridge_transfer(
        &self,
        transfer_id: TransferId,
        to: BridgeState,
        now_ms: u64,
    ) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::AdvanceBridgeTransfer {
            transfer_id,
            to,
            now_ms,
        })
        .await
    }

    pub async fn fail_bridge_transfer(
        &self,
        transfer_id: TransferId,
        reason: &str,
        now_ms: u64,
    ) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::FailBridgeTransfer {
            transfer_id,
            reason: reason.to_string(),
            now_ms,
        })
        .await
    }

    pub async fn set_bridge_backing(
        &self,
        asset: AssetId,
        spot_escrow: Fixed,
        liability: Fixed,
        reason: &str,
        now_ms: u64,
    ) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::SetBridgeBacking {
            asset,
            spot_escrow,
            liability,
            reason: reason.to_string(),
            now_ms,
        })
        .await
    }

    pub async fn bridge_transfer(
        &self,
        transfer_id: TransferId,
    ) -> Result<Option<BridgeTransfer>, ClientError> {
        let value = self.read_json(&format!("bridge:{transfer_id}")).await?;
        if value.is_null() {
            return Ok(None);
        }
        let view: BridgeTransferView = serde_json::from_value(value)
            .map_err(|error| ClientError::Decode(error.to_string()))?;
        view.into_transfer().map(Some).map_err(ClientError::Decode)
    }

    pub async fn pending_bridge_transfers(
        &self,
        limit: usize,
    ) -> Result<Vec<BridgeTransfer>, ClientError> {
        let value = self.read_json(&format!("bridges:pending:{limit}")).await?;
        let views: Vec<BridgeTransferView> = serde_json::from_value(value)
            .map_err(|error| ClientError::Decode(error.to_string()))?;
        views
            .into_iter()
            .map(BridgeTransferView::into_transfer)
            .collect::<Result<Vec<_>, _>>()
            .map_err(ClientError::Decode)
    }

    pub async fn bridge_transfers(
        &self,
        state: &str,
        limit: usize,
    ) -> Result<Vec<BridgeTransfer>, ClientError> {
        let value = self.read_json(&format!("bridges:{state}:{limit}")).await?;
        let views: Vec<BridgeTransferView> = serde_json::from_value(value)
            .map_err(|error| ClientError::Decode(error.to_string()))?;
        views
            .into_iter()
            .map(BridgeTransferView::into_transfer)
            .collect::<Result<Vec<_>, _>>()
            .map_err(ClientError::Decode)
    }

    pub async fn bridge_stats(&self) -> Result<BridgeStats, ClientError> {
        let value = self.read_json("bridge_stats").await?;
        serde_json::from_value(value).map_err(|error| ClientError::Decode(error.to_string()))
    }

    pub async fn bridge_liability(&self, asset: AssetId) -> Result<Fixed, ClientError> {
        let value = self.read_json(&format!("bridge_liability:{asset}")).await?;
        serde_json::from_value(value).map_err(|error| ClientError::Decode(error.to_string()))
    }

    pub async fn bridge_backing(
        &self,
        asset: AssetId,
    ) -> Result<Option<BridgeBacking>, ClientError> {
        let value = self.read_json(&format!("bridge_backing:{asset}")).await?;
        if value.is_null() {
            return Ok(None);
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|error| ClientError::Decode(error.to_string()))
    }

    pub async fn set_target_status(
        &self,
        target: TargetId,
        close_only: bool,
        reason: &str,
    ) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::SetTargetStatus {
            target,
            close_only,
            reason: reason.to_string(),
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn trigger_conditional(
        &self,
        decision_id: crate::types::DecisionId,
        order_id: OrderId,
        trigger_kind: crate::types::TriggerKind,
        position_seq: u64,
        mark_epoch: u64,
        mark: Fixed,
        reason: &str,
        evidence: &str,
    ) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::TriggerPerpConditional {
            decision_id,
            order_id,
            trigger_kind,
            position_seq,
            mark_epoch,
            mark,
            reason: reason.to_string(),
            evidence: evidence.to_string(),
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn start_liquidation(
        &self,
        decision_id: crate::types::DecisionId,
        user: UserId,
        instrument: InstrumentId,
        position_seq: u64,
        volume: Fixed,
        mark_epoch: u64,
        mark: Fixed,
        reason: &str,
        evidence: &str,
    ) -> Result<PerpResponse, ClientError> {
        self.start_liquidation_with(
            decision_id,
            user,
            instrument,
            position_seq,
            volume,
            mark_epoch,
            mark,
            reason,
            evidence,
            false,
        )
        .await
    }

    /// Submit an auctioned liquidation (engine-order ADL + insurance backstop).
    #[allow(clippy::too_many_arguments)]
    pub async fn start_liquidation_auction(
        &self,
        decision_id: crate::types::DecisionId,
        user: UserId,
        instrument: InstrumentId,
        position_seq: u64,
        volume: Fixed,
        mark_epoch: u64,
        mark: Fixed,
        reason: &str,
        evidence: &str,
    ) -> Result<PerpResponse, ClientError> {
        self.start_liquidation_with(
            decision_id,
            user,
            instrument,
            position_seq,
            volume,
            mark_epoch,
            mark,
            reason,
            evidence,
            true,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn start_liquidation_with(
        &self,
        decision_id: crate::types::DecisionId,
        user: UserId,
        instrument: InstrumentId,
        position_seq: u64,
        volume: Fixed,
        mark_epoch: u64,
        mark: Fixed,
        reason: &str,
        evidence: &str,
        auction: bool,
    ) -> Result<PerpResponse, ClientError> {
        let command = if auction {
            PerpCommand::StartLiquidationAuction {
                decision_id,
                user,
                instrument,
                position_seq,
                volume,
                mark_epoch,
                mark,
                reason: reason.to_string(),
                evidence: evidence.to_string(),
            }
        } else {
            PerpCommand::StartLiquidation {
                decision_id,
                user,
                instrument,
                position_seq,
                volume,
                mark_epoch,
                mark,
                reason: reason.to_string(),
                evidence: evidence.to_string(),
            }
        };
        self.submit(&command).await
    }

    pub async fn fund_insurance(
        &self,
        transfer_id: crate::types::TransferId,
        pool: u32,
        asset: crate::types::AssetId,
        amount: Fixed,
    ) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::FundInsurance {
            transfer_id,
            pool,
            asset,
            amount,
        })
        .await
    }

    pub async fn cancel_conditional(&self, order_id: OrderId) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::CancelPerpConditional { order_id })
            .await
    }

    pub async fn conditional(
        &self,
        order_id: OrderId,
    ) -> Result<Option<crate::types::ConditionalOrderView>, ClientError> {
        let value = self.read_json(&format!("conditional:{order_id}")).await?;
        if value.is_null() {
            return Ok(None);
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|error| ClientError::Decode(error.to_string()))
    }

    pub async fn conditionals(
        &self,
        user: crate::types::UserId,
        limit: usize,
    ) -> Result<Vec<crate::types::ConditionalOrderView>, ClientError> {
        let value = self
            .read_json(&format!("conditionals:{user}:{}", limit.clamp(1, 256)))
            .await?;
        serde_json::from_value(value).map_err(|error| ClientError::Decode(error.to_string()))
    }

    pub async fn decision(
        &self,
        decision_id: crate::types::DecisionId,
    ) -> Result<Option<crate::types::DecisionRecordView>, ClientError> {
        let value = self.read_json(&format!("decision:{decision_id}")).await?;
        if value.is_null() {
            return Ok(None);
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|error| ClientError::Decode(error.to_string()))
    }

    pub async fn triggerable(
        &self,
        instrument: InstrumentId,
        mark: Fixed,
        limit: usize,
    ) -> Result<Vec<crate::types::ConditionalOrderView>, ClientError> {
        let value = self
            .read_json(&format!("triggerable:{instrument}:{mark}:{limit}"))
            .await?;
        serde_json::from_value(value).map_err(|error| ClientError::Decode(error.to_string()))
    }

    pub async fn target_status(
        &self,
        target: TargetId,
    ) -> Result<Option<crate::types::TargetStatus>, ClientError> {
        let value = self.read_json(&format!("target:{target}")).await?;
        if value.is_null() {
            return Ok(None);
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|error| ClientError::Decode(error.to_string()))
    }

    /// One retained sequence→order binding, including terminal orders whose
    /// active sequence mapping has already been removed.
    pub async fn binding(
        &self,
        target: TargetId,
        sequence: u64,
    ) -> Result<Option<crate::types::RouterBinding>, ClientError> {
        let value = self
            .read_json(&format!("binding:{target}:{sequence}"))
            .await?;
        if value.is_null() {
            return Ok(None);
        }
        let view: crate::types::RouterBindingView = serde_json::from_value(value)
            .map_err(|error| ClientError::Decode(error.to_string()))?;
        view.into_binding().map(Some).map_err(ClientError::Decode)
    }

    pub async fn bindings_since(
        &self,
        after_seq: u64,
        limit: usize,
    ) -> Result<Vec<crate::types::RouterBinding>, ClientError> {
        let value = self
            .read_json(&format!("bindings:{after_seq}:{limit}"))
            .await?;
        let views: Vec<crate::types::RouterBindingView> = serde_json::from_value(value)
            .map_err(|error| ClientError::Decode(error.to_string()))?;
        views
            .into_iter()
            .map(crate::types::RouterBindingView::into_binding)
            .collect::<Result<Vec<_>, _>>()
            .map_err(ClientError::Decode)
    }

    /// One retained binding page plus its replicated watermark.
    pub async fn binding_page(
        &self,
        after_seq: u64,
        limit: usize,
    ) -> Result<crate::types::BindingPage, ClientError> {
        let value = self
            .read_json(&format!("bindings_page:{after_seq}:{limit}"))
            .await?;
        let view: crate::types::BindingPageView = serde_json::from_value(value)
            .map_err(|error| ClientError::Decode(error.to_string()))?;
        view.into_page().map_err(ClientError::Decode)
    }

    pub async fn set_mark_checkpoint(
        &self,
        epoch: u64,
        marks: Vec<(InstrumentId, MarkPoint)>,
    ) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::SetMarkCheckpoint { epoch, marks })
            .await
    }

    pub async fn begin_funding_sweep(
        &self,
        instrument: InstrumentId,
        funding_epoch: u64,
        funding_index: Fixed,
        timestamp_ms: u64,
    ) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::BeginFundingSweep {
            instrument,
            funding_epoch,
            funding_index,
            timestamp_ms,
        })
        .await
    }

    pub async fn settle_funding_chunk(
        &self,
        instrument: InstrumentId,
        funding_epoch: u64,
        chunk_id: u64,
        funding_index: Fixed,
        max_positions: u32,
    ) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::SettleFundingChunk {
            instrument,
            funding_epoch,
            chunk_id,
            funding_index,
            max_positions,
        })
        .await
    }

    pub async fn end_funding_sweep(
        &self,
        instrument: InstrumentId,
        funding_epoch: u64,
    ) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::EndFundingSweep {
            instrument,
            funding_epoch,
        })
        .await
    }
}

fn endpoint(uri: &str) -> Result<Endpoint, ClientError> {
    GrpcClientProfile::default()
        .endpoint(uri)
        .map_err(ClientError::Transport)
}

fn api_client(channel: Channel) -> LedgerApiClient<Channel> {
    LedgerApiClient::new(channel)
        .max_decoding_message_size(MAX_MESSAGE_SIZE)
        .max_encoding_message_size(MAX_MESSAGE_SIZE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leader_hint_reads_redirect_metadata() {
        let mut status = tonic::Status::failed_precondition("not leader");
        status
            .metadata_mut()
            .insert("leader-id", "7".parse().unwrap());
        status
            .metadata_mut()
            .insert("leader-addr", "127.0.0.1:27107".parse().unwrap());
        assert_eq!(
            PerpLedgerClient::leader_hint(&status),
            (Some(7), Some("127.0.0.1:27107".to_string()))
        );
        assert!(PerpLedgerClient::is_not_leader(&status));
        assert!(PerpLedgerClient::is_transport(&tonic::Status::unavailable(
            "transport"
        )));
    }

    #[test]
    fn empty_member_set_is_rejected() {
        assert!(PerpLedgerClient::connect_lazy_uris(&[]).is_err());
    }

    #[tokio::test]
    async fn response_watermark_tracks_the_post_apply_sequence() {
        let client = PerpLedgerClient::connect_lazy_uri("http://127.0.0.1:1").unwrap();
        client.note_response(&PerpResponse {
            seq: 7,
            outcome: crate::types::PerpOutcome::Empty,
            records: Vec::new(),
            batch: Vec::new(),
        });
        assert_eq!(client.last_seq(), 7);
    }
}
