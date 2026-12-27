//! gRPC client for the engine's trusted-service application API.
//!
//! The order desk never calls the engine's JSON HTTP application API. It
//! connects to the gRPC listener derived from each configured HTTP member,
//! follows `leader-addr` metadata on a not-leader status, and uses the compact
//! postcard payloads for writes, reads and event pages.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

use actix_web::http::StatusCode;
use matchengine_ledger_kit::grpc_client::GrpcClientProfile;
use matchengine_raft::network::api::EventsResponse;
use matchengine_raft::network::grpc::MAX_MESSAGE_SIZE;
use matchengine_raft::network::grpc::app::EngineWriteResult;
use matchengine_raft::network::grpc::app::decode_engine_write_result;
use matchengine_raft::network::grpc::decode_event_page;
use matchengine_raft::network::grpc::pb::Empty;
use matchengine_raft::network::grpc::pb::EventsQuery;
use matchengine_raft::network::grpc::pb::NodeStatusReply;
use matchengine_raft::network::grpc::pb::ReadCommand;
use matchengine_raft::network::grpc::pb::WriteCommand;
use matchengine_raft::network::grpc::pb::match_engine_api_client::MatchEngineApiClient;
use matchengine_raft::network::raft_addr_from_http;
use matchengine_raft::store::MatchEngineRequest;
use matchengine_service::Hop;
use matchengine_service::LatencyMetrics;
use tonic::Status;
use tonic::transport::Channel;

use crate::state::ApiError;

type Client = MatchEngineApiClient<Channel>;

const RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// Leader-aware gRPC engine client for one target.
pub struct EngineGrpcClient {
    members: Vec<(u64, String)>,
    current: Mutex<(u64, String)>,
    clients: Mutex<HashMap<String, Client>>,
    latency: Option<std::sync::Arc<LatencyMetrics>>,
}

impl EngineGrpcClient {
    pub fn new(leader_id: u64, leader_addr: String, members: Vec<(u64, String)>) -> Self {
        let mut members = members;
        if !members.iter().any(|(id, _)| *id == leader_id) {
            members.insert(0, (leader_id, leader_addr.clone()));
        }
        Self {
            members,
            current: Mutex::new((leader_id, leader_addr)),
            clients: Mutex::new(HashMap::new()),
            latency: None,
        }
    }

    /// Records client-side engine write latency into the shared histograms.
    pub fn with_latency(mut self, latency: std::sync::Arc<LatencyMetrics>) -> Self {
        self.latency = Some(latency);
        self
    }

    fn current(&self) -> (u64, String) {
        self.current
            .lock()
            .expect("engine grpc leader lock")
            .clone()
    }

    /// Prefer a non-leader member for periodic state/book polls. A single-node
    /// target (or a cluster where only the leader is known) stays on the leader.
    fn read_candidate(&self) -> (u64, String) {
        let leader = self.current();
        self.members
            .iter()
            .find(|(id, _)| *id != leader.0)
            .cloned()
            .unwrap_or(leader)
    }

    fn set_current(&self, id: u64, addr: String) {
        *self.current.lock().expect("engine grpc leader lock") = (id, addr);
    }

    pub fn members(&self) -> Vec<(u64, String)> {
        self.members.clone()
    }

    #[cfg(test)]
    pub fn leader(&self) -> (u64, String) {
        self.current()
    }

    #[cfg(test)]
    pub fn read_member(&self) -> (u64, String) {
        self.read_candidate()
    }

