//! Leader-aware options-ledger gRPC client.
//!
//! Writes are versioned postcard commands; the read surface is the `Read` key
//! API (JSON externally, postcard for hot internal reads) plus the typed
//! `GetAccount`/`GetOrder` RPCs. Writes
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

use serde::de::DeserializeOwned;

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
use crate::api::pb::ReadRequest;
use crate::api::pb::SequenceRequest;
use crate::api::pb::StreamUserEventsRequest;
use crate::api::pb::SubmitBatchRequest;
use crate::api::pb::SubmitRequest;
use crate::api::pb::TransferLeaderRequest;
use crate::api::pb::UserEventBatch;
use crate::api::pb::UserOverviewRequest;
use crate::api::pb::UserStateRequest;
use crate::api::pb::WaitOrdersRequest;
use crate::api::pb::ledger_api_client::LedgerApiClient;
use crate::network::grpc::MAX_MESSAGE_SIZE;
use crate::types::AccountView;
use crate::types::AssetId;
use crate::types::BridgeBacking;
use crate::types::BridgeDirection;
use crate::types::BridgeState;
use crate::types::BridgeStats;
use crate::types::BridgeTransfer;
use crate::types::BridgeTransferView;
use crate::types::ClientKey;
use crate::types::ContractId;
use crate::types::ExpirySettlement;
use crate::types::InsuranceFund;
use crate::types::MarginMode;
use crate::types::OptionAccountRisk;
use crate::types::OptionCommand;
use crate::types::OptionContractSpec;
use crate::types::OptionFillRecord;
use crate::types::OptionMarginQuote;
use crate::types::OptionMark;
use crate::types::OptionPositionPage;
use crate::types::OptionPositionView;
use crate::types::OptionResponse;
use crate::types::OptionRiskCheckpoint;
use crate::types::OptionRiskView;
use crate::types::OptionSettlement;
use crate::types::OrderId;
use crate::types::OrderSide;
use crate::types::OrderView;
use crate::types::OutboxRecord;
use crate::types::TargetId;
use crate::types::TransferId;
use crate::types::UnderlyingId;
use crate::types::UserId;
use crate::types::UserOverviewView;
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
            Self::Transport(message) => write!(f, "options-ledger transport: {message}"),
            Self::Status(status) => write!(f, "options-ledger status: {status}"),
            Self::Wire(error) => write!(f, "options-ledger wire: {error}"),
            Self::Decode(message) => write!(f, "options-ledger decode: {message}"),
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

/// Leader-aware options-ledger client. Writes follow a follower's `not leader`
/// hint and cache the leader; a dead cached leader falls back to the configured
/// member set. Local reads carry the last applied sequence as a
/// read-your-writes barrier, so a lagging follower redirects to the leader
/// instead of serving stale state.
#[derive(Clone)]
pub struct OptionLedgerClient {
    members: Arc<Vec<LedgerApiClient<Channel>>>,
    next_member: Arc<AtomicUsize>,
    leader: Arc<RwLock<Option<LeaderClient>>>,
    last_seq: Arc<AtomicU64>,
    buffers: BufferPool,
}

impl OptionLedgerClient {
    /// Connects lazily to one member (a Service DNS name or a voter address).
    pub fn connect_lazy_uri(uri: &str) -> Result<Self, ClientError> {
        Self::connect_lazy_uris(&[uri.to_string()])
    }

