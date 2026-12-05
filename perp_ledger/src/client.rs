//! Minimal perp-ledger gRPC client.
//!
//! Writes are versioned postcard commands; the small read surface is the
//! `Read` JSON key API plus the typed `GetAccount`/`GetOrder` RPCs. This is the
//! BFF-facing client; a leader-aware dispatcher client can grow from it later.

use std::fmt;
use std::time::Duration;

use tonic::transport::Channel;
use tonic::transport::Endpoint;

use crate::api::pb::AccountRequest;
use crate::api::pb::CursorRequest;
use crate::api::pb::OrderRequest;
use crate::api::pb::OutboxRequest;
use crate::api::pb::ReadRequest;
use crate::api::pb::SequenceRequest;
use crate::api::pb::SubmitBatchRequest;
use crate::api::pb::SubmitRequest;
use crate::api::pb::ledger_api_client::LedgerApiClient;
use crate::network::grpc::MAX_MESSAGE_SIZE;
use crate::types::AccountView;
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
use crate::types::UserId;
use crate::wire::WireError;
use crate::wire::decode_response;
use crate::wire::decode_value;
use crate::wire::encode_command;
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

/// Lazy perp-ledger client. The first RPC opens the channel.
#[derive(Clone)]
pub struct PerpLedgerClient {
    inner: LedgerApiClient<Channel>,
}

impl PerpLedgerClient {
    pub fn connect_lazy_uri(uri: &str) -> Result<Self, ClientError> {
        let uri = uri.trim();
        let uri = if uri.contains("://") {
            uri.to_string()
        } else {
            format!("http://{uri}")
        };
        let endpoint = Endpoint::from_shared(uri)
            .map_err(|error| ClientError::Transport(error.to_string()))?
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(5))
            .tcp_nodelay(true)
            .connect_lazy();
        Ok(Self {
            inner: LedgerApiClient::new(endpoint)
                .max_decoding_message_size(MAX_MESSAGE_SIZE)
                .max_encoding_message_size(MAX_MESSAGE_SIZE),
        })
    }

    pub async fn submit(&self, command: &PerpCommand) -> Result<PerpResponse, ClientError> {
        let mut buffer = Vec::with_capacity(64);
        encode_command(command, &mut buffer)?;
        let response = self
            .inner
            .clone()
            .submit(SubmitRequest { command: buffer })
            .await?
            .into_inner();
        decode_response(&response.response).map_err(ClientError::Wire)
    }

    pub async fn submit_batch(
        &self,
        commands: &[PerpCommand],
    ) -> Result<Vec<PerpResponse>, ClientError> {
        let mut payloads = Vec::with_capacity(commands.len());
        for command in commands {
            let mut buffer = Vec::with_capacity(64);
            encode_command(command, &mut buffer)?;
            payloads.push(buffer);
        }
        let response = self
            .inner
            .clone()
            .submit_batch(SubmitBatchRequest { commands: payloads })
            .await?
            .into_inner();
        response
            .responses
            .iter()
            .map(|bytes| decode_response(bytes).map_err(ClientError::Wire))
            .collect()
    }

    pub async fn account(&self, user: UserId, asset: u32) -> Result<AccountView, ClientError> {
        let response = self
            .inner
            .clone()
            .get_account(AccountRequest {
                user,
                asset,
                min_seq: 0,
            })
            .await?
            .into_inner();
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    pub async fn order(&self, order_id: OrderId) -> Result<Option<OrderView>, ClientError> {
        let mut bytes = Vec::with_capacity(16);
        crate::wire::encode_value(&order_id, &mut bytes)?;
        let response = self
            .inner
            .clone()
            .get_order(OrderRequest {
                order_id: bytes,
                min_seq: 0,
                leader_only: false,
            })
            .await?
            .into_inner();
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    pub async fn order_by_sequence(
        &self,
        target: TargetId,
        sequence: u64,
    ) -> Result<Option<OrderView>, ClientError> {
        let response = self
            .inner
            .clone()
            .get_order_by_sequence(SequenceRequest {
                target,
                sequence,
                min_seq: 0,
                leader_only: false,
            })
            .await?
            .into_inner();
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    pub async fn pending_outbox(&self, limit: usize) -> Result<Vec<OutboxRecord>, ClientError> {
        let response = self
            .inner
            .clone()
            .pending_outbox(OutboxRequest {
                limit: limit.clamp(1, 4096) as u32,
                min_seq: 0,
            })
            .await?
            .into_inner();
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    pub async fn cursor(
        &self,
        target: TargetId,
        engine_id: u64,
    ) -> Result<Option<EventId>, ClientError> {
        let response = self
            .inner
            .clone()
            .get_cursor(CursorRequest {
                target,
                engine: engine_id,
                min_seq: 0,
            })
            .await?
            .into_inner();
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    pub async fn read_json(&self, key: &str) -> Result<serde_json::Value, ClientError> {
        let response = self
            .inner
            .clone()
            .read(ReadRequest {
                key: key.to_string(),
                min_seq: 0,
            })
            .await?
            .into_inner();
        serde_json::from_slice(&response.payload)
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
            .inner
            .clone()
            .claim_outbox(crate::api::pb::OutboxClaimRequest {
                worker,
                now_ms,
                lease_ms,
                limit,
                targets: targets.to_vec(),
            })
            .await?
            .into_inner();
        decode_value(&response.payload).map_err(ClientError::Wire)
    }

    pub async fn place_intent(&self, command: PerpCommand) -> Result<PerpResponse, ClientError> {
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

    pub async fn cancel_order(&self, order_id: OrderId) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::CancelPerpOrder { order_id })
            .await
    }

    pub async fn apply_events(
        &self,
        target: TargetId,
        engine_id: u64,
        events: Vec<crate::types::PerpEvent>,
    ) -> Result<PerpResponse, ClientError> {
        self.submit(&PerpCommand::ApplyPerpEvents {
            target,
            engine_id,
            events,
        })
        .await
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