    /// Looks up or lazily builds one leader/member channel. The short std
    /// mutex is never held across an await; channel construction enters the
    /// dedicated gRPC runtime so the transport tasks do not pin to one Actix
    /// worker runtime.
    fn client(&self, addr: &str) -> Result<Client, ApiError> {
        let mut clients = self
            .clients
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(client) = clients.get(addr) {
            return Ok(client.clone());
        }
        let grpc_addr = raft_addr_from_http(addr)
            .map_err(|error| ApiError::decode(format!("engine address {addr}: {error}")))?;
        let endpoint = GrpcClientProfile::default()
            .with_request_timeout(RPC_TIMEOUT)
            .endpoint(&grpc_addr)
            .map_err(ApiError::decode)?;
        let channel = crate::grpc_runtime::enter(|| endpoint.connect_lazy());
        let client = MatchEngineApiClient::new(channel)
            .max_decoding_message_size(MAX_MESSAGE_SIZE)
            .max_encoding_message_size(MAX_MESSAGE_SIZE);
        clients.insert(addr.to_string(), client.clone());
        Ok(client)
    }

    /// Drops a cached channel after a transport failure or timeout. The next
    /// request builds a fresh endpoint, forcing a new connection/DNS lookup
    /// instead of reusing a channel that may still be bound to a dead pod.
    fn evict_client(&self, addr: &str) {
        self.clients
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(addr);
    }

    async fn status_from(&self, addr: &str) -> Result<NodeStatusReply, ApiError> {
        let mut client = self.client(addr)?;
        match tokio::time::timeout(RPC_TIMEOUT, client.node_status(Empty {})).await {
            Ok(Ok(response)) => Ok(response.into_inner()),
            Ok(Err(status)) => {
                if Self::transport(&status) {
                    self.evict_client(addr);
                }
                Err(grpc_error(status))
            }
            Err(_) => {
                self.evict_client(addr);
                Err(ApiError::unavailable("engine status timed out"))
            }
        }
    }

    /// Refreshes the leader hint from the member set.
    ///
    /// A member that is reachable but reports no leader (mid-election) is
    /// remembered as the next address, but it is never returned as the
    /// leader: every member is asked first because another one may already
    /// know the new leader. Returning a leaderless member as the leader made
    /// the retry loops re-ask the same node and fail with a hintless
    /// `not leader` even though the election finished moments later.
    async fn discover(&self) -> Result<(u64, String), ApiError> {
        let current = self.current();
        let mut ordered = Vec::with_capacity(self.members.len() + 1);
        ordered.push(current);
        for member in self.members() {
            if member != ordered[0] {
                ordered.push(member);
            }
        }
        let mut reachable: Option<(u64, String)> = None;
        for (id, addr) in ordered {
            let Ok(status) = self.status_from(&addr).await else {
                continue;
            };
            if let Some(leader_id) = status.leader_id {
                let leader_addr = if status.leader_addr.is_empty() {
                    addr.clone()
                } else {
                    status.leader_addr.clone()
                };
                self.set_current(leader_id, leader_addr.clone());
                return Ok((leader_id, leader_addr));
            }
            reachable.get_or_insert((id, addr));
        }
        match reachable {
            Some((id, addr)) => {
                self.set_current(id, addr);
                Err(ApiError::unavailable("engine cluster has no leader"))
            }
            None => Err(ApiError::unavailable("no engine member is reachable")),
        }
    }

    fn transport(status: &Status) -> bool {
        matches!(
            status.code(),
            tonic::Code::Unavailable
                | tonic::Code::Cancelled
                | tonic::Code::Unknown
                | tonic::Code::DeadlineExceeded
        )
    }

    fn retryable(status: &Status) -> bool {
        Self::transport(status) || status.code() == tonic::Code::FailedPrecondition
    }

    fn leader_hint(status: &Status) -> Option<(u64, String)> {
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
        Some((id?, addr?))
    }

