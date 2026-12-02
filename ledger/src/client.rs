//! Minimal internal ledger gRPC client.

use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::RwLock;
use tonic::transport::Channel;
use tonic::transport::Endpoint;

use crate::api::pb::AccountRequest;
use crate::api::pb::AddLearnerRequest;
use crate::api::pb::ChangeMembershipRequest;
use crate::api::pb::CursorRequest;
use crate::api::pb::InitRequest;
use crate::api::pb::Member;
use crate::api::pb::OrderRequest;
use crate::api::pb::OutboxClaimRequest;
use crate::api::pb::OutboxRequest;
use crate::api::pb::SequenceRequest;
use crate::api::pb::SubmitRequest;
use crate::api::pb::TransferLeaderRequest;
use crate::api::pb::ledger_api_client::LedgerApiClient;
use crate::network::grpc::MAX_MESSAGE_SIZE;
use crate::types::AccountView;
use crate::types::LedgerCommand;
use crate::types::LedgerResponse;
use crate::types::OrderId;
use crate::types::OrderView;
use crate::types::OutboxRecord;
use crate::wire::WireError;
use crate::wire::decode_command;
use crate::wire::decode_response;
use crate::wire::decode_value;
use crate::wire::encode_command;
use crate::wire::encode_value;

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

/// A leader-aware client. The configured endpoint is a Service or a single
/// node; a follower's `not leader` status carries the leader's API address and
/// the client re-dials it once, caching the leader for subsequent calls.
pub struct LedgerClient {
    inner: LedgerApiClient<Channel>,
    leader: Arc<RwLock<Option<LeaderClient>>>,
    encode_buffer: Vec<u8>,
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
        let endpoint = endpoint(uri)?.timeout(Duration::from_secs(5));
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
        let endpoint = endpoint(uri)?.timeout(Duration::from_secs(5));
        Ok(Self::from_channel(endpoint.connect_lazy()))
    }

    fn from_channel(channel: Channel) -> Self {
        Self {
            inner: api_client(channel),
            leader: Arc::new(RwLock::new(None)),
            encode_buffer: Vec::with_capacity(64),
        }
    }

    pub async fn submit(&mut self, command: &LedgerCommand) -> Result<LedgerResponse, ClientError> {
        encode_command(command, &mut self.encode_buffer)?;
        let payload = self.encode_buffer.clone();
        self.submit_payload(&payload).await
    }

    /// Submits a command through a cloned tonic client. Unlike [`Self::submit`],
    /// this takes `&self`, so one BFF can issue concurrent requests without a
    /// process-wide mutex. The small command buffer is allocated per call.
    pub async fn submit_shared(
        &self,
        command: &LedgerCommand,
    ) -> Result<LedgerResponse, ClientError> {
        let mut buffer = Vec::with_capacity(64);
        encode_command(command, &mut buffer)?;
        self.submit_payload(&buffer).await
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

    /// Sends one encoded command, following one leader hint when the serving
    /// node is a follower. The cache makes subsequent writes go straight to the
    /// leader; a leader change clears it on the next redirect.
    async fn submit_payload(&self, payload: &[u8]) -> Result<LedgerResponse, ClientError> {
        if let Some(mut client) = self.cached_leader().await {
            match client
                .submit(SubmitRequest {
                    command: payload.to_vec(),
                })
                .await
            {
                Ok(response) => {
                    return decode_response(&response.into_inner().response)
                        .map_err(ClientError::Wire);
                }
                Err(status) => {
                    let follow = Self::is_not_leader(&status);
                    self.clear_leader().await;
                    if !follow && status.code() != tonic::Code::Unavailable {
                        return Err(ClientError::Status(status));
                    }
                }
            }
        }

        let mut base = self.inner.clone();
        match base
            .submit(SubmitRequest {
                command: payload.to_vec(),
            })
            .await
        {
            Ok(response) => {
                decode_response(&response.into_inner().response).map_err(ClientError::Wire)
            }
            Err(status) => {
                if !Self::is_not_leader(&status) {
                    return Err(ClientError::Status(status));
                }
                let Some(addr) = Self::leader_hint(&status).1 else {
                    return Err(ClientError::Status(status));
                };
                let endpoint = endpoint(&addr)?.timeout(Duration::from_secs(5));
                let mut client = api_client(endpoint.connect_lazy());
                let response = client
                    .submit(SubmitRequest {
                        command: payload.to_vec(),
                    })
                    .await?;
                let decoded =
                    decode_response(&response.into_inner().response).map_err(ClientError::Wire)?;
                *self.leader.write().await = Some(LeaderClient { client });
                Ok(decoded)
            }
        }
    }

    async fn read_client(&self) -> LedgerApiClient<Channel> {
        self.cached_leader()
            .await
            .unwrap_or_else(|| self.inner.clone())
    }

    pub async fn account(&mut self, user: u64, asset: u32) -> Result<AccountView, ClientError> {
        self.account_shared(user, asset).await
    }

    /// Shared-client variant for concurrent balance reads. The BFF polls the
    /// terminal's base/quote balances without taking a process-wide mutex.
    pub async fn account_shared(&self, user: u64, asset: u32) -> Result<AccountView, ClientError> {
        let mut inner = self.read_client().await;
        let response = inner
            .get_account(AccountRequest {
                user,
                asset,
                min_seq: 0,
            })
            .await?;
        decode_value(&response.into_inner().payload).map_err(ClientError::Wire)
    }

    /// Reads an account with a read-your-writes barrier. A lagging follower
    /// returns the leader hint and the call retries on the leader.
    pub async fn account_with_min_seq(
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
        if let Some(mut client) = self.cached_leader().await {
            match client.get_account(request).await {
                Ok(response) => {
                    return decode_value(&response.into_inner().payload).map_err(ClientError::Wire);
                }
                Err(status) => {
                    let follow = Self::is_not_leader(&status);
                    self.clear_leader().await;
                    if !follow && status.code() != tonic::Code::Unavailable {
                        return Err(ClientError::Status(status));
                    }
                }
            }
        }

        let mut base = self.inner.clone();
        match base.get_account(request).await {
            Ok(response) => decode_value(&response.into_inner().payload).map_err(ClientError::Wire),
            Err(status) => {
                let mut leader = self.redirect_leader(status).await?;
                let response = leader.get_account(request).await?;
                let view =
                    decode_value(&response.into_inner().payload).map_err(ClientError::Wire)?;
                *self.leader.write().await = Some(LeaderClient { client: leader });
                Ok(view)
            }
        }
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
        let mut inner = self.read_client().await;
        let response = inner
            .get_order_by_sequence(SequenceRequest { target, sequence })
            .await?;
        decode_value(&response.into_inner().payload).map_err(ClientError::Wire)
    }

    pub async fn cursor(
        &mut self,
        target: u64,
        engine_id: u64,
    ) -> Result<Option<matchengine_raft::match_result::EventId>, ClientError> {
        let mut inner = self.read_client().await;
        let response = inner
            .get_cursor(CursorRequest {
                target,
                engine: engine_id,
            })
            .await?;
        decode_value(&response.into_inner().payload).map_err(ClientError::Wire)
    }

    pub async fn order(&mut self, order_id: OrderId) -> Result<Option<OrderView>, ClientError> {
        self.order_shared(order_id).await
    }

    /// Shared-client variant for concurrent BFF status reads.
    pub async fn order_shared(&self, order_id: OrderId) -> Result<Option<OrderView>, ClientError> {
        let mut buffer = Vec::with_capacity(16);
        encode_value(&order_id, &mut buffer)?;
        let mut inner = self.read_client().await;
        let response = inner.get_order(OrderRequest { order_id: buffer }).await?;
        decode_value(&response.into_inner().payload).map_err(ClientError::Wire)
    }

    pub async fn pending_outbox(&mut self, limit: u32) -> Result<Vec<OutboxRecord>, ClientError> {
        let mut inner = self.read_client().await;
        let response = inner.pending_outbox(OutboxRequest { limit }).await?;
        decode_value(&response.into_inner().payload).map_err(ClientError::Wire)
    }

    /// Claims one page of pending outbox records for this dispatcher. Claims
    /// are leader-only and advisory; the client follows one leader hint.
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
                    return decode_value(&response.into_inner().payload).map_err(ClientError::Wire);
                }
                Err(status) => {
                    let follow = Self::is_not_leader(&status);
                    self.clear_leader().await;
                    if !follow && status.code() != tonic::Code::Unavailable {
                        return Err(ClientError::Status(status));
                    }
                }
            }
        }

        let mut base = self.inner.clone();
        match base.claim_outbox(request.clone()).await {
            Ok(response) => decode_value(&response.into_inner().payload).map_err(ClientError::Wire),
            Err(status) => {
                let mut leader = self.redirect_leader(status).await?;
                let response = leader.claim_outbox(request).await?;
                let records =
                    decode_value(&response.into_inner().payload).map_err(ClientError::Wire)?;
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
        if !Self::is_not_leader(&status) {
            return Err(ClientError::Status(status));
        }
        let Some(addr) = Self::leader_hint(&status).1 else {
            return Err(ClientError::Status(status));
        };
        let endpoint = endpoint(&addr)?.timeout(Duration::from_secs(5));
        Ok(api_client(endpoint.connect_lazy()))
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
    let uri = uri.trim();
    let uri = if uri.starts_with("http://") || uri.starts_with("https://") {
        uri.to_string()
    } else {
        format!("http://{uri}")
    };
    Endpoint::from_shared(uri).map_err(|error| ClientError::Transport(error.to_string()))
}

/// Re-exported for callers that build commands from a wire payload.
pub fn command_from_wire(bytes: &[u8]) -> Result<LedgerCommand, WireError> {
    decode_command(bytes)
}
