//! Perp outbox dispatcher: the sole engine writer for perp intents.
//!
//! It reads the perp ledger's pending `Submit`/`Cancel` records, rebuilds the
//! engine request from the stored `OrderIntent::engine_order`, calls the
//! engine gRPC `MatchEngineApi`, and appends the bind/reject/cancel outcome to
//! the perp ledger. The deterministic client keys make duplicate dispatch safe.
//!
//! The first slice uses the ordinary pending page rather than a replicated
//! lease. One dispatcher is the intended writer; the lease/claim extension is
//! the next hardening step.

use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

use futures::Future;
use matchengine_raft::match_result::MatchEventKind;
use matchengine_raft::network::grpc::MAX_MESSAGE_SIZE;
use matchengine_raft::network::grpc::app::EngineWriteResult;
use matchengine_raft::network::grpc::app::decode_engine_write_result;
use matchengine_raft::network::grpc::pb::WriteCommand;
use matchengine_raft::network::grpc::pb::match_engine_api_client::MatchEngineApiClient;
use matchengine_raft::network::raft_addr_from_http;
use matchengine_raft::store::MatchEngineRequest;
use matchengine_raft::store::MatchEngineResponse;
use tokio::time::sleep;
use tonic::transport::Channel;
use tonic::transport::Endpoint;
use tracing::warn;

use crate::client::ClientError;
use crate::client::PerpLedgerClient;
use crate::types::OrderState;
use crate::types::OutboxKind;
use crate::types::OutboxRecord;
use crate::types::TargetId;

const RPC_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct EngineTarget {
    pub http_addr: String,
    pub engine_id: u64,
}

#[derive(Debug)]
pub enum DispatchError {
    Config(String),
    Unknown(String),
    Definite(String),
    Ledger(ClientError),
}

impl fmt::Display for DispatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(message) => write!(f, "config: {message}"),
            Self::Unknown(message) => write!(f, "unknown: {message}"),
            Self::Definite(message) => write!(f, "definite: {message}"),
            Self::Ledger(error) => write!(f, "ledger: {error}"),
        }
    }
}

impl std::error::Error for DispatchError {}

impl From<ClientError> for DispatchError {
    fn from(error: ClientError) -> Self {
        Self::Ledger(error)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DispatchStats {
    pub scanned: u64,
    pub submitted: u64,
    pub cancelled: u64,
    pub rejected: u64,
    pub failures: u64,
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
            .connect_timeout(RPC_TIMEOUT)
            .tcp_nodelay(true);
        Ok(Self {
            target,
            grpc_addr,
            client: MatchEngineApiClient::new(endpoint.connect_lazy())
                .max_decoding_message_size(MAX_MESSAGE_SIZE)
                .max_encoding_message_size(MAX_MESSAGE_SIZE),
        })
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

    pub fn engine_id(&self) -> u64 {
        self.target.engine_id
    }
}

fn leader_addr(status: &tonic::Status) -> Option<String> {
    status
        .metadata()
        .get("leader-addr")
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned)
}

pub struct PerpDispatcher {
    ledger: PerpLedgerClient,
    targets: HashMap<TargetId, TargetClient>,
    page_limit: usize,
    idle: Duration,
    stats: DispatchStats,
}

impl PerpDispatcher {
    pub fn new(
        ledger: PerpLedgerClient,
        targets: HashMap<TargetId, EngineTarget>,
        page_limit: usize,
        idle: Duration,
    ) -> Result<Self, DispatchError> {
        let mut clients = HashMap::with_capacity(targets.len());
        for (target, config) in targets {
            clients.insert(target, TargetClient::new(config)?);
        }
        Ok(Self {
            ledger,
            targets: clients,
            page_limit: page_limit.clamp(1, 4096),
            idle,
            stats: DispatchStats::default(),
        })
    }

    pub fn stats(&self) -> DispatchStats {
        self.stats
    }