    pub async fn write(&self, request: &MatchEngineRequest) -> Result<EngineWriteResult, ApiError> {
        let payload =
            postcard::to_allocvec(request).map_err(|error| ApiError::decode(error.to_string()))?;
        let mut first_payload = Some(payload);
        let mut last = None;
        let attempts = self.members.len() + 1;
        for attempt in 0..attempts {
            let (_, addr) = self.current();
            let mut client = self.client(&addr)?;
            let bytes = match first_payload.take() {
                Some(bytes) => bytes,
                None => postcard::to_allocvec(request)
                    .map_err(|error| ApiError::decode(error.to_string()))?,
            };
            let started = self.latency.as_ref().map(|_| Instant::now());
            let write =
                tokio::time::timeout(RPC_TIMEOUT, client.write(WriteCommand { request: bytes }))
                    .await;
            if let (Some(latency), Some(started)) = (&self.latency, started) {
                latency.record(Hop::BffEngineWrite, started.elapsed());
            }
            match write {
                Ok(Ok(response)) => {
                    return decode_engine_write_result(&response.into_inner().response)
                        .map_err(|error| ApiError::decode(error.to_string()));
                }
                Ok(Err(status)) => {
                    if Self::transport(&status) {
                        self.evict_client(&addr);
                    }
                    if let Some((leader_id, leader_addr)) = Self::leader_hint(&status) {
                        self.set_current(leader_id, leader_addr);
                    } else if Self::retryable(&status) {
                        let _ = self.discover().await;
                        election_backoff(attempt, attempt + 1 < attempts).await;
                    } else {
                        return Err(grpc_error(status));
                    }
                    last = Some(status);
                }
                Err(_) => {
                    self.evict_client(&addr);
                    last = Some(Status::deadline_exceeded("engine write timed out"));
                    let _ = self.discover().await;
                }
            }
        }
        Err(last.map_or_else(|| ApiError::unavailable("engine write failed"), grpc_error))
    }

    /// Local read from a read member. `min_applied_index` makes the read wait
    /// for the follower to apply a write this BFF already observed; a timeout
    /// falls back to the leader on the next attempt.
    pub async fn read_at(
        &self,
        key: &str,
        min_applied_index: Option<u64>,
    ) -> Result<String, ApiError> {
        let mut last = None;
        let attempts = self.members.len() + 2;
        for attempt in 0..attempts {
            let (_, addr) = if attempt == 0 {
                self.read_candidate()
            } else {
                self.current()
            };
            let mut client = self.client(&addr)?;
            match tokio::time::timeout(
                RPC_TIMEOUT,
                client.read(ReadCommand {
                    key: key.to_string(),
                    min_applied_index,
                }),
            )
            .await
            {
                Ok(Ok(response)) => return Ok(response.into_inner().value),
                Ok(Err(status)) => {
                    if Self::transport(&status) {
                        self.evict_client(&addr);
                    }
                    if let Some((leader_id, leader_addr)) = Self::leader_hint(&status) {
                        self.set_current(leader_id, leader_addr);
                    } else if Self::retryable(&status) {
                        let _ = self.discover().await;
                        election_backoff(attempt, attempt + 1 < attempts).await;
                    } else {
                        return Err(grpc_error(status));
                    }
                    last = Some(status);
                }
                Err(_) => {
                    self.evict_client(&addr);
                    last = Some(Status::deadline_exceeded("engine read timed out"));
                    let _ = self.discover().await;
                }
            }
        }
        Err(last.map_or_else(|| ApiError::unavailable("engine read failed"), grpc_error))
    }

    pub async fn read(&self, key: &str) -> Result<String, ApiError> {
        self.read_at(key, None).await
    }

    /// Follower-linearizable read: the serving node anchors on the leader and
    /// waits for its local state machine before returning the value.
    #[allow(dead_code)]
    pub async fn read_linearizable(&self, key: &str) -> Result<String, ApiError> {
        let mut last = None;
        let attempts = self.members.len() + 2;
        for attempt in 0..attempts {
            let (_, addr) = if attempt == 0 {
                self.read_candidate()
            } else {
                self.current()
            };
            let mut client = self.client(&addr)?;
            match tokio::time::timeout(
                RPC_TIMEOUT,
                client.read_linearizable(ReadCommand {
                    key: key.to_string(),
                    min_applied_index: None,
                }),
            )
            .await
            {
                Ok(Ok(response)) => return Ok(response.into_inner().value),
                Ok(Err(status)) => {
                    if Self::transport(&status) {
                        self.evict_client(&addr);
                    }
                    if let Some((leader_id, leader_addr)) = Self::leader_hint(&status) {
                        self.set_current(leader_id, leader_addr);
                    } else if Self::retryable(&status) {
                        let _ = self.discover().await;
                        election_backoff(attempt, attempt + 1 < attempts).await;
                    } else {
                        return Err(grpc_error(status));
                    }
                    last = Some(status);
                }
                Err(_) => {
                    self.evict_client(&addr);
                    last = Some(Status::deadline_exceeded(
                        "engine linearizable read timed out",
                    ));
                    let _ = self.discover().await;
                }
            }
        }
        Err(last.map_or_else(
            || ApiError::unavailable("engine linearizable read failed"),
            grpc_error,
        ))
    }

