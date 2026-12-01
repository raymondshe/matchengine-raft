//! A placeholder network for the first single-node ledger slice.
//!
//! OpenRaft still requires a `RaftNetworkFactory`, but a one-voter cluster
//! never sends a peer RPC. A real gRPC transport is added in the next slice;
//! every method here fails closed with `Unreachable` rather than pretending a
//! peer exists.

use std::sync::Arc;

use futures::Future;
use openraft::BasicNode;
use openraft::RaftTypeConfig;
use openraft::error::RPCError;
use openraft::error::ReplicationClosed;
use openraft::error::StreamingError;
use openraft::error::Unreachable;
use openraft::network::RPCOption;
use openraft::network::RaftNetworkFactory;
use openraft::network::RaftNetworkV2;
use openraft::raft::AppendEntriesRequest;
use openraft::raft::AppendResult;
use openraft::raft::SnapshotResponse;
use openraft::raft::VoteRequest;
use openraft::raft::VoteResponse;

use crate::LedgerTypeConfig;

pub mod grpc;

pub struct NoopNetworkFactory;

pub struct NoopNetwork;

impl RaftNetworkFactory<LedgerTypeConfig> for NoopNetworkFactory {
    type Network = NoopNetwork;

    async fn new_client(&mut self, _target: u64, _node: &BasicNode) -> Self::Network {
        NoopNetwork
    }
}

impl RaftNetworkV2<LedgerTypeConfig> for NoopNetwork {
    type SnapshotData = Arc<[u8]>;

    async fn append_entries(
        &mut self,
        _rpc: AppendEntriesRequest<LedgerTypeConfig>,
        _option: RPCOption,
    ) -> Result<AppendResult<LedgerTypeConfig>, RPCError<LedgerTypeConfig>> {
        Err(unreachable())
    }

    async fn vote(
        &mut self,
        _rpc: VoteRequest<LedgerTypeConfig>,
        _option: RPCOption,
    ) -> Result<VoteResponse<LedgerTypeConfig>, RPCError<LedgerTypeConfig>> {
        Err(unreachable())
    }

    async fn pre_vote(
        &mut self,
        _rpc: VoteRequest<LedgerTypeConfig>,
        _option: RPCOption,
    ) -> Result<VoteResponse<LedgerTypeConfig>, RPCError<LedgerTypeConfig>> {
        Err(unreachable())
    }

    async fn full_snapshot(
        &mut self,
        _vote: openraft::alias::VoteOf<LedgerTypeConfig>,
        _snapshot: openraft::alias::SnapshotOf<LedgerTypeConfig, Self::SnapshotData>,
        _cancel: impl Future<Output = ReplicationClosed> + openraft::OptionalSend + 'static,
        _option: RPCOption,
    ) -> Result<SnapshotResponse<LedgerTypeConfig>, StreamingError<LedgerTypeConfig>> {
        Err(StreamingError::Unreachable(Unreachable::from_string(
            "ledger has no peer network in the single-node slice",
        )))
    }
}

fn unreachable<C: RaftTypeConfig>() -> RPCError<C> {
    RPCError::Unreachable(Unreachable::from_string(
        "ledger has no peer network in the single-node slice",
    ))
}
