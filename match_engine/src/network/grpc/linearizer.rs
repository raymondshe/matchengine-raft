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
        .connect_lazy();
    let client = MatchEngineApiClient::new(endpoint)
        .max_decoding_message_size(MAX_MESSAGE_SIZE)
        .max_encoding_message_size(MAX_MESSAGE_SIZE);
    clients.insert(raft_addr.to_string(), client.clone());
    Ok(client)
}

/// Ensures this node has applied a linearizer anchored by the current leader.
///
/// On the leader this runs the configured read policy locally. On a follower it
/// fetches the leader's linearizer over gRPC, reconstructs it, and waits for the
/// local state machine to catch up. No linearizer is cached across writes.
pub async fn ensure_ready(app: &MatchEngineApp, path: ReadPath) -> Result<(), Status> {
    let mut last_status = Status::unavailable("no leader available");

    // A leadership change between reading metrics and the remote call is
    // expected; retry once against the refreshed view.
    for _ in 0..2 {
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
            last_status = Status::unavailable("no leader available");
            continue;
        };
        let Some(node) = metrics.membership_config.membership().get_node(&leader_id) else {
            last_status =
                Status::unavailable(format!("leader node {leader_id} is not in the membership"));
            continue;
        };
        let leader_raft_addr = raft_addr_from_http(&node.addr).map_err(Status::internal)?;
        match fetch_and_wait(app, &leader_raft_addr).await {
            Ok(()) => return Ok(()),
            Err(status) if status.code() == tonic::Code::FailedPrecondition => {
                last_status = status;
                continue;
            }
            Err(status) => return Err(status),
        }
    }

    Err(last_status)
}

async fn fetch_and_wait(app: &MatchEngineApp, leader_raft_addr: &str) -> Result<(), Status> {
    let mut client = leader_client(leader_raft_addr).await?;
    let response = tokio::time::timeout(RPC_TIMEOUT, client.get_linearizer(Empty {}))
        .await
        .map_err(|_| Status::deadline_exceeded("leader linearizer request timed out"))?
        .map_err(|status| match status.code() {
            tonic::Code::Unavailable | tonic::Code::DeadlineExceeded => {
                Status::unavailable(status.message())
            }
            _ => status,
        })?;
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