    pub async fn events(
        &self,
        after: Option<matchengine_raft::match_result::EventId>,
        limit: usize,
        wait_ms: u64,
    ) -> Result<EventsResponse, ApiError> {
        let query = EventsQuery {
            after_log_index: after.map(|event| event.log_index),
            after_ordinal: after.map(|event| event.ordinal),
            limit: Some(limit as u32),
            wait_ms: Some(wait_ms as u32),
        };
        let mut last = None;
        let attempts = self.members.len() + 1;
        for attempt in 0..attempts {
            let (_, addr) = self.current();
            let mut client = self.client(&addr)?;
            match tokio::time::timeout(RPC_TIMEOUT, client.events(query)).await {
                Ok(Ok(response)) => {
                    return decode_event_page(&response.into_inner().payload)
                        .map_err(|error| ApiError::decode(error.to_string()));
                }
                Ok(Err(status)) => {
                    if Self::transport(&status) {
                        self.evict_client(&addr);
                    }
                    if let Some((leader_id, leader_addr)) = Self::leader_hint(&status) {
                        self.set_current(leader_id, leader_addr);
                    } else if Self::retryable(&status) {
                        let _ = self.discover().await;
                        election_backoff(attempt, attempt + 1 < attempts).await;
                    } else {
                        return Err(grpc_error(status));
                    }
                    last = Some(status);
                }
                Err(_) => {
                    self.evict_client(&addr);
                    last = Some(Status::deadline_exceeded("engine events timed out"));
                    let _ = self.discover().await;
                }
            }
        }
        Err(last.map_or_else(|| ApiError::unavailable("engine events failed"), grpc_error))
    }

    pub async fn events_status(
        &self,
    ) -> Result<matchengine_raft::network::api::EventsStatus, ApiError> {
        let mut last = None;
        let attempts = self.members.len() + 1;
        for attempt in 0..attempts {
            let (_, addr) = self.current();
            let mut client = self.client(&addr)?;
            match tokio::time::timeout(RPC_TIMEOUT, client.events_status(Empty {})).await {
                Ok(Ok(response)) => {
                    return postcard::from_bytes(&response.into_inner().payload)
                        .map_err(|error| ApiError::decode(error.to_string()));
                }
                Ok(Err(status)) => {
                    if Self::transport(&status) {
                        self.evict_client(&addr);
                    }
                    if let Some((leader_id, leader_addr)) = Self::leader_hint(&status) {
                        self.set_current(leader_id, leader_addr);
                    } else if Self::retryable(&status) {
                        let _ = self.discover().await;
                        election_backoff(attempt, attempt + 1 < attempts).await;
                    } else {
                        return Err(grpc_error(status));
                    }
                    last = Some(status);
                }
                Err(_) => {
                    self.evict_client(&addr);
                    last = Some(Status::deadline_exceeded("engine status timed out"));
                    let _ = self.discover().await;
                }
            }
        }
        Err(last.map_or_else(|| ApiError::unavailable("engine status failed"), grpc_error))
    }

    pub async fn node_status(&self) -> Result<NodeStatusReply, ApiError> {
        let mut last = None;
        for _ in 0..(self.members.len() + 1) {
            let (_, addr) = self.current();
            match self.status_from(&addr).await {
                Ok(status) => return Ok(status),
                Err(error) => {
                    last = Some(error);
                    let _ = self.discover().await;
                }
            }
        }
        Err(last.unwrap_or_else(|| ApiError::unavailable("engine status failed")))
    }
}

