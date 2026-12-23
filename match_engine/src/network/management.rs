use std::collections::BTreeMap;
use std::collections::BTreeSet;

use actix_web::Responder;
use actix_web::get;
use actix_web::post;
use actix_web::web::Data;
use actix_web::web::Json;
use openraft::BasicNode;
use openraft::RaftMetrics;
use openraft::alias::LogIdOf;
use openraft::async_runtime::WatchReceiver;
use openraft::errors::Infallible;
use openraft::errors::decompose::DecomposeResult;
use openraft::metrics::RaftDataMetrics;
use openraft::metrics::RaftServerMetrics;
use serde::Deserialize;
use serde::Serialize;

use crate::MatchEngineNodeId;
use crate::MatchEngineTypeConfig;
use crate::app::MatchEngineApp;
use crate::network::admission::AdmissionStatus;
use crate::network::grpc::metrics::TransportMetricsSnapshot;
use crate::network::read_policy::ReadPath;
use matchengine_service::LatencySnapshot;
use matchengine_service::LatencySummary;

/// Serializable representation of linearizer data for follower reads.
///
/// Openraft 0.10.2 keeps the no-op and committed log IDs separate so a
/// follower can rebuild the exact read boundary. Both belong to the leader
/// that authorized the read; the follower waits for the maximum of the two.
/// This is an internal wire payload; changing its fields requires upgrading
/// every voter together.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinearizerData {
    pub node_id: MatchEngineNodeId,
    pub noop_log_id: LogIdOf<MatchEngineTypeConfig>,
    pub committed: Option<LogIdOf<MatchEngineTypeConfig>>,
    pub applied: Option<LogIdOf<MatchEngineTypeConfig>>,
}

/// Extended `/metrics` payload: Raft metrics plus OpenRaft's data/server
/// counters, process-local transport counters, per-hop latency summaries and,
/// in `profiling` builds, the runtime histogram summary.
///
/// The Raft fields stay flattened at the top level so existing consumers of
/// `GET /metrics` keep deserializing `RaftMetrics` unchanged. `runtime_stats`
/// is `null` unless the crate is built with `--features profiling`; `latency`
/// carries cumulative hop summaries, while `GET /latency/status` returns the
/// full fixed-bucket snapshot for interval diffs.
#[derive(Debug, Serialize)]
pub struct MetricsResponse {
    #[serde(flatten)]
    pub raft: RaftMetrics<MatchEngineTypeConfig>,
    pub data_metrics: RaftDataMetrics<MatchEngineTypeConfig>,
    pub server_metrics: RaftServerMetrics<MatchEngineTypeConfig>,
    pub transport_metrics: TransportMetricsSnapshot,
    pub latency: LatencySummary,
    pub runtime_stats: Option<String>,
}

/// Reports the full per-hop latency bucket snapshot for interval diffs.
///
/// `GET /metrics` carries compact quantile summaries; this endpoint returns
/// the cumulative fixed-bucket counts so a benchmark can subtract consecutive
/// snapshots and recover per-window quantiles without resetting the process.
#[get("/latency/status")]
pub async fn latency_status(app: Data<MatchEngineApp>) -> actix_web::Result<impl Responder> {
    let snapshot: LatencySnapshot = app.latency.snapshot();
    Ok(Json(snapshot))
}

// --- Cluster management

/// Rejects membership changes that would leave fewer voters than configured.
///
/// The binary sets `min_voters = 4` when WAL fsync is disabled, so a committed
/// entry is on at least three nodes and one node's unsynced tail loss leaves at
/// least two copies.
fn ensure_min_voters(app: &MatchEngineApp, voters: usize) -> actix_web::Result<()> {
    if voters < app.min_voters {
        return Err(actix_web::error::ErrorBadRequest(format!(
            "cluster has {voters} voters; at least {} are required while WAL fsync is disabled",
            app.min_voters
        )));
    }
    Ok(())
}

/// Add a node as **Learner**.
///
/// A Learner receives log replication from the leader but does not vote.
/// This should be done before adding a node as a member into the cluster
/// (by calling `change-membership`)
#[post("/add-learner")]
pub async fn add_learner(
    app: Data<MatchEngineApp>,
    req: Json<(MatchEngineNodeId, String)>,
) -> actix_web::Result<impl Responder> {
    let node_id = req.0.0;
    let node = BasicNode {
        addr: req.0.1.clone(),
    };
    let res = match app.raft.add_learner(node_id, node, true).await.decompose() {
        Ok(res) => res,
        Err(error) => {
            tracing::error!(%error, "add learner failed");
            return Err(actix_web::error::ErrorInternalServerError(
                error.to_string(),
            ));
        }
    };
    Ok(Json(res))
}

