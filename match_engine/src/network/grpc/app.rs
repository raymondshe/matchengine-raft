//! Trusted-service gRPC application API.
//!
//! This is the binary, internal counterpart to the JSON HTTP application API.
//! Payloads are `postcard`-encoded Rust values carried inside protobuf `bytes`
//! fields; gRPC owns framing, deadlines and streaming. Order-system, clearing
//! and other in-cluster services use this API instead of HTTP.

use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use matchengine_service::Hop;
use openraft::TryAsRef;
use openraft::async_runtime::WatchReceiver;
use openraft::error::ClientWriteError;
use openraft::error::ForwardToLeader;
use openraft::error::RaftError;
use openraft::errors::LinearizableReadError;
use serde::Deserialize;
use serde::Serialize;
use tonic::Request;
use tonic::Response;
use tonic::Status;
use tonic::metadata::MetadataValue;

use crate::MatchEngineTypeConfig;
use crate::app::MatchEngineApp;
use crate::match_result::EventId;
use crate::network::api::DEFAULT_EVENTS_PAGE;
use crate::network::api::EventsStatus;
use crate::network::api::MAX_EVENTS_PAGE;
use crate::network::api::MAX_EVENTS_WAIT_MS;
use crate::network::api::guard_request_symbol;
use crate::network::api::read_events_page;
use crate::network::api::read_state_owned;
use crate::network::api::request_admission_orders;
use crate::network::api::stamp_intake_time;
use crate::network::api::validate_read_key;
use crate::network::api::validate_request;
use crate::network::api::voters_ready;
use crate::network::grpc::encode_event_page;
use crate::network::grpc::events::WireMatchEvent;
use crate::network::grpc::linearizer::ensure_ready;
use crate::network::grpc::pb::Empty;
use crate::network::grpc::pb::EventPage;
use crate::network::grpc::pb::EventsQuery;
use crate::network::grpc::pb::EventsStatusReply;
use crate::network::grpc::pb::LinearizerReply;
use crate::network::grpc::pb::NodeStatusReply;
use crate::network::grpc::pb::ReadCommand;
use crate::network::grpc::pb::ReadResult;
use crate::network::grpc::pb::WriteCommand;
use crate::network::grpc::pb::WriteResult;
use crate::network::grpc::pb::match_engine_api_server::MatchEngineApi;
use crate::network::management::LinearizerData;
use crate::network::read_policy::ReadPath;
use crate::store::MatchEngineRequest;
use crate::store::MatchEngineResponse;

/// Result of one committed write as seen by an internal client.
#[derive(Debug, Clone)]
pub struct EngineWriteResult {
    pub log_index: u64,
    pub response: MatchEngineResponse,
}

/// Positional postcard mirror of `EngineWriteResult`. `MatchEngineResponse`
/// omits empty options for JSON; postcard is positional, so every field is
/// always present here and the events use the explicit event wire mirror.
#[derive(Serialize, Deserialize)]
struct WireEngineWriteResult {
    log_index: u64,
    value: Option<String>,
    sequence: Option<u64>,
    events: Vec<WireMatchEvent>,
    events_truncated: bool,
    error: Option<String>,
    batch: Vec<WireEngineWriteResult>,
}

impl From<EngineWriteResult> for WireEngineWriteResult {
    fn from(result: EngineWriteResult) -> Self {
        Self {
            log_index: result.log_index,
            value: result.response.value,
            sequence: result.response.sequence,
            events: result
                .response
                .events
                .into_iter()
                .map(WireMatchEvent::from)
                .collect(),
            events_truncated: result.response.events_truncated,
            error: result.response.error,
            batch: result
                .response
                .batch
                .into_iter()
                .map(|response| {
                    WireEngineWriteResult::from(EngineWriteResult {
                        log_index: result.log_index,
                        response,
                    })
                })
                .collect(),
        }
    }
}

impl From<WireEngineWriteResult> for EngineWriteResult {
    fn from(result: WireEngineWriteResult) -> Self {
        Self {
            log_index: result.log_index,
            response: MatchEngineResponse {
                value: result.value,
                sequence: result.sequence,
                events: result.events.into_iter().map(Into::into).collect(),
                events_truncated: result.events_truncated,
                error: result.error,
                batch: result
                    .batch
                    .into_iter()
                    .map(|response| EngineWriteResult::from(response).response)
                    .collect(),
            },
        }
    }
}

pub fn encode_engine_write_result(result: &EngineWriteResult) -> Result<Vec<u8>, postcard::Error> {
    postcard::to_allocvec(&WireEngineWriteResult::from(result.clone()))
}

pub fn decode_engine_write_result(bytes: &[u8]) -> Result<EngineWriteResult, postcard::Error> {
    postcard::from_bytes::<WireEngineWriteResult>(bytes).map(EngineWriteResult::from)
}

