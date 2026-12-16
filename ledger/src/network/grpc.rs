//! gRPC Raft transport for the ledger, re-exported from the shared kit.

use std::net::SocketAddr;

use matchengine_ledger_kit::raft_grpc::RaftGrpcNetwork;
use matchengine_ledger_kit::raft_grpc::RaftGrpcNetworkFactory;
pub use matchengine_ledger_kit::raft_grpc::RaftServerHandle;

use crate::LedgerRaft;
use crate::LedgerTypeConfig;

pub use matchengine_ledger_kit::raft_grpc::LedgerRaftProto;
pub use matchengine_ledger_kit::raft_grpc::MAX_MESSAGE_SIZE;
pub use matchengine_ledger_kit::raft_grpc::MAX_SNAPSHOT_BYTES;
pub use matchengine_ledger_kit::raft_grpc::noop_factory;
pub use matchengine_ledger_kit::raft_grpc::pb_ledger as pb;

pub type LedgerGrpcNetwork = RaftGrpcNetwork<LedgerTypeConfig, LedgerRaftProto>;
pub type LedgerGrpcNetworkFactory = RaftGrpcNetworkFactory<LedgerTypeConfig, LedgerRaftProto>;

/// Binds and serves the ledger Raft gRPC transport.
pub async fn spawn_server(raft: LedgerRaft, addr: SocketAddr) -> std::io::Result<RaftServerHandle> {
    matchengine_ledger_kit::raft_grpc::ledger_raft::spawn_server(raft, addr, MAX_SNAPSHOT_BYTES)
        .await
}