/// Changes specified learners to members, or remove members.
#[post("/change-membership")]
pub async fn change_membership(
    app: Data<MatchEngineApp>,
    req: Json<BTreeSet<MatchEngineNodeId>>,
) -> actix_web::Result<impl Responder> {
    ensure_min_voters(&app, req.0.len())?;
    let res = match app.raft.change_membership(req.0, false).await.decompose() {
        Ok(res) => res,
        Err(error) => {
            tracing::error!(%error, "change membership failed");
            return Err(actix_web::error::ErrorInternalServerError(
                error.to_string(),
            ));
        }
    };
    Ok(Json(res))
}

/// Initialize a single-node cluster if the `req` is empty vec.
/// Otherwise initialize a cluster with the `req` specified vec of node-id and node-address
#[post("/init")]
pub async fn init(
    app: Data<MatchEngineApp>,
    req: Json<Vec<(MatchEngineNodeId, String)>>,
) -> actix_web::Result<impl Responder> {
    let mut nodes = BTreeMap::new();
    if req.0.is_empty() {
        nodes.insert(
            app.id,
            BasicNode {
                addr: app.addr.clone(),
            },
        );
    } else {
        for (id, addr) in req.0.into_iter() {
            nodes.insert(id, BasicNode { addr });
        }
    };
    ensure_min_voters(&app, nodes.len())?;
    let res = match app.raft.initialize(nodes).await.decompose() {
        Ok(res) => res,
        Err(error) => {
            tracing::error!(%error, "initialize failed");
            return Err(actix_web::error::ErrorInternalServerError(
                error.to_string(),
            ));
        }
    };
    Ok(Json(res))
}

/// Reports the configured read policy and per-endpoint lease/fallback counters.
#[get("/read-policy/status")]
pub async fn read_policy_status(app: Data<MatchEngineApp>) -> actix_web::Result<impl Responder> {
    Ok(Json(app.read_policy.status()))
}

/// Reports the write admission limit and in-flight/peak/admitted/rejected counters.
#[get("/admission/status")]
pub async fn admission_status(app: Data<MatchEngineApp>) -> actix_web::Result<impl Responder> {
    let status: AdmissionStatus = app.admission.status();
    Ok(Json(status))
}

/// Get the latest metrics of the cluster
///
/// Returns the existing `RaftMetrics` fields at the top level, plus
/// `data_metrics`, `server_metrics` and (with `--features profiling`)
/// `runtime_stats`. The response keeps the `{"Ok": ...}` envelope used by the
/// other management endpoints.
#[get("/metrics")]
pub async fn metrics(app: Data<MatchEngineApp>) -> actix_web::Result<impl Responder> {
    let raft = app.raft.metrics().borrow_watched().clone();
    let data_metrics = app.raft.data_metrics().borrow_watched().clone();
    let server_metrics = app.raft.server_metrics().borrow_watched().clone();

    #[cfg(feature = "profiling")]
    let runtime_stats = app
        .raft
        .runtime_stats()
        .await
        .ok()
        .map(|stats| stats.display().to_string());
    #[cfg(not(feature = "profiling"))]
    let runtime_stats: Option<String> = None;

    let res: Result<MetricsResponse, Infallible> = Ok(MetricsResponse {
        raft,
        data_metrics,
        server_metrics,
        transport_metrics: app.transport.snapshot(),
        latency: app.latency.summary(),
        runtime_stats,
    });
    Ok(Json(res))
}

/// Get linearizer data for performing linearizable reads on followers
///
/// This endpoint is used by followers to obtain linearizer data from the leader.
/// The follower can then reconstruct a Linearizer and wait for its local state
/// machine to catch up before performing a linearizable read.
#[post("/get_linearizer")]
pub async fn get_linearizer(app: Data<MatchEngineApp>) -> actix_web::Result<impl Responder> {
    let linearizer = match app
        .read_policy
        .linearizer(&app.raft, ReadPath::GetLinearizer)
        .await
    {
        Ok(linearizer) => linearizer,
        Err(error) => {
            tracing::error!(%error, "get linearizer failed");
            return Err(actix_web::error::ErrorInternalServerError(
                error.to_string(),
            ));
        }
    };

    let data = match linearizer {
        Ok(lin) => {
            let data = LinearizerData {
                node_id: *lin.node_id(),
                noop_log_id: *lin.noop_log_id(),
                committed: lin.committed().copied(),
                applied: lin.applied().copied(),
            };
            Ok(data)
        }
        Err(e) => Err(e),
    };

    Ok(Json(data))
}
