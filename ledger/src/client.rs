//! Minimal internal ledger gRPC client.

use std::fmt;
use std::net::SocketAddr;

use tonic::transport::Channel;
use tonic::transport::Endpoint;

use crate::api::pb::AccountRequest;
use crate::api::pb::CursorRequest;
use crate::api::pb::OrderRequest;
use crate::api::pb::OutboxRequest;
use crate::api::pb::SequenceRequest;
use crate::api::pb::SubmitRequest;
use crate::api::pb::ledger_api_client::LedgerApiClient;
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

/// A leader-aware client is a later slice; this client connects to one node
/// and surfaces the `leader-id`/`leader-addr` metadata on a redirect.
pub struct LedgerClient {
    inner: LedgerApiClient<Channel>,
    encode_buffer: Vec<u8>,
}

impl LedgerClient {
    pub async fn connect(addr: SocketAddr) -> Result<Self, ClientError> {
        let endpoint = Endpoint::from_shared(format!("http://{addr}"))
            .map_err(|error| ClientError::Transport(error.to_string()))?;
        let channel = endpoint
            .connect()
            .await
            .map_err(|error| ClientError::Transport(error.to_string()))?;
        Ok(Self {
            inner: LedgerApiClient::new(channel),
            encode_buffer: Vec::with_capacity(64),
        })
    }

    pub async fn submit(&mut self, command: &LedgerCommand) -> Result<LedgerResponse, ClientError> {
        encode_command(command, &mut self.encode_buffer)?;
        let response = self
            .inner
            .submit(SubmitRequest {
                command: self.encode_buffer.clone(),
            })
            .await?;
        decode_response(&response.into_inner().response).map_err(ClientError::Wire)
    }

    pub async fn account(&mut self, user: u64, asset: u32) -> Result<AccountView, ClientError> {
        let response = self
            .inner
            .get_account(AccountRequest { user, asset })
            .await?;
        decode_value(&response.into_inner().payload).map_err(ClientError::Wire)
    }

    pub async fn order_by_sequence(
        &mut self,
        target: u64,
        sequence: u64,
    ) -> Result<Option<OrderView>, ClientError> {
        let response = self
            .inner
            .get_order_by_sequence(SequenceRequest { target, sequence })
            .await?;
        decode_value(&response.into_inner().payload).map_err(ClientError::Wire)
    }

    pub async fn cursor(
        &mut self,
        target: u64,
        engine_id: u64,
    ) -> Result<Option<matchengine_raft::match_result::EventId>, ClientError> {
        let response = self
            .inner
            .get_cursor(CursorRequest {
                target,
                engine: engine_id,
            })
            .await?;
        decode_value(&response.into_inner().payload).map_err(ClientError::Wire)
    }

    pub async fn order(&mut self, order_id: OrderId) -> Result<Option<OrderView>, ClientError> {
        encode_value(&order_id, &mut self.encode_buffer)?;
        let response = self
            .inner
            .get_order(OrderRequest {
                order_id: self.encode_buffer.clone(),
            })
            .await?;
        decode_value(&response.into_inner().payload).map_err(ClientError::Wire)
    }

    pub async fn pending_outbox(&mut self, limit: u32) -> Result<Vec<OutboxRecord>, ClientError> {
        let response = self.inner.pending_outbox(OutboxRequest { limit }).await?;
        decode_value(&response.into_inner().payload).map_err(ClientError::Wire)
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

/// Re-exported for callers that build commands from a wire payload.
pub fn command_from_wire(bytes: &[u8]) -> Result<LedgerCommand, WireError> {
    decode_command(bytes)
}
