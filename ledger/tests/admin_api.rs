//! Bootstrap and membership RPCs, including a leadership transfer.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_ledger::LedgerCommand;
use matchengine_ledger::LedgerLogStore;
use matchengine_ledger::LedgerRaft;
use matchengine_ledger::LedgerStateMachine;
use matchengine_ledger::api;
use matchengine_ledger::client::LedgerClient;
use matchengine_ledger::network::grpc::LedgerGrpcNetworkFactory;
use matchengine_ledger::network::grpc::RaftServerHandle;
use matchengine_ledger::network::grpc::spawn_server;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use openraft::async_runtime::WatchReceiver;

struct TestNode {
    dir: PathBuf,
    raft: LedgerRaft,
    state_machine: LedgerStateMachine,
    server: RaftServerHandle,
    api: api::ApiHandle,
}

fn unique_dir(id: u64) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "matchengine-ledger-admin-{}-{stamp}-{id}",
        std::process::id()
    ))
}

async fn spawn_node(id: u64) -> TestNode {
    let dir = unique_dir(id);
    std::fs::create_dir_all(&dir).unwrap();
    let log =
        LedgerLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = LedgerStateMachine::open(dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "ledger-admin-test".to_string(),
        election_timeout_min: 1500,
        election_timeout_max: 3000,
        heartbeat_interval: 500,
        enable_pre_vote: Some(true),
        snapshot_policy: openraft::SnapshotPolicy::Never,
        ..Default::default()
    };
    let config = Arc::new(config.validate().unwrap());
    let raft = openraft::Raft::new(
        id,
        config,
        LedgerGrpcNetworkFactory::new(id),
        log,
        state_machine.clone(),
    )
    .await
    .unwrap();
    let server = spawn_server(
        raft.clone(),
        std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
    )
    .await
    .unwrap();
    let api = api::spawn_at(
        raft.clone(),
        state_machine.clone(),
        std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        1,
    )
    .await
    .unwrap();
    TestNode {
        dir,
        raft,
        state_machine,
        server,
        api,
    }
}

async fn shutdown(node: TestNode) {
    node.api.shutdown().await;
    node.raft.shutdown().await.unwrap();
    node.server.shutdown().await;
    let _ = std::fs::remove_dir_all(node.dir);
}

async fn wait_leader(raft: &LedgerRaft, leader: u64) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if raft.metrics().borrow_watched().current_leader == Some(leader) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "ledger did not elect {leader}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn admin_bootstraps_adds_a_learner_changes_membership_and_transfers() {
    let n1 = spawn_node(1).await;
    let n2 = spawn_node(2).await;
    let mut client = LedgerClient::connect_uri(&format!("http://{}", n1.api.addr))
        .await
        .unwrap();

    client
        .admin_init(&[(1, n1.server.addr.to_string())])
        .await
        .unwrap();
    wait_leader(&n1.raft, 1).await;

    let deposit = LedgerCommand::Deposit {
        user: 1,
        asset: 1,
        amount: Fixed::from_units(10),
        external_ref: 1,
    };
    client.submit(&deposit).await.unwrap();
    client
        .submit(&LedgerCommand::Deposit {
            user: 1,
            asset: 2,
            amount: Fixed::from_units(1_000),
            external_ref: 3,
        })
        .await
        .unwrap();

    // Create a pending outbox record and claim it before the leadership
    // transfer. The lease must be replicated so the new leader cannot hand the
    // same record to a different dispatcher.
    let mut engine_order = Order::new(
        OrderSide::Buy,
        Fixed::from_units(100),
        Fixed::from_units(1),
        0,
    );
    engine_order.symbol_id = 1;
    client
        .submit(&LedgerCommand::PlaceIntent {
            order_id: 100,
            client_key: 100,
            user: 1,
            target: 1,
            side: matchengine_ledger::types::OrderSide::Buy,
            base_asset: 1,
            quote_asset: 2,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            hold_id: 101,
            hold_asset: 2,
            hold_amount: Fixed::from_units(100),
            engine_order,
        })
        .await
        .unwrap();
    let claimed = client
        .claim_outbox(11, 1_000, 5_000, 10, &[1])
        .await
        .unwrap();
    assert_eq!(1, claimed.len(), "{claimed:?}");

    client
        .admin_add_learner(2, &n2.server.addr.to_string(), true)
        .await
        .unwrap();
    client.admin_change_membership(&[1, 2]).await.unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while n2.state_machine.state().await.available(1, 1) != Fixed::from_units(10) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "learner did not apply the initial deposit"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    client.admin_transfer_leader(2).await.unwrap();
    wait_leader(&n2.raft, 2).await;

    let mut leader_client = LedgerClient::connect_uri(&format!("http://{}", n2.api.addr))
        .await
        .unwrap();
    // A write that lands in the transfer window can get
    // `ForwardToLeader { leader_id: None }` from the new leader before it has
    // established the term; the client follows hints, not a missing one, so
    // retry the claim until the new leader serves it. Workers retry at their
    // poll cadence in production.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let blocked = loop {
        match leader_client.claim_outbox(12, 1_100, 5_000, 10, &[1]).await {
            Ok(records) => break records,
            Err(error) => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "claim after failover failed: {error}"
                );
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    };
    assert!(
        blocked.is_empty(),
        "a replicated lease must block a different worker after failover"
    );
    assert_eq!(
        1,
        leader_client
            .claim_outbox(11, 1_100, 5_000, 10, &[1])
            .await
            .unwrap()
            .len(),
        "the lease owner must be able to renew after failover"
    );
    let second = leader_client
        .submit(&LedgerCommand::Deposit {
            user: 1,
            asset: 1,
            amount: Fixed::from_units(5),
            external_ref: 2,
        })
        .await
        .unwrap();
    assert!(second.is_ok());

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let n1_state = n1.state_machine.state().await;
        let n2_state = n2.state_machine.state().await;
        if n1_state.available(1, 1) == Fixed::from_units(15)
            && n2_state.available(1, 1) == Fixed::from_units(15)
        {
            n1_state.validate().unwrap();
            n2_state.validate().unwrap();
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "voters did not converge after the transfer"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    shutdown(n2).await;
    shutdown(n1).await;
}
