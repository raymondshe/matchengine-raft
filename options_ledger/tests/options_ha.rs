//! Three-voter options-ledger HA: the leader-aware client follows a leader kill.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_options_ledger::OptionLogStore;
use matchengine_options_ledger::OptionRaft;
use matchengine_options_ledger::OptionStateMachine;
use matchengine_options_ledger::api;
use matchengine_options_ledger::api::ApiHandle;
use matchengine_options_ledger::client::OptionLedgerClient;
use matchengine_options_ledger::network::grpc::LedgerGrpcNetworkFactory;
use matchengine_options_ledger::network::grpc::RaftServerHandle;
use matchengine_options_ledger::network::grpc::spawn_server_with_snapshot_limit;
use matchengine_options_ledger::types::ExerciseStyle;
use matchengine_options_ledger::types::OptionCommand;
use matchengine_options_ledger::types::OptionContractSpec;
use matchengine_options_ledger::types::OptionRight;
use matchengine_options_ledger::types::SettlementStyle;
use matchengine_options_ledger::types::asset_id;
use matchengine_raft::order_book::Fixed;
use openraft::BasicNode;
use openraft::async_runtime::WatchReceiver;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

const API_PORT_OFFSET: u16 = 100;

fn usd() -> u32 {
    asset_id("USD")
}

fn unique_dir() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-options-ha-{}-{stamp}-{counter}",
        std::process::id()
    ))
}

fn contract() -> OptionContractSpec {
    OptionContractSpec {
        contract_id: 1,
        target: 1,
        symbol_id: 1,
        underlying_id: asset_id("QQQ"),
        contract_multiplier: Fixed::from_units(100),
        quote_asset: asset_id("USD"),
        settlement_asset: asset_id("USD"),
        premium_asset: asset_id("USD"),
        expiry_ts: 1_800_000_000_000,
        last_trade_ts: 1_799_999_000_000,
        settlement_ts: 1_800_000_100_000,
        strike: Fixed::from_units(500),
        right: OptionRight::Call,
        exercise_style: ExerciseStyle::European,
        settlement_style: SettlementStyle::Cash,
        price_tick: Fixed::from_units(1) / Fixed::from_units(100),
        qty_step: Fixed::from_units(1),
        min_order: Fixed::from_units(1),
        max_order: Fixed::from_units(1_000),
        max_position: Fixed::from_units(1_000),
        max_exercise: Fixed::from_units(1_000),
        status: matchengine_options_ledger::types::ContractStatus::Trading,
        auto_exercise: true,
        price_band_bps: 500,
        max_leverage: 5,
        margin_tiers: Vec::new(),
        maker_fee_rate: Fixed::ZERO,
        taker_fee_rate: Fixed::ZERO,
        exercise_fee_rate: Fixed::ZERO,
        settlement_fee_rate: Fixed::ZERO,
        insurance_pool: 1,
    }
}

struct Node {
    id: u64,
    dir: PathBuf,
    raft: OptionRaft,
    api: ApiHandle,
    raft_server: RaftServerHandle,
}

async fn open_node(id: u64, api_port: u16, raft_port: u16) -> Node {
    open_node_at(unique_dir(), id, api_port, raft_port).await
}

async fn open_node_at(dir: PathBuf, id: u64, api_port: u16, raft_port: u16) -> Node {
    open_node_with_election(dir, id, api_port, raft_port, 300, 600).await
}

