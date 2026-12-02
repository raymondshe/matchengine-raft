//! gRPC client for the engine's trusted-service application API.
//!
//! The order desk never calls the engine's JSON HTTP application API. It
//! connects to the gRPC listener derived from each configured HTTP member,
//! follows `leader-addr` metadata on a not-leader status, and uses the compact
//! postcard payloads for writes, reads and event pages.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use actix_web::http::StatusCode;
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
use tokio::sync::Mutex as AsyncMutex;
use tonic::Status;
use tonic::transport::Channel;
use tonic::transport::Endpoint;

use crate::state::ApiError;

type Client = MatchEngineApiClient<Channel>;

const RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// Leader-aware gRPC engine client for one target.
pub struct EngineGrpcClient {
    members: Vec<(u64, String)>,
    current: Mutex<(u64, String)>,
    clients: AsyncMutex<HashMap<String, Client>>,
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
            clients: AsyncMutex::new(HashMap::new()),
        }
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

    async fn client(&self, addr: &str) -> Result<Client, ApiError> {
        let mut clients = self.clients.lock().await;
        if let Some(client) = clients.get(addr) {
            return Ok(client.clone());
        }
        let grpc_addr = raft_addr_from_http(addr)
            .map_err(|error| ApiError::decode(format!("engine address {addr}: {error}")))?;
        let endpoint = Endpoint::from_shared(format!("http://{grpc_addr}"))
            .map_err(|error| ApiError::decode(error.to_string()))?
            .timeout(RPC_TIMEOUT)
            .connect_timeout(RPC_TIMEOUT);
        let channel = endpoint.connect_lazy();
        let client = MatchEngineApiClient::new(channel)
            .max_decoding_message_size(MAX_MESSAGE_SIZE)
            .max_encoding_message_size(MAX_MESSAGE_SIZE);
        clients.insert(addr.to_string(), client.clone());
        Ok(client)
    }

    async fn status_from(&self, addr: &str) -> Result<NodeStatusReply, ApiError> {
        let mut client = self.client(addr).await?;
        tokio::time::timeout(RPC_TIMEOUT, client.node_status(Empty {}))
            .await
            .map_err(|_| ApiError::unavailable("engine status timed out"))?
            .map(|response| response.into_inner())
            .map_err(grpc_error)
    }

    /// Refreshes the leader hint from the member set.
    async fn discover(&self) -> Result<(u64, String), ApiError> {
        let current = self.current();
        let mut ordered = Vec::with_capacity(self.members.len() + 1);
        ordered.push(current);
        for member in self.members() {
            if member != ordered[0] {
                ordered.push(member);
            }
        }
        for (id, addr) in ordered {
            match self.status_from(&addr).await {
                Ok(status) => {
                    let leader = status
                        .leader_id
                        .map(|leader_id| {
                            let leader_addr = if status.leader_addr.is_empty() {
                                addr.clone()
                            } else {
                                status.leader_addr.clone()
                            };
                            (leader_id, leader_addr)
                        })
                        .unwrap_or((id, addr));
                    self.set_current(leader.0, leader.1.clone());
                    return Ok(leader);
                }
                Err(_) => continue,
            }
        }
        Err(ApiError::unavailable("no engine member is reachable"))
    }

    fn retryable(status: &Status) -> bool {
        matches!(
            status.code(),
            tonic::Code::Unavailable
                | tonic::Code::FailedPrecondition
                | tonic::Code::DeadlineExceeded
        )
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
        let mut last = None;
        for _ in 0..(self.members.len() + 1) {
            let (_, addr) = self.current();
            let mut client = self.client(&addr).await?;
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
                        .map_err(|error| ApiError::decode(error.to_string()));
                }
                Ok(Err(status)) => {
                    if let Some((leader_id, leader_addr)) = Self::leader_hint(&status) {
                        self.set_current(leader_id, leader_addr);
                    } else if Self::retryable(&status) {
                        let _ = self.discover().await;
                    } else {
                        return Err(grpc_error(status));
                    }
                    last = Some(status);
                }
                Err(_) => {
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
        for attempt in 0..(self.members.len() + 2) {
            let (_, addr) = if attempt == 0 {
                self.read_candidate()
            } else {
                self.current()
            };
            let mut client = self.client(&addr).await?;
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
                    if let Some((leader_id, leader_addr)) = Self::leader_hint(&status) {
                        self.set_current(leader_id, leader_addr);
                    } else if Self::retryable(&status) {
                        let _ = self.discover().await;
                    } else {
                        return Err(grpc_error(status));
                    }
                    last = Some(status);
                }
                Err(_) => {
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
        for attempt in 0..(self.members.len() + 2) {
            let (_, addr) = if attempt == 0 {
                self.read_candidate()
            } else {
                self.current()
            };
            let mut client = self.client(&addr).await?;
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
                    if let Some((leader_id, leader_addr)) = Self::leader_hint(&status) {
                        self.set_current(leader_id, leader_addr);
                    } else if Self::retryable(&status) {
                        let _ = self.discover().await;
                    } else {
                        return Err(grpc_error(status));
                    }
                    last = Some(status);
                }
                Err(_) => {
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
        for _ in 0..(self.members.len() + 1) {
            let (_, addr) = self.current();
            let mut client = self.client(&addr).await?;
            match tokio::time::timeout(RPC_TIMEOUT, client.events(query)).await {
                Ok(Ok(response)) => {
                    return decode_event_page(&response.into_inner().payload)
                        .map_err(|error| ApiError::decode(error.to_string()));
                }
                Ok(Err(status)) => {
                    if let Some((leader_id, leader_addr)) = Self::leader_hint(&status) {
                        self.set_current(leader_id, leader_addr);
                    } else if Self::retryable(&status) {
                        let _ = self.discover().await;
                    } else {
                        return Err(grpc_error(status));
                    }
                    last = Some(status);
                }
                Err(_) => {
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
        for _ in 0..(self.members.len() + 1) {
            let (_, addr) = self.current();
            let mut client = self.client(&addr).await?;
            match tokio::time::timeout(RPC_TIMEOUT, client.events_status(Empty {})).await {
                Ok(Ok(response)) => {
                    return postcard::from_bytes(&response.into_inner().payload)
                        .map_err(|error| ApiError::decode(error.to_string()));
                }
                Ok(Err(status)) => {
                    if let Some((leader_id, leader_addr)) = Self::leader_hint(&status) {
                        self.set_current(leader_id, leader_addr);
                    } else if Self::retryable(&status) {
                        let _ = self.discover().await;
                    } else {
                        return Err(grpc_error(status));
                    }
                    last = Some(status);
                }
                Err(_) => {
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
                client_order_id: Some("read-member".to_string()),
            })
            .await
            .unwrap();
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
