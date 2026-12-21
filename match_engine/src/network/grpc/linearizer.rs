//! Leader-anchored linearizers for follower reads and event streams.
//!
//! A follower cannot run OpenRaft's leader read policy locally. Instead it asks
//! the current leader for a linearizer, waits for its own state machine to
//! apply through that read log id, and then serves the value from local state.
//! The leader pays only the small linearizer request; the data stays on the
//! follower.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration;

use openraft::async_runtime::WatchReceiver;
use openraft::raft::linearizable_read::Linearizer;
use tokio::sync::Mutex;
use tonic::Status;
use tonic::transport::Channel;
use tonic::transport::Endpoint;

use crate::MatchEngineTypeConfig;
use crate::app::MatchEngineApp;
use crate::network::grpc::MAX_MESSAGE_SIZE;
use crate::network::grpc::pb::Empty;
use crate::network::grpc::pb::match_engine_api_client::MatchEngineApiClient;
use crate::network::management::LinearizerData;
use crate::network::raft_addr_from_http;
use crate::network::read_policy::ReadPath;

type C = MatchEngineTypeConfig;
type Client = MatchEngineApiClient<Channel>;

const RPC_TIMEOUT: Duration = Duration::from_secs(5);

static LEADER_CLIENTS: LazyLock<Mutex<HashMap<String, Client>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

async fn leader_client(raft_addr: &str) -> Result<Client, Status> {
    let mut clients = LEADER_CLIENTS.lock().await;
    if let Some(client) = clients.get(raft_addr) {
        return Ok(client.clone());
    }
    let endpoint = Endpoint::from_shared(format!("http://{raft_addr}"))
        .map_err(|error| Status::invalid_argument(error.to_string()))?
        .timeout(RPC_TIMEOUT)
        .connect_timeout(RPC_TIMEOUT)
        .tcp_nodelay(true)
        .tcp_keepalive(Some(Duration::from_secs(30)))
        .http2_keep_alive_interval(Duration::from_secs(5))
        .keep_alive_timeout(Duration::from_secs(3))
        .keep_alive_while_idle(true)
        .connect_lazy();
    let client = MatchEngineApiClient::new(endpoint)
        .max_decoding_message_size(MAX_MESSAGE_SIZE)
        .max_encoding_message_size(MAX_MESSAGE_SIZE);
    clients.insert(raft_addr.to_string(), client.clone());
    Ok(client)
}

async fn evict_leader_client(raft_addr: &str) {
    LEADER_CLIENTS.lock().await.remove(raft_addr);
}

/// Ensures this node has applied a linearizer anchored by the current leader.
///
/// On the leader this runs the configured read policy locally. On a follower it
/// fetches the leader's linearizer over gRPC, reconstructs it, and waits for the
/// local state machine to catch up. No linearizer is cached across writes.
pub async fn ensure_ready(app: &MatchEngineApp, path: ReadPath) -> Result<(), Status> {
    // A just-started follower can learn the leader before it applies the
    // membership entry. Treat that as a short retryable window instead of
    // failing a legitimate follower read; a leader change is handled the same
    // way.
    let deadline = std::time::Instant::now() + Duration::from_millis(200);

    loop {
        let metrics = app.raft.metrics().borrow_watched().clone();
        if metrics.current_leader == Some(app.id) {
            let ret = app
                .read_policy
                .linearizer(&app.raft, path)
                .await
                .map_err(|error| Status::internal(error.to_string()))?;
            let linearizer = ret.map_err(|error| Status::failed_precondition(error.to_string()))?;
            linearizer
                .await_ready(&app.raft)
                .await
                .map_err(|error| Status::internal(error.to_string()))?;
            return Ok(());
        }

        let Some(leader_id) = metrics.current_leader else {
            if std::time::Instant::now() >= deadline {
                return Err(Status::unavailable("no leader available"));
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
            continue;
        };
        let Some(node) = metrics.membership_config.membership().get_node(&leader_id) else {
            if std::time::Instant::now() >= deadline {
                return Err(Status::unavailable(format!(
                    "leader node {leader_id} is not in the membership"
                )));
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
            continue;
        };
        let leader_raft_addr = raft_addr_from_http(&node.addr).map_err(Status::internal)?;
        match fetch_and_wait(app, &leader_raft_addr).await {
            Ok(()) => return Ok(()),
            Err(status) if status.code() == tonic::Code::FailedPrecondition => {
                if std::time::Instant::now() >= deadline {
                    return Err(status);
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            Err(status) => return Err(status),
        }
    }
}

async fn fetch_and_wait(app: &MatchEngineApp, leader_raft_addr: &str) -> Result<(), Status> {
    let mut client = leader_client(leader_raft_addr).await?;
    let response = match tokio::time::timeout(RPC_TIMEOUT, client.get_linearizer(Empty {})).await {
        Ok(Ok(response)) => response,
        Ok(Err(status)) => {
            if matches!(
                status.code(),
                tonic::Code::Unavailable | tonic::Code::DeadlineExceeded
            ) {
                evict_leader_client(leader_raft_addr).await;
            }
            return Err(match status.code() {
                tonic::Code::Unavailable | tonic::Code::DeadlineExceeded => {
                    Status::unavailable(status.message())
                }
                _ => status,
            });
        }
        Err(_) => {
            evict_leader_client(leader_raft_addr).await;
            return Err(Status::deadline_exceeded(
                "leader linearizer request timed out",
            ));
        }
    };
    let data: LinearizerData = postcard::from_bytes(&response.into_inner().payload)
        .map_err(|error| Status::internal(error.to_string()))?;
    let linearizer: Linearizer<C> =
        Linearizer::new(data.node_id, data.noop_log_id, data.committed, data.applied);
    linearizer
        .await_ready(&app.raft)
        .await
        .map_err(|error| Status::internal(error.to_string()))?;
    Ok(())
}
