//! Redirect helpers shared by the ledger gRPC API servers.

use openraft::BasicNode;
use openraft::RaftTypeConfig;
use openraft::error::ForwardToLeader;
use tonic::Status;
use tonic::metadata::MetadataValue;

/// Derives the leader's API address from its Raft address. The leader's API
/// port is `raft_port - api_port_offset`; `offset == 0` keeps the uniform
/// `api_port` fallback. The Kubernetes layout is offset 1 (Raft 7201, API
/// 7200); a same-host multi-port layout declares its own offset, for example
/// 100 for Raft 7200/7201/7202 and API 7100/7101/7102.
pub fn api_addr_from_raft(raft_addr: &str, api_port: u16, api_port_offset: u16) -> String {
    match raft_addr.rsplit_once(':') {
        Some((host, port)) => {
            let port = if api_port_offset == 0 {
                api_port
            } else {
                port.parse::<u16>()
                    .ok()
                    .and_then(|port| port.checked_sub(api_port_offset))
                    .filter(|port| *port > 0)
                    .unwrap_or(api_port)
            };
            format!("{host}:{port}")
        }
        None => raft_addr.to_string(),
    }
}

/// Builds the typed `not leader` status with the leader's id and API address
/// in metadata, so a leader-aware client can re-dial it directly.
pub fn forward_status<C: RaftTypeConfig<Node = BasicNode>>(
    forward: ForwardToLeader<C>,
    api_port: u16,
    api_port_offset: u16,
) -> Status {
    let mut status = Status::failed_precondition("not leader");
    if let Some(leader_id) = forward.leader_id
        && let Ok(value) = MetadataValue::try_from(leader_id.to_string())
    {
        status.metadata_mut().insert("leader-id", value);
    }
    if let Some(node) = forward.leader_node {
        let api_addr = api_addr_from_raft(&node.addr, api_port, api_port_offset);
        if let Ok(value) = MetadataValue::try_from(api_addr.as_str()) {
            status.metadata_mut().insert("leader-addr", value);
        }
    }
    status
}

#[cfg(test)]
mod tests {
    use openraft::BasicNode;
    use openraft::declare_raft_types;
    use openraft::error::ForwardReason;

    use super::*;

    declare_raft_types!(
        pub TestConfig:
            D = u64,
            R = u64,
            Node = BasicNode,
    );

    #[test]
    fn redirect_uses_the_raft_port_offset() {
        assert_eq!(
            "ledger-ha-1.ledger-ha-headless.match-eu-1.svc.cluster.local:7100",
            api_addr_from_raft(
                "ledger-ha-1.ledger-ha-headless.match-eu-1.svc.cluster.local:7101",
                7100,
                1
            )
        );
        assert_eq!(
            "127.0.0.1:7100",
            api_addr_from_raft("127.0.0.1:7200", 7100, 100)
        );
        assert_eq!(
            "127.0.0.1:7101",
            api_addr_from_raft("127.0.0.1:7201", 7101, 100)
        );
        assert_eq!(
            "127.0.0.1:7100",
            api_addr_from_raft("127.0.0.1:7201", 7100, 0)
        );
        assert_eq!("no-port", api_addr_from_raft("no-port", 7100, 1));
        // A port smaller than the offset falls back to the uniform API port.
        assert_eq!(
            "127.0.0.1:7100",
            api_addr_from_raft("127.0.0.1:5", 7100, 100)
        );
    }

    #[test]
    fn forward_status_carries_leader_hints() {
        let status = forward_status(
            ForwardToLeader::<TestConfig> {
                leader_id: Some(1),
                leader_node: Some(BasicNode::new("127.0.0.1:7201")),
                reason: ForwardReason::NotLeader,
            },
            7201,
            100,
        );
        assert_eq!(status.code(), tonic::Code::FailedPrecondition);
        assert_eq!(status.message(), "not leader");
        assert_eq!(status.metadata().get("leader-id").unwrap(), "1");
        assert_eq!(
            status.metadata().get("leader-addr").unwrap(),
            "127.0.0.1:7101"
        );

        let no_leader = forward_status(
            ForwardToLeader::<TestConfig> {
                leader_id: None,
                leader_node: None,
                reason: ForwardReason::NotLeader,
            },
            7200,
            1,
        );
        assert!(no_leader.metadata().get("leader-id").is_none());
        assert!(no_leader.metadata().get("leader-addr").is_none());
    }
}
