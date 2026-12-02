//! Outbox dispatcher for order intents.
//!
//! The BFF has an inline dispatcher for latency; this worker is the recovery
//! path when the BFF dies after `PlaceIntent`, `CancelIntent` or `AmendIntent`.
//! It reads committed `PendingOutbox` records, rebuilds the original engine
//! order from the intent payload, calls the gRPC `MatchEngineApi` with a
//! deterministic client id and appends `BindOrder`/`RejectOrder` or the amend
//! confirmation.
//!
//! Duplicate dispatchers are safe: the engine dedupes by the deterministic
//! client/request id and the ledger dedupes binds, rejects and confirms.

use std::collections::HashMap;
use std::fmt;
use std::time::Duration;
use std::time::Instant;

use matchengine_raft::network::grpc::MAX_MESSAGE_SIZE;
use matchengine_raft::network::grpc::app::EngineWriteResult;
use matchengine_raft::network::grpc::app::decode_engine_write_result;
use matchengine_raft::network::grpc::pb::WriteCommand;
use matchengine_raft::network::grpc::pb::match_engine_api_client::MatchEngineApiClient;
use matchengine_raft::network::raft_addr_from_http;
use matchengine_raft::store::MatchEngineRequest;
use tokio::time::sleep;
use tonic::transport::Channel;
use tonic::transport::Endpoint;
use tracing::warn;

use crate::client::ClientError;
use crate::client::LedgerClient;
use crate::types::LedgerCommand;
use crate::types::OrderIntent;
use crate::types::OutboxKind;
use crate::types::OutboxRecord;

const RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// One engine address for a ledger target.
#[derive(Debug, Clone)]
pub struct EngineTarget {
    /// Engine HTTP/member address; the gRPC port is derived as port + 1000.
    pub http_addr: String,
    /// Raft node id used by the engine client idempotency namespace.
    pub engine_id: u64,
}

pub struct TargetClient {
    target: EngineTarget,
    grpc_addr: String,
    client: MatchEngineApiClient<Channel>,
}

impl TargetClient {
    pub fn new(target: EngineTarget) -> Result<Self, DispatchError> {
        let grpc_addr = raft_addr_from_http(&target.http_addr)
            .map_err(|error| DispatchError::Config(error.to_string()))?;
        let endpoint = Endpoint::from_shared(format!("http://{grpc_addr}"))
            .map_err(|error| DispatchError::Config(error.to_string()))?
            .timeout(RPC_TIMEOUT)
            .connect_timeout(RPC_TIMEOUT);
        Ok(Self {
            target,
            grpc_addr,
            client: MatchEngineApiClient::new(endpoint.connect_lazy())
                .max_decoding_message_size(MAX_MESSAGE_SIZE)
                .max_encoding_message_size(MAX_MESSAGE_SIZE),
        })
    }

    fn set_http_addr(&mut self, http_addr: String) -> Result<(), DispatchError> {
        let grpc_addr = raft_addr_from_http(&http_addr)
            .map_err(|error| DispatchError::Config(error.to_string()))?;
        let endpoint = Endpoint::from_shared(format!("http://{grpc_addr}"))
            .map_err(|error| DispatchError::Config(error.to_string()))?
            .timeout(RPC_TIMEOUT)
            .connect_timeout(RPC_TIMEOUT);
        self.target.http_addr = http_addr;
        self.grpc_addr = grpc_addr;
        self.client = MatchEngineApiClient::new(endpoint.connect_lazy())
            .max_decoding_message_size(MAX_MESSAGE_SIZE)
            .max_encoding_message_size(MAX_MESSAGE_SIZE);
        Ok(())
    }

