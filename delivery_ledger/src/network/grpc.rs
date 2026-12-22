//! gRPC Raft transport for the delivery ledger, re-exported from the shared kit.

use std::net::SocketAddr;

use matchengine_ledger_kit::raft_grpc::RaftGrpcNetwork;
use matchengine_ledger_kit::raft_grpc::RaftGrpcNetworkFactory;

use crate::LedgerRaft;
use crate::LedgerTypeConfig;

pub use matchengine_ledger_kit::raft_grpc::DeliveryRaftProto;
pub use matchengine_ledger_kit::raft_grpc::MAX_MESSAGE_SIZE;
pub use matchengine_ledger_kit::raft_grpc::MAX_SNAPSHOT_BYTES;
pub use matchengine_ledger_kit::raft_grpc::RaftServerHandle;
pub use matchengine_ledger_kit::raft_grpc::noop_factory;
pub use matchengine_ledger_kit::raft_grpc::pb_delivery as pb;

pub type LedgerGrpcNetwork = RaftGrpcNetwork<LedgerTypeConfig, DeliveryRaftProto>;
pub type LedgerGrpcNetworkFactory = RaftGrpcNetworkFactory<LedgerTypeConfig, DeliveryRaftProto>;

/// Binds and serves the ledger Raft gRPC transport.
pub async fn spawn_server(raft: LedgerRaft, addr: SocketAddr) -> std::io::Result<RaftServerHandle> {
    spawn_server_with_snapshot_limit(raft, addr, MAX_SNAPSHOT_BYTES).await
}

/// Serves the Raft transport with an explicit received-snapshot cap.
pub async fn spawn_server_with_snapshot_limit(
    raft: LedgerRaft,
    addr: SocketAddr,
    max_snapshot_bytes: usize,
) -> std::io::Result<RaftServerHandle> {
    matchengine_ledger_kit::raft_grpc::delivery_raft::spawn_server(raft, addr, max_snapshot_bytes)
        .await
}
