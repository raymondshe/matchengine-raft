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
    let dir = unique_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let log =
        OptionLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = OptionStateMachine::open(dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "options-ha-test".to_string(),
        election_timeout_min: 300,
        election_timeout_max: 600,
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

    // The replicated claim path is also leader-aware.
    let claimed = client.claim_outbox(1, 1, 1_000, 8, &[1]).await.unwrap();
    assert!(claimed.is_empty());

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