pub struct MatchEngineApiService {
    app: Arc<MatchEngineApp>,
}

impl MatchEngineApiService {
    pub fn new(app: Arc<MatchEngineApp>) -> Self {
        Self { app }
    }
}

#[tonic::async_trait]
impl MatchEngineApi for MatchEngineApiService {
    async fn write(&self, request: Request<WriteCommand>) -> Result<Response<WriteResult>, Status> {
        let started = Instant::now();
        let mut request: MatchEngineRequest = postcard::from_bytes(&request.get_ref().request)
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        voters_ready(&self.app).map_err(Status::unavailable)?;
        validate_request(&request).map_err(Status::invalid_argument)?;
        let _admission = self
            .app
            .admission
            .try_enter_orders(request_admission_orders(&request))
            .ok_or_else(|| {
                Status::resource_exhausted(format!(
                    "write admission limit reached ({} concurrent requests, {} in-flight orders)",
                    self.app.admission.limit(),
                    self.app.admission.order_limit()
                ))
            })?;
        guard_request_symbol(&self.app, &request).map_err(Status::invalid_argument)?;
        stamp_intake_time(&mut request);
        self.app.latency.record(Hop::GrpcEdge, started.elapsed());

        let raft_started = Instant::now();
        let write_result = self.app.raft.client_write(request).await;
        self.app
            .latency
            .record(Hop::RaftClientWrite, raft_started.elapsed());
        match write_result {
            Ok(response) => {
                let result = EngineWriteResult {
                    log_index: response.log_id.index,
                    response: response.data,
                };
                let egress_started = Instant::now();
                let payload = encode_engine_write_result(&result)
                    .map_err(|error| Status::internal(error.to_string()))?;
                self.app
                    .latency
                    .record(Hop::GrpcEgress, egress_started.elapsed());
                self.app.latency.record(Hop::GrpcTotal, started.elapsed());
                Ok(Response::new(WriteResult {
                    log_index: result.log_index,
                    response: payload,
                }))
            }
            Err(error) => Err(map_write_error(error)),
        }
    }

    async fn read(&self, request: Request<ReadCommand>) -> Result<Response<ReadResult>, Status> {
        let request = request.get_ref();
        validate_read_key(&request.key).map_err(Status::invalid_argument)?;
        if let Some(min_applied_index) = request.min_applied_index {
            self.app
                .raft
                .wait(Some(Duration::from_secs(2)))
                .metrics(
                    |metrics| {
                        metrics
                            .last_applied
                            .map_or(min_applied_index == 0, |applied| {
                                applied.index >= min_applied_index
                            })
                    },
                    "read min_applied_index",
                )
                .await
                .map_err(|error| Status::deadline_exceeded(error.to_string()))?;
        }
        let value = {
            let inner = self.app.state_machine_store.inner().lock().await;
            read_state_owned(&inner, &request.key)
        };
        Ok(Response::new(ReadResult {
            value: value.into_json(),
        }))
    }

    async fn read_linearizable(
        &self,
        request: Request<ReadCommand>,
    ) -> Result<Response<ReadResult>, Status> {
        let key = &request.get_ref().key;
        validate_read_key(key).map_err(Status::invalid_argument)?;
        ensure_ready(&self.app, ReadPath::LinearizableRead).await?;
        let value = {
            let inner = self.app.state_machine_store.inner().lock().await;
            read_state_owned(&inner, key)
        };
        Ok(Response::new(ReadResult {
            value: value.into_json(),
        }))
    }

