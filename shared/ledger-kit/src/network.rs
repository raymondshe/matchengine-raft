//! Product-generic ledger Raft helpers.

use std::sync::Arc;

use futures::Future;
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

/// A placeholder network for single-node clusters and tests. OpenRaft still
/// requires a `RaftNetworkFactory`; every peer RPC fails closed with
/// `Unreachable` rather than pretending a peer exists.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopNetworkFactory;

#[derive(Clone, Copy, Debug, Default)]
pub struct NoopNetwork;

impl<C: RaftTypeConfig> RaftNetworkFactory<C> for NoopNetworkFactory {
    type Network = NoopNetwork;

    async fn new_client(&mut self, _target: C::NodeId, _node: &C::Node) -> Self::Network {
        NoopNetwork
    }
}

impl<C: RaftTypeConfig> RaftNetworkV2<C> for NoopNetwork {
    type SnapshotData = Arc<[u8]>;

    async fn append_entries(
        &mut self,
        _rpc: AppendEntriesRequest<C>,
        _option: RPCOption,
    ) -> Result<AppendResult<C>, RPCError<C>> {
        Err(unreachable())
    }

    async fn vote(
        &mut self,
        _rpc: VoteRequest<C>,
        _option: RPCOption,
    ) -> Result<VoteResponse<C>, RPCError<C>> {
        Err(unreachable())
    }

    async fn pre_vote(
        &mut self,
        _rpc: VoteRequest<C>,
        _option: RPCOption,
    ) -> Result<VoteResponse<C>, RPCError<C>> {
        Err(unreachable())
    }

    async fn full_snapshot(
        &mut self,
        _vote: openraft::alias::VoteOf<C>,
        _snapshot: openraft::alias::SnapshotOf<C, Self::SnapshotData>,
        _cancel: impl Future<Output = ReplicationClosed> + openraft::OptionalSend + 'static,
        _option: RPCOption,
    ) -> Result<SnapshotResponse<C>, StreamingError<C>> {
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