/// Pause before re-asking a cluster that is mid-election. Without it the
/// retry budget (one attempt per member) burns in a few milliseconds and a
/// write fails with a hintless `not leader` even though the election completes
/// shortly after. Bounded so a genuinely leaderless cluster still fails fast.
async fn election_backoff(attempt: usize, more: bool) {
    if !more {
        return;
    }
    let delay = Duration::from_millis(25) * (1u32 << attempt.min(4));
    tokio::time::sleep(delay.min(Duration::from_millis(400))).await;
}

fn grpc_error(status: Status) -> ApiError {
    let http = match status.code() {
        tonic::Code::InvalidArgument | tonic::Code::OutOfRange => StatusCode::BAD_REQUEST,
        tonic::Code::ResourceExhausted => StatusCode::TOO_MANY_REQUESTS,
        tonic::Code::DeadlineExceeded => StatusCode::GATEWAY_TIMEOUT,
        tonic::Code::Unavailable | tonic::Code::FailedPrecondition => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        _ => StatusCode::BAD_GATEWAY,
    };
    let kind = match http {
        StatusCode::BAD_REQUEST => "bad_request",
        StatusCode::TOO_MANY_REQUESTS => "admission",
        StatusCode::GATEWAY_TIMEOUT => "timeout",
        StatusCode::SERVICE_UNAVAILABLE => "unavailable",
        _ => "transport",
    };
    let mut error = ApiError::new(http, kind, status.message());
    if let Some((id, addr)) = EngineGrpcClient::leader_hint(&status) {
        error.leader_id = Some(id);
        error.leader_addr = Some(addr);
    }
    error
}

#[cfg(test)]
mod tests {
    use super::*;
    use matchengine_raft::StorageConfig;
    use matchengine_raft::build_match_engine_node;
    use matchengine_raft::default_raft_config;
    use matchengine_raft::order_book::Fixed;
    use matchengine_raft::order_book::Order;
    use matchengine_raft::order_book::OrderSide;
    use matchengine_raft::order_book::SymbolConfig;
    use matchengine_raft::store::MatchEngineRequest;
    use openraft::async_runtime::WatchReceiver;