    /// Connects lazily to a set of voters. Writes and leader-only reads use the
    /// redirect hint; a transport failure advances to the next member.
    pub fn connect_lazy_uris(uris: &[String]) -> Result<Self, ClientError> {
        if uris.is_empty() {
            return Err(ClientError::Transport(
                "at least one option ledger member is required".to_string(),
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

    fn note_response(&self, response: &OptionResponse) {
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
            ClientError::Transport("option ledger member set is empty".to_string())
        }))
    }

    /// Tries a member set first so periodic reads can use follower capacity,
    /// then falls back to the leader path when no follower can serve the
    /// `min_seq` barrier. A stale follower's redirect names the leader.
    async fn with_follower<T, F, Fut>(&self, mut call: F) -> Result<T, ClientError>
    where
        F: FnMut(LedgerApiClient<Channel>) -> Fut,
        Fut: std::future::Future<Output = Result<T, tonic::Status>>,
    {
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
                                }
                            },
                            Err(error) => {
                                if !matches!(error, ClientError::Status(_)) {
                                    return Err(error);
                                }
                            }
                        }
                    } else if !Self::is_transport(&status) {
                        return Err(ClientError::Status(status));
                    }
                }
            }
        }
        self.with_leader(call).await
    }

    pub async fn submit(&self, command: &OptionCommand) -> Result<OptionResponse, ClientError> {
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
    ) -> Result<OptionResponse, ClientError> {
        self.submit(&OptionCommand::CreditCollateral {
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
    ) -> Result<OptionResponse, ClientError> {
        self.submit(&OptionCommand::DebitCollateral {
            transfer_id,
            user,
            asset,
            amount,
        })
        .await
    }

    pub async fn submit_batch(
        &self,
        commands: &[OptionCommand],
    ) -> Result<Vec<OptionResponse>, ClientError> {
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
    /// the request under one state lock, so account, positions, transfers and
    /// risk all reflect the same sequence.
    pub async fn user_state(
        &self,
        user: UserId,
        asset: u32,
        contract: u32,
        transfer_limit: usize,
    ) -> Result<UserStateView, ClientError> {
        self.user_state_after(user, asset, contract, transfer_limit, self.last_seq())
            .await
    }

    /// Per-contract state read with an explicit applied-sequence barrier. The
    /// options private-stream projector uses this instead of a full
    /// ledger-wide overview for order/fill updates.
    pub async fn user_state_after(
        &self,
        user: UserId,
        asset: u32,
        contract: u32,
        transfer_limit: usize,
        min_seq: u64,
    ) -> Result<UserStateView, ClientError> {
        let response = self
            .with_leader(|mut client| {
                let request = UserStateRequest {
                    user,
                    asset,
                    contract,
                    transfer_limit: u32::try_from(transfer_limit.clamp(1, 4096)).unwrap_or(4096),
                    min_seq,
                    leader_only: false,
                };
                async move { client.get_user_state(request).await }
            })
            .await?
            .into_inner();
        self.note_seq(response.seq);
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    pub async fn user_overview(
        &self,
        user: UserId,
        asset: u32,
        order_limit: usize,
        transfer_limit: usize,
    ) -> Result<UserOverviewView, ClientError> {
        self.user_overview_after(user, asset, order_limit, transfer_limit, self.last_seq())
            .await
    }

    /// Per-user overview with an explicit applied-sequence barrier. The
    /// private-stream hub uses the batch seq so a coalesced read cannot miss
    /// the event that triggered it on a lagging replica.
    pub async fn user_overview_after(
        &self,
        user: UserId,
        asset: u32,
        order_limit: usize,
        transfer_limit: usize,
        min_seq: u64,
    ) -> Result<UserOverviewView, ClientError> {
        let response = self
            .with_leader(|mut client| {
                let request = UserOverviewRequest {
                    user,
                    asset,
                    order_limit: u32::try_from(order_limit.clamp(1, 2_000)).unwrap_or(2_000),
                    transfer_limit: u32::try_from(transfer_limit.clamp(1, 4096)).unwrap_or(4096),
                    min_seq,
                    leader_only: false,
                };
                async move { client.get_user_overview(request).await }
            })
            .await?
            .into_inner();
        self.note_seq(response.seq);
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    /// Opens the ordered applied-user-event stream. The caller reconnects with
    /// its last processed sequence; the server returns a `resync` batch when
    /// that sequence is no longer live.
    pub async fn stream_user_events(
        &self,
        after_seq: u64,
        min_user: u64,
        max_user: u64,
    ) -> Result<tonic::Streaming<UserEventBatch>, ClientError> {
        let response = self
            .with_leader(|mut client| {
                let request = StreamUserEventsRequest {
                    after_seq,
                    min_user,
                    max_user,
                };
                async move { client.stream_user_events(request).await }
            })
            .await?;
        Ok(response.into_inner())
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

    /// Batched `GetOrder` read for the dispatcher's claimed page. Falls back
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
                    let response = response.into_inner();
                    let views: Vec<Option<OrderView>> =
                        decode_value(&response.payload).map_err(ClientError::Wire)?;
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

    /// Exact order lookup by the deterministic client key.
    pub async fn order_by_client_key(
        &self,
        user: UserId,
        client_key: ClientKey,
    ) -> Result<Option<OrderView>, ClientError> {
        let value = self
            .read_json(&format!("order_by_client_key:{user}:{client_key}"))
            .await?;
        if value.is_null() {
            return Ok(None);
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|error| ClientError::Decode(format!("{error:?}")))
    }

    /// Newest-first bounded order history from the ledger's per-user index.
    pub async fn orders_for_user(
        &self,
        user: UserId,
        open_only: bool,
        limit: usize,
    ) -> Result<Vec<OrderView>, ClientError> {
        let key = if open_only {
            format!("open_orders:{user}:{limit}")
        } else {
            format!("orders:{user}:{limit}")
        };
        let value = self.read_json(&key).await?;
        serde_json::from_value(value).map_err(|error| ClientError::Decode(format!("{error:?}")))
    }

    /// Newest-first cursor page over one user's orders. `before_seq` is the
    /// exclusive `created_seq` upper bound from the previous page's last row.
    pub async fn orders_before(
        &self,
        user: UserId,
        open_only: bool,
        before_seq: u64,
        limit: usize,
    ) -> Result<Vec<OrderView>, ClientError> {
        let key = if open_only {
            format!("open_orders_before:{user}:{before_seq}:{limit}")
        } else {
            format!("orders_before:{user}:{before_seq}:{limit}")
        };
        let value = self.read_json(&key).await?;
        serde_json::from_value(value).map_err(|error| ClientError::Decode(format!("{error:?}")))
    }

    /// Scoped newest-first order page for one user, contract set, side and
    /// exclusive `created_seq` cursor (#63d).
    #[allow(clippy::too_many_arguments)]
    pub async fn orders_filtered(
        &self,
        user: UserId,
        open_only: bool,
        contracts: Option<&[ContractId]>,
        side: Option<OrderSide>,
        before_seq: u64,
        limit: usize,
    ) -> Result<Vec<OrderView>, ClientError> {
        let contracts = match contracts {
            Some(contracts) if !contracts.is_empty() => contracts
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(","),
            _ => "*".to_string(),
        };
        let side = match side {
            Some(OrderSide::Buy) => "buy",
            Some(OrderSide::Sell) => "sell",
            None => "all",
        };
        let key = format!(
            "orders_filtered:{user}:{}:{side}:{contracts}:{before_seq}:{}",
            u8::from(open_only),
            limit.clamp(1, 512)
        );
        let value = self.read_json(&key).await?;
        serde_json::from_value(value).map_err(|error| ClientError::Decode(format!("{error:?}")))
    }

    /// Underlying-wide account/positions/aggregate margin snapshot (#63d).
    pub async fn account_underlying(
        &self,
        user: UserId,
        underlying: UnderlyingId,
    ) -> Result<Option<crate::types::OptionUnderlyingAccountView>, ClientError> {
        let value = self
            .read_json(&format!("account_underlying:{user}:{underlying}"))
            .await?;
        if value.is_null() {
            return Ok(None);
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|error| ClientError::Decode(format!("{error:?}")))
    }

    /// Replicated fill history for one user and contract. Optional filters
    /// are omitted with `None`; `from_id` is an inclusive public trade id.
    #[allow(clippy::too_many_arguments)]
    pub async fn fills(
        &self,
        user: UserId,
        contract: ContractId,
        order_id: Option<OrderId>,
        from_id: Option<u64>,
        start_time: Option<u64>,
        end_time: Option<u64>,
        limit: usize,
    ) -> Result<Vec<OptionFillRecord>, ClientError> {
        let key = format!(
            "fills:{user}:{contract}:{}:{}:{}:{}:{}",
            order_id.unwrap_or(0),
            from_id.unwrap_or(0),
            start_time.unwrap_or(0),
            end_time.unwrap_or(0),
            limit.clamp(1, 1_000)
        );
        let value = self.read_json(&key).await?;
        serde_json::from_value(value).map_err(|error| ClientError::Decode(format!("{error:?}")))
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
                    binary: false,
                };
                async move { client.read(request).await }
            })
            .await?
            .into_inner();
        self.note_seq(response.seq);
        serde_json::from_slice(&response.payload)
            .map_err(|error| ClientError::Decode(format!("{error:?}")))
    }

    /// Hot internal read: postcard payload, follower-preferred, with the same
    /// `min_seq` read-your-writes barrier and leader fallback.
    pub async fn read_postcard<T: DeserializeOwned>(&self, key: &str) -> Result<T, ClientError> {
        let response = self
            .with_follower(|mut client| {
                let request = ReadRequest {
                    key: key.to_string(),
                    min_seq: self.last_seq(),
                    binary: true,
                };
                async move { client.read(request).await }
            })
            .await?
            .into_inner();
        self.note_seq(response.seq);
        // A pre-#57c voter ignores the binary flag and returns JSON. Keep the
        // new client usable during a mixed-version roll by falling back once.
        match postcard::from_bytes(&response.payload) {
            Ok(value) => Ok(value),
            Err(postcard_error) => {
                serde_json::from_slice(&response.payload).map_err(|json_error| {
                    ClientError::Decode(format!(
                        "binary read decode failed: postcard={postcard_error:?} json={json_error:?}"
                    ))
                })
            }
        }
    }

    pub async fn contract(
        &self,
        contract: ContractId,
    ) -> Result<Option<OptionContractSpec>, ClientError> {
        self.read_postcard(&format!("contract:{contract}")).await
    }

    pub async fn position(
        &self,
        user: UserId,
        contract: ContractId,
    ) -> Result<Option<OptionPositionView>, ClientError> {
        self.read_postcard(&format!("position:{user}:{contract}"))
            .await
    }

    pub async fn positions(&self, user: UserId) -> Result<Vec<OptionPositionView>, ClientError> {
        self.read_postcard(&format!("positions:{user}")).await
    }

    /// Bounded risk-sweep page for one contract, ordered by user. The cursor
    /// is the first user to include; start at 0.
    pub async fn positions_by_contract(
        &self,
        contract: ContractId,
        start_user: UserId,
        limit: usize,
    ) -> Result<OptionPositionPage, ClientError> {
        self.read_postcard(&format!(
            "positions_by_contract:{contract}:{start_user}:{limit}"
        ))
        .await
    }

    /// Bounded risk-sweep page ordered by `(user, contract)`.
    pub async fn positions_page(
        &self,
        after: Option<(UserId, ContractId)>,
        limit: usize,
    ) -> Result<OptionPositionPage, ClientError> {
        let (user, contract) = after.unwrap_or((0, 0));
        let value = self
            .read_json(&format!("positions_page:{user}:{contract}:{limit}"))
            .await?;
        serde_json::from_value(value).map_err(|error| ClientError::Decode(format!("{error:?}")))
    }

    pub async fn open_orders_by_contract(
        &self,
        contract: ContractId,
        limit: usize,
    ) -> Result<Vec<OrderView>, ClientError> {
        self.read_postcard(&format!("open_orders_by_contract:{contract}:{limit}"))
            .await
    }

    pub async fn liquidation(
        &self,
        decision_id: u128,
    ) -> Result<Option<crate::types::OptionLiquidation>, ClientError> {
        let value = self
            .read_json(&format!("liquidation:{decision_id}"))
            .await?;
        if value.is_null() {
            return Ok(None);
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|error| ClientError::Decode(format!("{error:?}")))
    }

    pub async fn liquidations_for_user(
        &self,
        user: UserId,
        limit: usize,
    ) -> Result<Vec<crate::types::OptionLiquidation>, ClientError> {
        let value = self
            .read_json(&format!("liquidations:{user}:{limit}"))
            .await?;
        serde_json::from_value(value).map_err(|error| ClientError::Decode(format!("{error:?}")))
    }

    pub async fn mark(&self, contract: ContractId) -> Result<Option<OptionMark>, ClientError> {
        self.read_postcard(&format!("mark:{contract}")).await
    }

    pub async fn risk_checkpoint(
        &self,
        underlying: UnderlyingId,
    ) -> Result<Option<OptionRiskCheckpoint>, ClientError> {
        self.read_postcard(&format!("risk_checkpoint:{underlying}"))
            .await
    }

    pub async fn risk(
        &self,
        user: UserId,
        contract: ContractId,
    ) -> Result<Option<OptionAccountRisk>, ClientError> {
        self.read_postcard(&format!("risk:{user}:{contract}")).await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn margin_quote(
        &self,
        user: UserId,
        contract: ContractId,
        side: OrderSide,
        price: Fixed,
        volume: Fixed,
        reduce_only: bool,
        margin_mode: MarginMode,
        leverage: u32,
        now_ms: u64,
    ) -> Result<OptionMarginQuote, ClientError> {
        let side = match side {
            OrderSide::Buy => "buy",
            OrderSide::Sell => "sell",
        };
        let margin_mode = match margin_mode {
            MarginMode::Standard => "standard",
            MarginMode::MarketMaker => "market_maker",
        };
        let value = self
            .read_json(&format!(
                "margin_quote:{user}:{contract}:{side}:{price}:{volume}:{reduce_only}:{margin_mode}:{leverage}:{now_ms}"
            ))
            .await?;
        serde_json::from_value(value).map_err(|error| ClientError::Decode(format!("{error:?}")))
    }

    pub async fn settlement(
        &self,
        contract: ContractId,
    ) -> Result<Option<ExpirySettlement>, ClientError> {
        let value = self.read_json(&format!("settlement:{contract}")).await?;
        if value.is_null() {
            return Ok(None);
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|error| ClientError::Decode(format!("{error:?}")))
    }

    pub async fn settlement_record(
        &self,
        contract: ContractId,
        user: UserId,
    ) -> Result<Option<OptionSettlement>, ClientError> {
        let value = self
            .read_json(&format!("settlement:{contract}:{user}"))
            .await?;
        if value.is_null() {
            return Ok(None);
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|error| ClientError::Decode(format!("{error:?}")))
    }

    pub async fn settlements_for_user(
        &self,
        user: UserId,
    ) -> Result<Vec<OptionSettlement>, ClientError> {
        let value = self.read_json(&format!("settlements:{user}")).await?;
        serde_json::from_value(value).map_err(|error| ClientError::Decode(format!("{error:?}")))
    }

    pub async fn contracts(&self) -> Result<Vec<OptionContractSpec>, ClientError> {
        self.read_postcard("contracts").await
    }

    pub async fn contract_risks(&self) -> Result<Vec<OptionRiskView>, ClientError> {
        self.read_postcard("contract_risks").await
    }

    pub async fn contract_risk(
        &self,
        contract: ContractId,
    ) -> Result<Option<OptionRiskView>, ClientError> {
        self.read_postcard(&format!("contract_risk:{contract}"))
            .await
    }

    pub async fn insurance(&self, pool: u32) -> Result<Option<InsuranceFund>, ClientError> {
        let value = self.read_json(&format!("insurance:{pool}")).await?;
        if value.is_null() {
            return Ok(None);
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|error| ClientError::Decode(format!("{error:?}")))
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

    pub async fn place_intent(
        &self,
        command: OptionCommand,
    ) -> Result<OptionResponse, ClientError> {
        self.submit(&command).await
    }

    pub async fn bind(
        &self,
        order_id: OrderId,
        engine_id: u64,
        engine_sequence: u64,
    ) -> Result<OptionResponse, ClientError> {
        self.submit(&OptionCommand::BindOptionOrder {
            order_id,
            engine_id,
            engine_sequence,
        })
        .await
    }

    pub async fn reject(&self, order_id: OrderId) -> Result<OptionResponse, ClientError> {
        self.submit(&OptionCommand::RejectOptionOrder { order_id })
            .await
    }

    pub async fn cancel_intent(&self, order_id: OrderId) -> Result<OptionResponse, ClientError> {
        self.submit(&OptionCommand::CancelOptionIntent { order_id })
            .await
    }

    pub async fn amend_intent(
        &self,
        order_id: OrderId,
        new_price: Fixed,
        new_volume: Fixed,
        now_ms: u64,
    ) -> Result<OptionResponse, ClientError> {
        self.submit(&OptionCommand::AmendOptionIntent {
            order_id,
            new_price,
            new_volume,
            now_ms,
        })
        .await
    }

    pub async fn confirm_amend(&self, order_id: OrderId) -> Result<OptionResponse, ClientError> {
        self.submit(&OptionCommand::ConfirmAmend { order_id }).await
    }

    pub async fn reject_amend(&self, order_id: OrderId) -> Result<OptionResponse, ClientError> {
        self.submit(&OptionCommand::RejectAmend { order_id }).await
    }

    pub async fn cancel_order(&self, order_id: OrderId) -> Result<OptionResponse, ClientError> {
        self.submit(&OptionCommand::CancelOptionOrder { order_id })
            .await
    }

    pub async fn apply_events(
        &self,
        target: TargetId,
        engine_id: u64,
        events: std::sync::Arc<Vec<crate::types::OptionEvent>>,
    ) -> Result<OptionResponse, ClientError> {
        self.submit(&OptionCommand::ApplyOptionEvents {
            target,
            engine_id,
            events,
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
    ) -> Result<OptionResponse, ClientError> {
        self.submit(&OptionCommand::BeginBridgeTransfer {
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
    ) -> Result<OptionResponse, ClientError> {
        self.submit(&OptionCommand::AdvanceBridgeTransfer {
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
    ) -> Result<OptionResponse, ClientError> {
        self.submit(&OptionCommand::FailBridgeTransfer {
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
    ) -> Result<OptionResponse, ClientError> {
        self.submit(&OptionCommand::SetBridgeBacking {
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
            .map_err(|error| ClientError::Decode(format!("{error:?}")))?;
        view.into_transfer()
            .map(Some)
            .map_err(|error| ClientError::Decode(format!("{error:?}")))
    }

    pub async fn pending_bridge_transfers(
        &self,
        limit: usize,
    ) -> Result<Vec<BridgeTransfer>, ClientError> {
        let value = self.read_json(&format!("bridges:pending:{limit}")).await?;
        let views: Vec<BridgeTransferView> = serde_json::from_value(value)
            .map_err(|error| ClientError::Decode(format!("{error:?}")))?;
        views
            .into_iter()
            .map(BridgeTransferView::into_transfer)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| ClientError::Decode(format!("{error:?}")))
    }

    pub async fn bridge_transfers(
        &self,
        state: &str,
        limit: usize,
    ) -> Result<Vec<BridgeTransfer>, ClientError> {
        let value = self.read_json(&format!("bridges:{state}:{limit}")).await?;
        let views: Vec<BridgeTransferView> = serde_json::from_value(value)
            .map_err(|error| ClientError::Decode(format!("{error:?}")))?;
        views
            .into_iter()
            .map(BridgeTransferView::into_transfer)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| ClientError::Decode(format!("{error:?}")))
    }

    /// Newest-first collateral bridge transfers for one user.
    pub async fn bridge_transfers_for_user(
        &self,
        user: UserId,
        limit: usize,
    ) -> Result<Vec<BridgeTransfer>, ClientError> {
        let value = self
            .read_json(&format!("bridges:user:{user}:{}", limit.clamp(1, 4096)))
            .await?;
        let views: Vec<BridgeTransferView> = serde_json::from_value(value)
            .map_err(|error| ClientError::Decode(error.to_string()))?;
        views
            .into_iter()
            .map(BridgeTransferView::into_transfer)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| ClientError::Decode(format!("{error:?}")))
    }

    pub async fn bridge_stats(&self) -> Result<BridgeStats, ClientError> {
        let value = self.read_json("bridge_stats").await?;
        serde_json::from_value(value).map_err(|error| ClientError::Decode(format!("{error:?}")))
    }

    pub async fn bridge_liability(&self, asset: AssetId) -> Result<Fixed, ClientError> {
        let value = self.read_json(&format!("bridge_liability:{asset}")).await?;
        serde_json::from_value(value).map_err(|error| ClientError::Decode(format!("{error:?}")))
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
            .map_err(|error| ClientError::Decode(format!("{error:?}")))
    }

    pub async fn set_target_status(
        &self,
        target: TargetId,
        close_only: bool,
        reason: &str,
    ) -> Result<OptionResponse, ClientError> {
        self.submit(&OptionCommand::SetTargetStatus {
            target,
            close_only,
            reason: reason.to_string(),
        })
        .await
    }

    /// Administrative chain close: cancel all working orders, settle open
    /// positions at `settlement_price` (zero uses the fresh replicated
    /// underlying checkpoint), release holds/margin and delist the contract.
    pub async fn admin_close_contract(
        &self,
        contract: ContractId,
        settlement_price: Fixed,
        now_ms: u64,
        reason: &str,
    ) -> Result<OptionResponse, ClientError> {
        self.submit(&OptionCommand::AdminCloseContract {
            contract,
            settlement_price,
            now_ms,
            reason: reason.to_string(),
        })
        .await
    }

    /// Correct a non-terminal contract's session schedule in place.
    pub async fn reschedule_contract(
        &self,
        contract: ContractId,
        expiry_ts: u64,
        last_trade_ts: u64,
        settlement_ts: u64,
    ) -> Result<OptionResponse, ClientError> {
        self.submit(&OptionCommand::RescheduleContract {
            contract,
            expiry_ts,
            last_trade_ts,
            settlement_ts,
        })
        .await
    }

    pub async fn fund_insurance(
        &self,
        transfer_id: crate::types::TransferId,
        pool: u32,
        asset: crate::types::AssetId,
        amount: Fixed,
    ) -> Result<OptionResponse, ClientError> {
        self.submit(&OptionCommand::FundInsurance {
            transfer_id,
            pool,
            asset,
            amount,
        })
        .await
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
            .map_err(|error| ClientError::Decode(format!("{error:?}")))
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
            OptionLedgerClient::leader_hint(&status),
            (Some(7), Some("127.0.0.1:27107".to_string()))
        );
        assert!(OptionLedgerClient::is_not_leader(&status));
        assert!(OptionLedgerClient::is_transport(
            &tonic::Status::unavailable("transport")
        ));
    }

    #[test]
    fn empty_member_set_is_rejected() {
        assert!(OptionLedgerClient::connect_lazy_uris(&[]).is_err());
    }
}