async fn open_node_with_election(
    dir: PathBuf,
    id: u64,
    api_port: u16,
    raft_port: u16,
    election_timeout_min: u64,
    election_timeout_max: u64,
) -> Node {
    std::fs::create_dir_all(&dir).unwrap();
    let log =
        OptionLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = OptionStateMachine::open(dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "options-ha-test".to_string(),
        election_timeout_min,
        election_timeout_max,
        heartbeat_interval: 100,
        enable_pre_vote: Some(true),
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
    let raft_server = spawn_server_with_snapshot_limit(
        raft.clone(),
        SocketAddr::from(([127, 0, 0, 1], raft_port)),
        1 << 20,
    )
    .await
    .unwrap();
    let api = api::spawn_at(
        raft.clone(),
        state_machine,
        SocketAddr::from(([127, 0, 0, 1], api_port)),
        API_PORT_OFFSET,
    )
    .await
    .unwrap();
    Node {
        id,
        dir,
        raft,
        api,
        raft_server,
    }
}

/// Stop a node without deleting its data directory, so a test can reopen the
/// same Raft id on the same log/snapshot.
async fn stop_node(node: Node) -> PathBuf {
    let dir = node.dir.clone();
    node.api.shutdown().await;
    node.raft_server.shutdown().await;
    node.raft.shutdown().await.unwrap();
    dir
}

async fn close_node(node: Node) {
    let dir = stop_node(node).await;
    let _ = std::fs::remove_dir_all(dir);
}

fn current_leader(nodes: &[Node]) -> Option<u64> {
    nodes
        .iter()
        .find_map(|node| node.raft.metrics().borrow_watched().current_leader)
}

async fn wait_leader(nodes: &[Node], timeout: Duration) -> u64 {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(leader) = current_leader(nodes)
            && nodes.iter().any(|node| {
                node.id == leader
                    && node.raft.metrics().borrow_watched().current_leader == Some(leader)
            })
        {
            return leader;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "option HA cluster did not elect a leader"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn late_learner_installs_the_purged_log_snapshot() {
    let node1 = open_node(1, 27_401, 27_451).await;
    node1
        .raft
        .initialize(BTreeMap::from([(1, BasicNode::new("127.0.0.1:27451"))]))
        .await
        .unwrap();
    assert_eq!(
        wait_leader(std::slice::from_ref(&node1), Duration::from_secs(10)).await,
        1
    );
    let client = OptionLedgerClient::connect_lazy_uri("127.0.0.1:27401").unwrap();
    assert!(
        client
            .submit(&OptionCommand::ConfigureContract { spec: contract() })
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        client
            .credit_collateral(1, 7, usd(), Fixed::from_units(1_000))
            .await
            .unwrap()
            .is_ok()
    );
    node1.raft.trigger().snapshot().await.unwrap();
    let snapshot = loop {
        if let Some(snapshot) = node1.raft.metrics().borrow_watched().snapshot {
            break snapshot;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    node1
        .raft
        .trigger()
        .purge_log(snapshot.index)
        .await
        .unwrap();

    // The learner starts with an empty state machine; the purged log forces
    // the snapshot-install path before it can read the contract.
    let node2 = open_node(2, 27_402, 27_452).await;
    client
        .add_learner(2, "127.0.0.1:27452", true)
        .await
        .unwrap();
    let learner = OptionLedgerClient::connect_lazy_uri("127.0.0.1:27402").unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if learner
            .contract(1)
            .await
            .unwrap()
            .is_some_and(|spec| spec.contract_id == 1)
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "learner did not install the snapshot"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        learner.account(7, usd()).await.unwrap().available,
        Fixed::from_units(1_000)
    );
    client.change_membership(&[1, 2], true).await.unwrap();

    for node in [node1, node2] {
        node.api.shutdown().await;
        node.raft_server.shutdown().await;
        node.raft.shutdown().await.unwrap();
        let _ = std::fs::remove_dir_all(&node.dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn leader_aware_client_follows_a_three_voter_leader_kill() {
    let base: u16 = 27_100;
    let raft_base: u16 = 27_200;
    let mut nodes = Vec::new();
    for id in 1..=3 {
        nodes.push(open_node(id, base + id as u16, raft_base + id as u16).await);
    }
    let members = BTreeMap::from([
        (1, BasicNode::new(format!("127.0.0.1:{}", raft_base + 1))),
        (2, BasicNode::new(format!("127.0.0.1:{}", raft_base + 2))),
        (3, BasicNode::new(format!("127.0.0.1:{}", raft_base + 3))),
    ]);
    nodes[0].raft.initialize(members).await.unwrap();
    let first_leader = wait_leader(&nodes, Duration::from_secs(10)).await;

    let api_members: Vec<String> = (1..=3)
        .map(|id| format!("127.0.0.1:{}", base + id))
        .collect();
    let client = OptionLedgerClient::connect_lazy_uris(&api_members).unwrap();
    assert!(
        client
            .submit(&OptionCommand::ConfigureContract { spec: contract() })
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        client
            .credit_collateral(1, 7, usd(), Fixed::from_units(1_000))
            .await
            .unwrap()
            .is_ok()
    );
    assert_eq!(
        client.account(7, usd()).await.unwrap().available,
        Fixed::from_units(1_000)
    );

    // A member-local postcard read serves from a follower once replication
    // reaches it; the same client path is used by risk/OI hot reads.
    let follower_id = (1..=3)
        .find(|id| *id != first_leader)
        .expect("a follower exists");
    let follower_addr = format!("127.0.0.1:{}", base + follower_id as u16);
    let follower_client = OptionLedgerClient::connect_lazy_uri(&follower_addr).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(spec) = follower_client.contract(1).await.unwrap() {
            assert_eq!(spec.contract_id, 1);
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "follower did not apply the contract for a local read"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Leave a real pending submit outbox record that the new leader must
    // serve to a worker after the failover.
    assert!(
        client
            .credit_collateral(30, 11, usd(), Fixed::from_units(20_000))
            .await
            .unwrap()
            .is_ok()
    );
    let mut engine_order = matchengine_raft::order_book::Order::new(
        matchengine_raft::order_book::OrderSide::Buy,
        Fixed::from_units(100),
        Fixed::from_units(1),
        0,
    );
    engine_order.symbol_id = 1;
    assert!(
        client
            .submit(&OptionCommand::PlaceOptionIntent {
                order_id: 900,
                client_key: 900,
                user: 11,
                contract: 1,
                side: matchengine_options_ledger::types::OrderSide::Buy,
                price: Fixed::from_units(100),
                volume: Fixed::from_units(1),
                margin_mode: matchengine_options_ledger::types::MarginMode::Standard,
                requested_leverage: 5,
                expected_risk_epoch: 0,
                max_initial_margin: Fixed::ZERO,
                reduce_only: false,
                hold_id: 900,
                now_ms: 1,
                engine_order,
            })
            .await
            .unwrap()
            .is_ok()
    );

    let leader_index = nodes
        .iter()
        .position(|node| node.id == first_leader)
        .expect("leader is one of the voters");
    let leader = nodes.remove(leader_index);
    leader.api.shutdown().await;
    leader.raft_server.shutdown().await;
    leader.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&leader.dir);

    let second_leader = wait_leader(&nodes, Duration::from_secs(15)).await;
    assert_ne!(second_leader, first_leader);

    // A read and a write through the same client must cross the dead cached
    // leader and follow the new leader's redirect.
    let account = client.account(7, usd()).await.unwrap();
    assert_eq!(account.available, Fixed::from_units(1_000));

    assert!(
        client
            .credit_collateral(2, 8, usd(), Fixed::from_units(1_000))
            .await
            .unwrap()
            .is_ok()
    );
    assert_eq!(
        client.account(8, usd()).await.unwrap().available,
        Fixed::from_units(1_000)
    );

    // The replicated claim path is also leader-aware and returns the pending
    // record written before the kill.
    let claimed = client.claim_outbox(1, 1, 1_000, 8, &[1]).await.unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].order_id, 900);
    assert!(matches!(
        claimed[0].kind,
        matchengine_options_ledger::types::OutboxKind::Submit
    ));

    let responses = client
        .submit_batch(&[
            OptionCommand::CreditCollateral {
                transfer_id: 3,
                user: 9,
                asset: usd(),
                amount: Fixed::from_units(1_000),
            },
            OptionCommand::CreditCollateral {
                transfer_id: 4,
                user: 10,
                asset: usd(),
                amount: Fixed::from_units(1_000),
            },
        ])
        .await
        .unwrap();
    assert_eq!(responses.len(), 2);
    assert!(responses.iter().all(|response| response.is_ok()));
    assert_eq!(
        client.account(9, usd()).await.unwrap().available,
        Fixed::from_units(1_000)
    );

    for node in nodes {
        node.api.shutdown().await;
        node.raft_server.shutdown().await;
        node.raft.shutdown().await.unwrap();
        let _ = std::fs::remove_dir_all(&node.dir);
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_voter_scales_to_three_and_survives_a_leader_kill() {
    let base: u16 = 27_111;
    let raft_base: u16 = 27_211;
    let mut nodes = Vec::new();
    for id in 1..=3 {
        nodes.push(open_node(id, base + id as u16, raft_base + id as u16).await);
    }
    // Start the existing cell as a single voter, then add the two fresh pods
    // through the leader's admin RPCs.
    nodes[0]
        .raft
        .initialize(BTreeMap::from([(
            1,
            BasicNode::new(format!("127.0.0.1:{}", raft_base + 1)),
        )]))
        .await
        .unwrap();
    assert_eq!(wait_leader(&nodes, Duration::from_secs(10)).await, 1);

    let api_members: Vec<String> = (1..=3)
        .map(|id| format!("127.0.0.1:{}", base + id))
        .collect();
    let client = OptionLedgerClient::connect_lazy_uris(&api_members).unwrap();
    assert!(
        client
            .submit(&OptionCommand::ConfigureContract { spec: contract() })
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        client
            .credit_collateral(1, 7, usd(), Fixed::from_units(1_000))
            .await
            .unwrap()
            .is_ok()
    );

    for id in [2u64, 3] {
        let addr = format!("127.0.0.1:{}", raft_base + id as u16);
        client.add_learner(id, &addr, true).await.unwrap();
    }
    client.change_membership(&[1, 2, 3], false).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let voters: BTreeSet<u64> = nodes[0]
            .raft
            .metrics()
            .borrow_watched()
            .membership_config
            .membership()
            .voter_ids()
            .collect();
        if voters.len() == 3 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "scaled cluster still has {voters:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let leader_id = wait_leader(&nodes, Duration::from_secs(10)).await;
    let leader_index = nodes
        .iter()
        .position(|node| node.id == leader_id)
        .expect("leader is one of the voters");
    let leader = nodes.remove(leader_index);
    leader.api.shutdown().await;
    leader.raft_server.shutdown().await;
    leader.raft.shutdown().await.unwrap();

    let second_leader = wait_leader(&nodes, Duration::from_secs(15)).await;
    assert_ne!(second_leader, leader_id);
    assert_eq!(
        client.account(7, usd()).await.unwrap().available,
        Fixed::from_units(1_000)
    );
    assert!(
        client
            .credit_collateral(2, 8, usd(), Fixed::from_units(1_000))
            .await
            .unwrap()
            .is_ok()
    );
    assert_eq!(
        client.account(8, usd()).await.unwrap().available,
        Fixed::from_units(1_000)
    );

    for node in nodes {
        node.api.shutdown().await;
        node.raft_server.shutdown().await;
        node.raft.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writes_fail_closed_when_the_leader_loses_quorum() {
    let base: u16 = 27_600;
    let raft_base: u16 = 27_700;
    let mut nodes = Vec::new();
    for id in 1..=3 {
        nodes.push(open_node(id, base + id as u16, raft_base + id as u16).await);
    }
    nodes[0]
        .raft
        .initialize(BTreeMap::from([
            (1, BasicNode::new(format!("127.0.0.1:{}", raft_base + 1))),
            (2, BasicNode::new(format!("127.0.0.1:{}", raft_base + 2))),
            (3, BasicNode::new(format!("127.0.0.1:{}", raft_base + 3))),
        ]))
        .await
        .unwrap();
    let leader = wait_leader(&nodes, Duration::from_secs(10)).await;
    let members: Vec<String> = (1..=3)
        .map(|id| format!("127.0.0.1:{}", base + id))
        .collect();
    let client = OptionLedgerClient::connect_lazy_uris(&members).unwrap();
    assert!(
        client
            .submit(&OptionCommand::ConfigureContract { spec: contract() })
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        client
            .credit_collateral(1, 7, usd(), Fixed::from_units(100))
            .await
            .unwrap()
            .is_ok()
    );

    let mut leader_node = None;
    for node in nodes {
        if node.id == leader {
            leader_node = Some(node);
        } else {
            close_node(node).await;
        }
    }
    let leader_node = leader_node.expect("elected leader");
    let isolated =
        OptionLedgerClient::connect_lazy_uri(&format!("127.0.0.1:{}", base + leader as u16))
            .unwrap();
    let result = isolated
        .credit_collateral(2, 8, usd(), Fixed::from_units(100))
        .await;
    assert!(
        result.is_err(),
        "a write without a quorum must fail closed: {result:?}"
    );
    assert_eq!(
        client.account(8, usd()).await.unwrap().available,
        Fixed::ZERO
    );
    close_node(leader_node).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_isolated_leaders_uncommitted_tail_is_reverted_on_rejoin() {
    let base: u16 = 27_800;
    let raft_base: u16 = 27_900;
    let mut nodes = Vec::new();
    for id in 1..=3 {
        nodes.push(
            open_node_with_election(
                unique_dir(),
                id,
                base + id as u16,
                raft_base + id as u16,
                3_000,
                6_000,
            )
            .await,
        );
    }
    nodes[0]
        .raft
        .initialize(BTreeMap::from([
            (1, BasicNode::new(format!("127.0.0.1:{}", raft_base + 1))),
            (2, BasicNode::new(format!("127.0.0.1:{}", raft_base + 2))),
            (3, BasicNode::new(format!("127.0.0.1:{}", raft_base + 3))),
        ]))
        .await
        .unwrap();
    let members: Vec<String> = (1..=3)
        .map(|id| format!("127.0.0.1:{}", base + id))
        .collect();
    let client = OptionLedgerClient::connect_lazy_uris(&members).unwrap();
    assert!(
        client
            .submit(&OptionCommand::ConfigureContract { spec: contract() })
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        client
            .credit_collateral(1, 7, usd(), Fixed::from_units(1_000))
            .await
            .unwrap()
            .is_ok()
    );
    let leader = wait_leader(&nodes, Duration::from_secs(10)).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    for id in 1..=3 {
        let local =
            OptionLedgerClient::connect_lazy_uri(&format!("127.0.0.1:{}", base + id as u16))
                .unwrap();
        loop {
            if local.account(7, usd()).await.unwrap().available == Fixed::from_units(1_000) {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "node {id} did not apply the committed credit"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    let mut leader_node = None;
    let mut partitioned = Vec::new();
    for node in nodes {
        if node.id == leader {
            leader_node = Some(node);
        } else {
            // Cut the follower's Raft transport first and keep its core alive
            // for a moment, so the leader appends while its quorum lease is
            // still valid but no follower can acknowledge the entry.
            let Node {
                id,
                dir,
                raft,
                api,
                raft_server,
            } = node;
            // Stop the follower core so it cannot acknowledge the proposal;
            // the transport and API handles are closed after the isolated
            // write so the ports are free for the restart.
            raft.shutdown().await.unwrap();
            partitioned.push((id, dir, api, raft_server));
        }
    }
    let leader_node = leader_node.expect("elected leader");
    let before = leader_node.raft.metrics().borrow_watched().last_log_index;
    let uncommitted = OptionCommand::CreditCollateral {
        transfer_id: 90,
        user: 12,
        asset: usd(),
        amount: Fixed::from_units(500),
    };
    let outcome = tokio::time::timeout(
        Duration::from_millis(500),
        leader_node.raft.client_write(uncommitted),
    )
    .await;
    assert!(
        outcome.is_err(),
        "an isolated leader committed or rejected a write: {outcome:?}"
    );
    let after = leader_node.raft.metrics().borrow_watched().last_log_index;
    assert!(
        after > before,
        "the uncommitted entry was not appended to the isolated leader"
    );
    let leader_dir = stop_node(leader_node).await;
    let mut follower_dirs = BTreeMap::new();
    for (id, dir, api, raft_server) in partitioned {
        api.shutdown().await;
        raft_server.shutdown().await;
        follower_dirs.insert(id, dir);
    }

    // The two followers form a quorum without the old leader and commit a
    // conflicting entry at the same index.
    let mut restarted = Vec::new();
    for (id, dir) in follower_dirs {
        restarted.push(
            open_node_with_election(
                dir,
                id,
                base + id as u16,
                raft_base + id as u16,
                3_000,
                6_000,
            )
            .await,
        );
    }
    let new_leader = wait_leader(&restarted, Duration::from_secs(20)).await;
    assert_ne!(new_leader, leader);
    let new_client = OptionLedgerClient::connect_lazy_uris(&members).unwrap();
    assert!(
        new_client
            .credit_collateral(91, 9, usd(), Fixed::from_units(700))
            .await
            .unwrap()
            .is_ok()
    );

    // Reopening the old leader forces OpenRaft to truncate its conflicting
    // suffix and install the committed entry.
    let old = open_node_with_election(
        leader_dir,
        leader,
        base + leader as u16,
        raft_base + leader as u16,
        3_000,
        6_000,
    )
    .await;
    let old_client =
        OptionLedgerClient::connect_lazy_uri(&format!("127.0.0.1:{}", base + leader as u16))
            .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let committed = old_client.account(9, usd()).await.unwrap().available;
        if committed == Fixed::from_units(700) {
            assert_eq!(
                old_client.account(12, usd()).await.unwrap().available,
                Fixed::ZERO,
                "the uncommitted credit survived the rejoin"
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the old leader did not revert to the committed log"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    for node in restarted {
        close_node(node).await;
    }
    close_node(old).await;
}