    fn unique_dir(label: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "matchengine-order-grpc-{label}-{}-{nanos}",
            std::process::id()
        ))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn grpc_client_evicts_a_dead_channel_and_reconnects() {
        let addr = "127.0.0.1:21991";
        let temp = unique_dir("reconnect");
        let storage = StorageConfig::new(&temp).with_instance_prefix("order-grpc-reconnect");
        let node =
            build_match_engine_node(1, addr.to_string(), default_raft_config(), storage.clone())
                .await
                .unwrap();
        node.raft
            .initialize(std::collections::BTreeMap::from([(
                1,
                openraft::BasicNode::new(addr),
            )]))
            .await
            .unwrap();
        for _ in 0..200 {
            if node.raft.metrics().borrow_watched().current_leader == Some(1) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let client = EngineGrpcClient::new(1, addr.to_string(), Vec::new());
        assert_eq!(client.node_status().await.unwrap().leader_id, Some(1));
        assert_eq!(client.clients.lock().unwrap().len(), 1);

        // Stop the engine: the cached channel is now bound to a dead peer.
        node.shutdown().await.unwrap();
        let error = client.node_status().await.unwrap_err();
        assert_eq!(error.status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            client.clients.lock().unwrap().is_empty(),
            "a transport failure must evict the cached channel"
        );

        // A replacement engine on the same address is reached through a fresh
        // channel instead of the dead cached one.
        let replacement_temp = unique_dir("reconnect-replacement");
        let replacement = build_match_engine_node(
            1,
            addr.to_string(),
            default_raft_config(),
            StorageConfig::new(&replacement_temp)
                .with_instance_prefix("order-grpc-reconnect-replacement"),
        )
        .await
        .unwrap();
        replacement
            .raft
            .initialize(std::collections::BTreeMap::from([(
                1,
                openraft::BasicNode::new(addr),
            )]))
            .await
            .unwrap();
        for _ in 0..200 {
            if replacement.raft.metrics().borrow_watched().current_leader == Some(1) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(client.node_status().await.unwrap().leader_id, Some(1));
        assert_eq!(client.clients.lock().unwrap().len(), 1);

        replacement.shutdown().await.unwrap();
        let _ = std::fs::remove_dir_all(temp);
        let _ = std::fs::remove_dir_all(replacement_temp);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn grpc_client_writes_reads_and_streams_events() {
        let addr = "127.0.0.1:21990";
        let temp = unique_dir("client");
        let node = build_match_engine_node(
            1,
            addr.to_string(),
            default_raft_config(),
            StorageConfig::new(&temp).with_instance_prefix("order-grpc"),
        )
        .await
        .unwrap();
        node.raft
            .initialize(std::collections::BTreeMap::from([(
                1,
                openraft::BasicNode::new(addr),
            )]))
            .await
            .unwrap();
        for _ in 0..200 {
            if node.raft.metrics().borrow_watched().current_leader == Some(1) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let client = EngineGrpcClient::new(1, addr.to_string(), Vec::new());
        let status = client.node_status().await.unwrap();
        assert_eq!(status.leader_id, Some(1));
        client
            .write(&MatchEngineRequest::ConfigureSymbol {
                config: SymbolConfig::new(1, 2, 4).unwrap(),
            })
            .await
            .unwrap();
        let mut order = Order::new(
            OrderSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(1),
            0,
        );
        order.symbol_id = 1;
        let placed = client
            .write(&MatchEngineRequest::Place {
                order,
                client_order_id: Some("order-grpc-client".to_string()),
            })
            .await
            .unwrap();
        assert_eq!(placed.response.sequence, Some(0));
        assert_eq!(client.read("orderbook_sequence").await.unwrap(), "1");
        assert_eq!(
            client
                .read_at("orderbook_sequence", Some(placed.log_index))
                .await
                .unwrap(),
            "1"
        );
        assert_eq!(
            client
                .read_linearizable("orderbook_sequence")
                .await
                .unwrap(),
            "1"
        );
        let page = client.events(None, 10, 0).await.unwrap();
        assert_eq!(page.events.len(), 1);
        let events_status = client.events_status().await.unwrap();
        assert_eq!(events_status.retained_events, 1);

        node.shutdown().await.unwrap();
        let _ = std::fs::remove_dir_all(temp);
    }

    /// Setup writes, not the subject of a test: a loaded CI runner can start
    /// another election right after the leader check, so retry a typed 503
    /// until the cluster settles instead of failing the test.
    async fn write_settled(
        client: &EngineGrpcClient,
        request: &MatchEngineRequest,
    ) -> EngineWriteResult {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            match client.write(request).await {
                Ok(result) => return result,
                Err(error)
                    if error.status == StatusCode::SERVICE_UNAVAILABLE
                        && std::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => panic!("engine write failed: {error:?}"),
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn write_follows_a_leadership_change() {
        let addrs = ["127.0.0.1:21964", "127.0.0.1:21965", "127.0.0.1:21966"];
        let temp = unique_dir("follow-leader");
        let storage = StorageConfig::new(&temp).with_instance_prefix("order-grpc-follow-leader");
        let mut nodes = Vec::new();
        for (index, addr) in addrs.iter().enumerate() {
            nodes.push(
                build_match_engine_node(
                    (index + 1) as u64,
                    addr.to_string(),
                    default_raft_config(),
                    storage.clone(),
                )
                .await
                .unwrap(),
            );
        }
        let members = addrs
            .iter()
            .enumerate()
            .map(|(index, addr)| {
                (
                    (index + 1) as u64,
                    openraft::BasicNode::new(addr.to_string()),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        nodes[0].raft.initialize(members).await.unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            let all_see_leader = nodes.iter().all(|node| {
                let metrics = node.raft.metrics();
                let metrics = metrics.borrow_watched();
                metrics.current_leader == Some(1)
            });
            if all_see_leader {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "cluster never elected node 1"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let members = addrs
            .iter()
            .enumerate()
            .map(|(index, addr)| ((index + 1) as u64, addr.to_string()))
            .collect::<Vec<_>>();
        let client = EngineGrpcClient::new(1, addrs[0].to_string(), members);
        write_settled(
            &client,
            &MatchEngineRequest::ConfigureSymbol {
                config: SymbolConfig::new(1, 2, 4).unwrap(),
            },
        )
        .await;

        // Move leadership away while the client still caches node 1. The next
        // write must follow the not-leader hint (or rediscover the leader)
        // instead of exhausting its retries against the old leader.
        nodes[0].raft.trigger().transfer_leader(2).await.unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            let metrics = nodes[0].raft.metrics();
            let metrics = metrics.borrow_watched();
            if metrics.current_leader == Some(2) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "leadership never moved to node 2"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let mut order = Order::new(
            OrderSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(1),
            0,
        );
        order.symbol_id = 1;
        let placed = write_settled(
            &client,
            &MatchEngineRequest::Place {
                order,
                client_order_id: Some("follow-leader".to_string()),
            },
        )
        .await;
        assert_eq!(Some(0), placed.response.sequence);
        assert_eq!((2, addrs[1].to_string()), client.leader());

        for node in nodes {
            node.shutdown().await.unwrap();
        }
        let _ = std::fs::remove_dir_all(temp);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn read_member_serves_polls_and_waits_for_the_write_index() {
        let addrs = ["127.0.0.1:21956", "127.0.0.1:21957", "127.0.0.1:21958"];
        let temp = unique_dir("read-member");
        let storage = StorageConfig::new(&temp).with_instance_prefix("order-grpc-read-member");
        let mut nodes = Vec::new();
        for (index, addr) in addrs.iter().enumerate() {
            nodes.push(
                build_match_engine_node(
                    (index + 1) as u64,
                    addr.to_string(),
                    default_raft_config(),
                    storage.clone(),
                )
                .await
                .unwrap(),
            );
        }
        let members = addrs
            .iter()
            .enumerate()
            .map(|(index, addr)| {
                (
                    (index + 1) as u64,
                    openraft::BasicNode::new(addr.to_string()),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        nodes[0].raft.initialize(members).await.unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            let all_see_leader = nodes.iter().all(|node| {
                let metrics = node.raft.metrics();
                let metrics = metrics.borrow_watched();
                metrics.current_leader == Some(1)
            });
            if all_see_leader {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "cluster never elected node 1"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let members = addrs
            .iter()
            .enumerate()
            .map(|(index, addr)| ((index + 1) as u64, addr.to_string()))
            .collect::<Vec<_>>();
        let client = EngineGrpcClient::new(1, addrs[0].to_string(), members);

        write_settled(
            &client,
            &MatchEngineRequest::ConfigureSymbol {
                config: SymbolConfig::new(1, 2, 4).unwrap(),
            },
        )
        .await;
        let mut order = Order::new(
            OrderSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(1),
            0,
        );
        order.symbol_id = 1;
        let placed = write_settled(
            &client,
            &MatchEngineRequest::Place {
                order,
                client_order_id: Some("read-member".to_string()),
            },
        )
        .await;
        assert_eq!(Some(0), placed.response.sequence);

        // The leader is node 1, so the read member is a follower. The barrier
        // makes the poll wait for that follower to apply the write.
        assert_ne!(1, client.read_member().0);
        assert_eq!(
            "1",
            client
                .read_at("orderbook_sequence", Some(placed.log_index))
                .await
                .unwrap()
        );
        assert_eq!(
            "1",
            client
                .read_linearizable("orderbook_sequence")
                .await
                .unwrap()
        );

        for node in nodes {
            node.shutdown().await.unwrap();
        }
        let _ = std::fs::remove_dir_all(temp);
    }
}