    pub async fn write(
        &mut self,
        request: &MatchEngineRequest,
    ) -> Result<EngineWriteResult, DispatchError> {
        let payload = postcard::to_allocvec(request)
            .map_err(|error| DispatchError::Config(error.to_string()))?;
        for _ in 0..3 {
            let mut client = self.client.clone();
            match tokio::time::timeout(
                RPC_TIMEOUT,
                client.write(WriteCommand {
                    request: payload.clone(),
                }),
            )
            .await
            {
                Ok(Ok(response)) => {
                    return decode_engine_write_result(&response.into_inner().response)
                        .map_err(|error| DispatchError::Unknown(error.to_string()));
                }
                Ok(Err(status)) => {
                    if let Some(addr) = leader_addr(&status) {
                        self.set_http_addr(addr)?;
                        continue;
                    }
                    if matches!(
                        status.code(),
                        tonic::Code::Unavailable
                            | tonic::Code::FailedPrecondition
                            | tonic::Code::DeadlineExceeded
                    ) {
                        continue;
                    }
                    return Err(if status.code() == tonic::Code::InvalidArgument {
                        DispatchError::Definite(status.message().to_string())
                    } else {
                        DispatchError::Unknown(status.message().to_string())
                    });
                }
                Err(_) => return Err(DispatchError::Unknown("engine write timed out".to_string())),
            }
        }
        Err(DispatchError::Unknown(format!(
            "engine target {} did not accept the write",
            self.grpc_addr
        )))
    }
}