    async fn get_linearizer(
        &self,
        _request: Request<Empty>,
    ) -> Result<Response<LinearizerReply>, Status> {
        let metrics = self.app.raft.metrics().borrow_watched().clone();
        if metrics.current_leader != Some(metrics.id) {
            let mut status = Status::failed_precondition("not leader");
            if let Some(leader_id) = metrics.current_leader {
                if let Ok(value) = MetadataValue::try_from(leader_id.to_string()) {
                    status.metadata_mut().insert("leader-id", value);
                }
                if let Some(node) = metrics.membership_config.membership().get_node(&leader_id)
                    && let Ok(value) = MetadataValue::try_from(node.addr.as_str())
                {
                    status.metadata_mut().insert("leader-addr", value);
                }
            }
            return Err(status);
        }
        let ret = self
            .app
            .read_policy
            .linearizer(&self.app.raft, ReadPath::GetLinearizer)
            .await
            .map_err(|error| Status::internal(error.to_string()))?;
        let linearizer = ret.map_err(|error| Status::failed_precondition(error.to_string()))?;
        let data = LinearizerData {
            node_id: *linearizer.node_id(),
            noop_log_id: *linearizer.noop_log_id(),
            committed: linearizer.committed().copied(),
            applied: linearizer.applied().copied(),
        };
        let payload =
            postcard::to_allocvec(&data).map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(LinearizerReply { payload }))
    }

    async fn events(&self, request: Request<EventsQuery>) -> Result<Response<EventPage>, Status> {
        let request = request.get_ref();
        let after = match (request.after_log_index, request.after_ordinal) {
            (None, None) => None,
            (Some(log_index), Some(ordinal)) => Some(EventId { log_index, ordinal }),
            _ => {
                return Err(Status::invalid_argument(
                    "after_log_index and after_ordinal must be set together",
                ));
            }
        };
        let limit = request.limit.unwrap_or(DEFAULT_EVENTS_PAGE as u32) as usize;
        if limit == 0 || limit > MAX_EVENTS_PAGE {
            return Err(Status::invalid_argument(format!(
                "limit must be 1..={MAX_EVENTS_PAGE}"
            )));
        }
        let wait_ms = u64::from(request.wait_ms.unwrap_or(0));
        if wait_ms > MAX_EVENTS_WAIT_MS {
            return Err(Status::invalid_argument(format!(
                "wait_ms must be at most {MAX_EVENTS_WAIT_MS}"
            )));
        }

        let ret = self
            .app
            .read_policy
            .linearizer(&self.app.raft, ReadPath::Events)
            .await
            .map_err(|error| Status::internal(error.to_string()))?;
        let linearizer = ret.map_err(linearizable_read_status)?;
        linearizer
            .await_ready(&self.app.raft)
            .await
            .map_err(|error| Status::internal(error.to_string()))?;
        let page = read_events_page(&self.app.state_machine_store, after, limit, wait_ms).await;
        let payload =
            encode_event_page(page).map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(EventPage { payload }))
    }

    async fn events_status(
        &self,
        _request: Request<Empty>,
    ) -> Result<Response<EventsStatusReply>, Status> {
        let inner = self.app.state_machine_store.inner().lock().await;
        let status = EventsStatus {
            oldest_event_id: inner.oldest_event_id(),
            last_event_id: inner.last_event_id(),
            retained_events: inner.retained_event_count(),
            evictions_total: inner.events_evicted(),
            retention_limit: inner.event_retention_limit(),
            submission_retention_limit: inner.submission_retention_limit(),
            submission_evictions_total: inner.submissions_evicted(),
        };
        drop(inner);
        let payload =
            postcard::to_allocvec(&status).map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(EventsStatusReply { payload }))
    }

    async fn node_status(
        &self,
        _request: Request<Empty>,
    ) -> Result<Response<NodeStatusReply>, Status> {
        let metrics = self.app.raft.metrics();
        let current = metrics.borrow_watched();
        let leader_id = current.current_leader;
        let leader_addr = leader_id
            .and_then(|id| current.membership_config.membership().get_node(&id))
            .map(|node| node.addr.clone())
            .unwrap_or_default();
        let healthy = current.running_state.is_ok();
        Ok(Response::new(NodeStatusReply {
            id: self.app.id,
            addr: self.app.addr.clone(),
            leader_id,
            leader_addr,
            term: current.current_term,
            raft_state: format!("{:?}", current.state),
            healthy,
            ready: healthy && leader_id.is_some(),
            last_log_index: current.last_log_index.unwrap_or(0),
            last_applied_index: current.last_applied.map(|log| log.index).unwrap_or(0),
        }))
    }
}

fn map_write_error(
    error: RaftError<MatchEngineTypeConfig, ClientWriteError<MatchEngineTypeConfig>>,
) -> Status {
    match error {
        RaftError::APIError(
            ClientWriteError::ForwardToLeader(forward)
            | ClientWriteError::LogEntryDiscarded(forward),
        ) => forward_status(forward),
        RaftError::APIError(other) => Status::failed_precondition(other.to_string()),
        RaftError::Fatal(fatal) => Status::unavailable(fatal.to_string()),
    }
}

fn linearizable_read_status(error: LinearizableReadError<MatchEngineTypeConfig>) -> Status {
    let mut status = Status::failed_precondition(error.to_string());
    if let Some(forward) = error.try_as_ref() {
        add_forward_metadata(&mut status, forward);
    }
    status
}

fn forward_status(forward: ForwardToLeader<MatchEngineTypeConfig>) -> Status {
    let mut status = Status::failed_precondition("not leader");
    add_forward_metadata(&mut status, &forward);
    status
}

fn add_forward_metadata(status: &mut Status, forward: &ForwardToLeader<MatchEngineTypeConfig>) {
    if let Some(leader_id) = forward.leader_id
        && let Ok(value) = MetadataValue::try_from(leader_id.to_string())
    {
        status.metadata_mut().insert("leader-id", value);
    }
    if let Some(node) = &forward.leader_node
        && let Ok(value) = MetadataValue::try_from(node.addr.as_str())
    {
        status.metadata_mut().insert("leader-addr", value);
    }
}