    pub async fn run_until(&mut self, shutdown: impl Future<Output = ()>) {
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                _ = &mut shutdown => break,
                _ = self.tick() => {}
            }
        }
    }

    pub async fn tick(&mut self) {
        let records = match self.ledger.pending_outbox(self.page_limit).await {
            Ok(records) => records,
            Err(error) => {
                warn!(%error, "perp dispatcher could not read pending outbox");
                self.stats.failures += 1;
                sleep(self.idle).await;
                return;
            }
        };
        if records.is_empty() {
            sleep(self.idle).await;
            return;
        }
        for record in records {
            self.stats.scanned += 1;
            if let Err(error) = self.dispatch(&record).await {
                self.stats.failures += 1;
                warn!(
                    order_id = record.order_id,
                    kind = ?record.kind,
                    %error,
                    "perp dispatch attempt failed"
                );
            }
        }
    }

    async fn dispatch(&mut self, record: &OutboxRecord) -> Result<(), DispatchError> {
        let Some(view) = self.ledger.order(record.order_id).await? else {
            return Ok(());
        };
        let order = view.order;
        if matches!(record.kind, OutboxKind::Submit) && order.state != OrderState::PendingSubmit {
            return Ok(());
        }
        let Some(spec) = self.ledger.instrument(order.instrument).await? else {
            return Err(DispatchError::Config(format!(
                "instrument {} is not configured",
                order.instrument
            )));
        };
        let Some(target) = self.targets.get_mut(&spec.target) else {
            return Err(DispatchError::Config(format!(
                "no engine configured for perp target {}",
                spec.target
            )));
        };
        let engine_id = target.engine_id();

        match record.kind {
            OutboxKind::Submit => {
                let response = target
                    .write(&MatchEngineRequest::Place {
                        order: order.engine_order,
                        client_order_id: Some(format!("perp-intent:{}", order.id)),
                    })
                    .await?;
                if response.response.error.is_some() || place_rejected(&response.response) {
                    let _ = self.ledger.reject(order.id).await;
                    self.stats.rejected += 1;
                    return Ok(());
                }
                let Some(sequence) = response.response.sequence else {
                    let _ = self.ledger.reject(order.id).await;
                    self.stats.rejected += 1;
                    return Ok(());
                };
                let _ = self.ledger.bind(order.id, engine_id, sequence).await;
                if let Some(terminal) = terminal_without_fill(&response.response, sequence) {
                    match terminal {
                        OrderState::Cancelled => {
                            let _ = self.ledger.cancel_order(order.id).await;
                        }
                        OrderState::Expired => {
                            let _ = self
                                .ledger
                                .submit(&crate::types::PerpCommand::ExpirePerpOrder {
                                    order_id: order.id,
                                })
                                .await;
                        }
                        _ => {}
                    }
                }
                self.stats.submitted += 1;
            }
            OutboxKind::Cancel => {
                if order.state.is_terminal() {
                    return Ok(());
                }
                let sequence = order.engine_sequence.unwrap_or(0);
                let mut engine_order = order.engine_order;
                engine_order.sequence = sequence;
                engine_order.price = order.price;
                let response = target
                    .write(&MatchEngineRequest::Cancel {
                        order: engine_order,
                        client_request_id: Some(format!("perp-cancel:{}:{}", order.id, sequence)),
                    })
                    .await?;
                if response.response.error.is_none() {
                    let _ = self.ledger.cancel_order(order.id).await;
                    self.stats.cancelled += 1;
                }
            }
        }
        Ok(())
    }
}

fn place_rejected(response: &MatchEngineResponse) -> bool {
    response.sequence.is_some_and(|sequence| {
        response
            .events
            .iter()
            .any(|event| event.kind == MatchEventKind::Rejected && event.order_sequence == sequence)
    })
}

fn terminal_without_fill(response: &MatchEngineResponse, sequence: u64) -> Option<OrderState> {
    let mut terminal = None;
    let mut filled = false;
    for event in &response.events {
        if event.order_sequence != sequence {
            continue;
        }
        match event.kind {
            MatchEventKind::Fill => filled = true,
            MatchEventKind::Cancelled => terminal = Some(OrderState::Cancelled),
            MatchEventKind::Expired => terminal = Some(OrderState::Expired),
            _ => {}
        }
    }
    if filled { None } else { terminal }
}

/// One-line helper used by the binary for a target mapping.
pub fn target_map(entries: &[(TargetId, EngineTarget)]) -> HashMap<TargetId, EngineTarget> {
    entries.iter().cloned().collect()
}