fn leader_addr(status: &tonic::Status) -> Option<String> {
    status
        .metadata()
        .get("leader-addr")
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DispatchStats {
    pub scanned: u64,
    pub submitted: u64,
    pub cancelled: u64,
    pub amended: u64,
    pub rejected: u64,
    pub failures: u64,
}

pub struct Dispatcher {
    ledger: LedgerClient,
    targets: HashMap<u64, TargetClient>,
    page_limit: u32,
    idle: Duration,
    last_attempt: HashMap<(u128, OutboxKind), Instant>,
    stats: DispatchStats,
}

impl Dispatcher {
    pub fn new(
        ledger: LedgerClient,
        targets: HashMap<u64, EngineTarget>,
        page_limit: u32,
        idle: Duration,
    ) -> Result<Self, DispatchError> {
        let mut clients = HashMap::with_capacity(targets.len());
        for (target, config) in targets {
            clients.insert(target, TargetClient::new(config)?);
        }
        Ok(Self {
            ledger,
            targets: clients,
            page_limit,
            idle,
            last_attempt: HashMap::new(),
            stats: DispatchStats::default(),
        })
    }

    pub fn stats(&self) -> DispatchStats {
        self.stats
    }

    /// Claims one page of pending outbox records and dispatches them.
    pub async fn run_once(&mut self) -> Result<usize, DispatchError> {
        let records = self
            .ledger
            .pending_outbox(self.page_limit)
            .await
            .map_err(ledger_error)?;
        let scanned = records.len();
        for record in records {
            let key = (record.order_id, record.kind);
            if let Some(last) = self.last_attempt.get(&key)
                && last.elapsed() < Duration::from_secs(1)
            {
                continue;
            }
            self.last_attempt.insert(key, Instant::now());
            if let Err(error) = self.dispatch(record).await {
                self.stats.failures = self.stats.failures.saturating_add(1);
                warn!(
                    ?error,
                    order = record.order_id,
                    "ledger outbox dispatch failed"
                );
            }
        }
        self.stats.scanned = self.stats.scanned.saturating_add(scanned as u64);
        Ok(scanned)
    }

    async fn dispatch(&mut self, record: OutboxRecord) -> Result<(), DispatchError> {
        let Some(view) = self
            .ledger
            .order(record.order_id)
            .await
            .map_err(ledger_error)?
        else {
            return Ok(());
        };
        let intent = view.order;
        if intent.state.is_terminal() {
            return Ok(());
        }
        let mut target = self.targets.remove(&intent.target).ok_or_else(|| {
            DispatchError::Config(format!(
                "no engine mapping for ledger target {}",
                intent.target
            ))
        })?;
        let result = match record.kind {
            OutboxKind::Submit => self.submit(&mut target, intent).await,
            OutboxKind::Cancel => self.cancel(&mut target, intent).await,
            OutboxKind::Amend => self.amend(&mut target, intent).await,
        };
        self.targets.insert(intent.target, target);
        result
    }

    async fn submit(
        &mut self,
        target: &mut TargetClient,
        intent: OrderIntent,
    ) -> Result<(), DispatchError> {
        let request = MatchEngineRequest::Place {
            order: intent.engine_order,
            client_order_id: Some(format!("intent:{}", intent.id)),
        };
        match target.write(&request).await {
            Ok(result) => {
                if let Some(sequence) = result.response.sequence {
                    let _ = self
                        .ledger
                        .submit(&LedgerCommand::BindOrder {
                            order_id: intent.id,
                            engine_id: target.target.engine_id,
                            engine_sequence: sequence,
                        })
                        .await;
                }
                if result.response.error.is_some() {
                    let _ = self
                        .ledger
                        .submit(&LedgerCommand::RejectOrder {
                            order_id: intent.id,
                        })
                        .await;
                    self.stats.rejected = self.stats.rejected.saturating_add(1);
                } else {
                    self.stats.submitted = self.stats.submitted.saturating_add(1);
                }
                Ok(())
            }
            Err(DispatchError::Definite(_)) => {
                let _ = self
                    .ledger
                    .submit(&LedgerCommand::RejectOrder {
                        order_id: intent.id,
                    })
                    .await;
                self.stats.rejected = self.stats.rejected.saturating_add(1);
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    async fn cancel(
        &mut self,
        target: &mut TargetClient,
        intent: OrderIntent,
    ) -> Result<(), DispatchError> {
        let mut order = intent.engine_order;
        order.sequence = intent.engine_sequence.unwrap_or(0);
        order.price = intent.price;
        let request = MatchEngineRequest::Cancel {
            order,
            client_request_id: Some(format!("cancel:{}", intent.id)),
        };
        match target.write(&request).await {
            Ok(result) if result.response.error.is_none() => {
                self.stats.cancelled = self.stats.cancelled.saturating_add(1);
                Ok(())
            }
            Ok(_) => Ok(()),
            Err(DispatchError::Definite(_)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    async fn amend(
        &mut self,
        target: &mut TargetClient,
        intent: OrderIntent,
    ) -> Result<(), DispatchError> {
        let Some(pending) = intent.pending_amend else {
            return Ok(());
        };
        let mut order = intent.engine_order;
        order.sequence = intent.engine_sequence.unwrap_or(0);
        order.price = intent.price;
        let request = MatchEngineRequest::Amend {
            order,
            price: Some(pending.new_price),
            volume: Some(pending.new_volume),
            client_request_id: Some(format!("amend:{}", intent.id)),
        };
        match target.write(&request).await {
            Ok(result) => {
                if result.response.error.is_some() {
                    let _ = self
                        .ledger
                        .submit(&LedgerCommand::RejectAmend {
                            order_id: intent.id,
                        })
                        .await;
                    self.stats.rejected = self.stats.rejected.saturating_add(1);
                } else {
                    let _ = self
                        .ledger
                        .submit(&LedgerCommand::ConfirmAmend {
                            order_id: intent.id,
                        })
                        .await;
                    if let Some(sequence) = result.response.sequence
                        && intent.engine_sequence != Some(sequence)
                    {
                        let _ = self
                            .ledger
                            .submit(&LedgerCommand::BindOrder {
                                order_id: intent.id,
                                engine_id: target.target.engine_id,
                                engine_sequence: sequence,
                            })
                            .await;
                    }
                    self.stats.amended = self.stats.amended.saturating_add(1);
                }
                Ok(())
            }
            Err(DispatchError::Definite(_)) => {
                let _ = self
                    .ledger
                    .submit(&LedgerCommand::RejectAmend {
                        order_id: intent.id,
                    })
                    .await;
                self.stats.rejected = self.stats.rejected.saturating_add(1);
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    pub async fn run_until<F>(&mut self, shutdown: F)
    where
        F: std::future::Future<Output = ()> + Send,
    {
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                () = &mut shutdown => break,
                result = self.run_once() => match result {
                    Ok(0) => sleep(self.idle).await,
                    Ok(_) => {}
                    Err(error) => {
                        warn!(?error, "ledger dispatcher poll failed");
                        sleep(self.idle).await;
                    }
                }
            }
        }
    }
}

#[derive(Debug)]
pub enum DispatchError {
    Definite(String),
    Unknown(String),
    Ledger(String),
    Config(String),
}

impl fmt::Display for DispatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Definite(message) => write!(f, "engine rejected: {message}"),
            Self::Unknown(message) => write!(f, "engine outcome unknown: {message}"),
            Self::Ledger(message) => write!(f, "ledger: {message}"),
            Self::Config(message) => write!(f, "dispatcher config: {message}"),
        }
    }
}

impl std::error::Error for DispatchError {}

fn ledger_error(error: ClientError) -> DispatchError {
    DispatchError::Ledger(error.to_string())
}
