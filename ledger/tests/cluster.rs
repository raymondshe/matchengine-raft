use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_ledger::LedgerCommand;
use matchengine_ledger::LedgerLogStore;
use matchengine_ledger::LedgerRaft;
use matchengine_ledger::LedgerStateMachine;
use matchengine_ledger::Outcome;
use matchengine_ledger::network::grpc::LedgerGrpcNetworkFactory;
use matchengine_ledger::network::grpc::RaftServerHandle;
use matchengine_ledger::network::grpc::spawn_server;
use matchengine_raft::order_book::Fixed;
use openraft::BasicNode;
use openraft::async_runtime::WatchReceiver;
use openraft::error::ClientWriteError;
use openraft::error::RaftError;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct TestNode {
    id: u64,
    dir: PathBuf,
    raft: LedgerRaft,
    state_machine: LedgerStateMachine,
    server: RaftServerHandle,
}

fn unique_dir(id: u64) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-ledger-cluster-{}-{stamp}-{counter}-{id}",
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
        cluster_name: "ledger-cluster-test".to_string(),
        election_timeout_min: 300,
        election_timeout_max: 600,
        heartbeat_interval: 100,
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
    let server = spawn_server(raft.clone(), SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .unwrap();

    TestNode {
        id,
        dir,
        raft,
        state_machine,
        server,
    }
}

fn current_leader(raft: &LedgerRaft) -> Option<u64> {
    raft.metrics().borrow_watched().current_leader
}

async fn wait_for_leader(nodes: &[TestNode], timeout: Duration) -> u64 {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        for node in nodes {
            if let Some(leader) = current_leader(&node.raft) {
                return leader;
            }
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("ledger cluster did not elect a leader");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn wait_for_account(
    nodes: &[TestNode],
    user: u64,
    asset: u32,
    available: Fixed,
    held: Fixed,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let mut ready = true;
        for node in nodes {
            let state = node.state_machine.state().await;
            if state.available(user, asset) != available || state.held(user, asset) != held {
                ready = false;
                break;
            }
        }
        if ready {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("ledger followers did not apply account {user}/{asset} in time");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn wait_for_new_leader(nodes: &[TestNode], old: u64, timeout: Duration) -> u64 {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        for node in nodes {
            if let Some(leader) = current_leader(&node.raft)
                && leader != old
            {
                return leader;
            }
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("ledger cluster did not elect a replacement leader");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn write_on_leader(
    nodes: &[TestNode],
    command: LedgerCommand,
) -> matchengine_ledger::Response {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let leader = wait_for_leader(nodes, Duration::from_secs(10)).await;
        let node = nodes.iter().find(|node| node.id == leader).unwrap();
        match node.raft.client_write(command.clone()).await {
            Ok(response) => return response.data,
            Err(RaftError::APIError(ClientWriteError::ForwardToLeader(_)))
            | Err(RaftError::APIError(ClientWriteError::LogEntryDiscarded(_))) => {
                if tokio::time::Instant::now() >= deadline {
                    panic!("ledger leader did not accept the write");
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(error) => panic!("ledger write failed: {error}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_voters_replicate_and_fail_over() {
    let mut nodes = vec![
        spawn_node(1).await,
        spawn_node(2).await,
        spawn_node(3).await,
    ];
    let members = nodes
        .iter()
        .map(|node| (node.id, BasicNode::new(node.server.addr.to_string())))
        .collect::<BTreeMap<_, _>>();
    nodes[0].raft.initialize(members).await.unwrap();

    let leader = wait_for_leader(&nodes, Duration::from_secs(10)).await;
    let deposit = write_on_leader(
        &nodes,
        LedgerCommand::Deposit {
            user: 21,
            asset: 1,
            amount: Fixed::from_units(1_000),
            external_ref: 1,
        },
    )
    .await;
    assert!(matches!(deposit.outcome, Outcome::Applied { .. }));

    // Every voter must apply the same account.
    wait_for_account(&nodes, 21, 1, Fixed::from_units(1_000), Fixed::ZERO).await;
    for node in &nodes {
        node.state_machine.state().await.validate().unwrap();
    }

    // Kill the current leader; the remaining two voters are still a quorum.
    let position = nodes.iter().position(|node| node.id == leader).unwrap();
    let dead = nodes.remove(position);
    dead.raft.shutdown().await.unwrap();
    dead.server.shutdown().await;
    let _ = std::fs::remove_dir_all(&dead.dir);

    assert_ne!(
        wait_for_new_leader(&nodes, leader, Duration::from_secs(10)).await,
        leader
    );
    let reserve = write_on_leader(
        &nodes,
        LedgerCommand::Reserve {
            hold_id: 1,
            user: 21,
            asset: 1,
            amount: Fixed::from_units(250),
        },
    )
    .await;
    assert!(matches!(reserve.outcome, Outcome::Applied { .. }));

    wait_for_account(
        &nodes,
        21,
        1,
        Fixed::from_units(750),
        Fixed::from_units(250),
    )
    .await;
    for node in &nodes {
        node.state_machine.state().await.validate().unwrap();
    }

    for node in nodes {
        node.raft.shutdown().await.unwrap();
        node.server.shutdown().await;
        let _ = std::fs::remove_dir_all(node.dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn learner_installs_snapshot_after_log_purge() {
    let nodes = vec![
        spawn_node(1).await,
        spawn_node(2).await,
        spawn_node(3).await,
    ];
    let members = nodes
        .iter()
        .map(|node| (node.id, BasicNode::new(node.server.addr.to_string())))
        .collect::<BTreeMap<_, _>>();
    nodes[0].raft.initialize(members).await.unwrap();
    let leader = wait_for_leader(&nodes, Duration::from_secs(10)).await;
    write_on_leader(
        &nodes,
        LedgerCommand::Deposit {
            user: 31,
            asset: 1,
            amount: Fixed::from_units(900),
            external_ref: 2,
        },
    )
    .await;
    wait_for_account(&nodes, 31, 1, Fixed::from_units(900), Fixed::ZERO).await;

    let leader_node = nodes.iter().find(|node| node.id == leader).unwrap();
    leader_node.raft.trigger().snapshot().await.unwrap();
    let snapshot = loop {
        if let Some(snapshot) = leader_node.raft.metrics().borrow_watched().snapshot {
            break snapshot;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    leader_node
        .raft
        .trigger()
        .purge_log(snapshot.index)
        .await
        .unwrap();

    // A new learner must catch up from the snapshot because the covered log
    // has been purged.
    let learner = spawn_node(4).await;
    leader_node
        .raft
        .add_learner(4, BasicNode::new(learner.server.addr.to_string()), true)
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let state = learner.state_machine.state().await;
        if state.available(31, 1) == Fixed::from_units(900) {
            state.validate().unwrap();
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("learner did not install the ledger snapshot");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    learner.raft.shutdown().await.unwrap();
    learner.server.shutdown().await;
    let _ = std::fs::remove_dir_all(&learner.dir);
    for node in nodes {
        node.raft.shutdown().await.unwrap();
        node.server.shutdown().await;
        let _ = std::fs::remove_dir_all(node.dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_voters_accept_place_fill_and_cancel_across_failover() {
    use matchengine_ledger::types::EngineEvent;
    use matchengine_ledger::types::EngineEventKind;
    use matchengine_ledger::types::FeeLeg;
    use matchengine_ledger::types::OrderSide as LedgerSide;
    use matchengine_raft::match_result::EventId;
    use matchengine_raft::order_book::Order;
    use matchengine_raft::order_book::OrderSide as EngineSide;

    const BASE: u32 = 1;
    const QUOTE: u32 = 2;
    const BUY: u128 = 100;
    const SELL: u128 = 200;

    let mut nodes = vec![
        spawn_node(1).await,
        spawn_node(2).await,
        spawn_node(3).await,
    ];
    let members = nodes
        .iter()
        .map(|node| (node.id, BasicNode::new(node.server.addr.to_string())))
        .collect::<BTreeMap<_, _>>();
    nodes[0].raft.initialize(members).await.unwrap();
    let leader = wait_for_leader(&nodes, Duration::from_secs(10)).await;

    for (user, asset, amount, external_ref) in [
        (21, QUOTE, Fixed::from_units(10_000), 1),
        (22, BASE, Fixed::from_units(100), 2),
    ] {
        let response = write_on_leader(
            &nodes,
            LedgerCommand::Deposit {
                user,
                asset,
                amount,
                external_ref,
            },
        )
        .await;
        assert!(matches!(response.outcome, Outcome::Applied { .. }));
    }

    let buy_order = Order::new(
        EngineSide::Buy,
        Fixed::from_units(100),
        Fixed::from_units(10),
        0,
    );
    let sell_order = Order::new(
        EngineSide::Sell,
        Fixed::from_units(100),
        Fixed::from_units(10),
        0,
    );
    let buy = write_on_leader(
        &nodes,
        LedgerCommand::PlaceIntent {
            order_id: BUY,
            client_key: BUY,
            user: 21,
            target: 1,
            side: LedgerSide::Buy,
            base_asset: BASE,
            quote_asset: QUOTE,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(10),
            hold_id: BUY,
            hold_asset: QUOTE,
            hold_amount: Fixed::from_units(1_000),
            engine_order: buy_order,
        },
    )
    .await;
    assert!(matches!(buy.outcome, Outcome::Intent { .. }));
    let sell = write_on_leader(
        &nodes,
        LedgerCommand::PlaceIntent {
            order_id: SELL,
            client_key: SELL,
            user: 22,
            target: 1,
            side: LedgerSide::Sell,
            base_asset: BASE,
            quote_asset: QUOTE,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(10),
            hold_id: SELL,
            hold_asset: BASE,
            hold_amount: Fixed::from_units(10),
            engine_order: sell_order,
        },
    )
    .await;
    assert!(matches!(sell.outcome, Outcome::Intent { .. }));

    // The holds and intents must survive losing the leader that committed
    // them; the surviving quorum binds the engine sequences.
    let position = nodes.iter().position(|node| node.id == leader).unwrap();
    let dead = nodes.remove(position);
    dead.raft.shutdown().await.unwrap();
    dead.server.shutdown().await;
    let _ = std::fs::remove_dir_all(&dead.dir);
    let _ = wait_for_new_leader(&nodes, leader, Duration::from_secs(10)).await;

    for (order_id, sequence) in [(BUY, 10), (SELL, 11)] {
        let bound = write_on_leader(
            &nodes,
            LedgerCommand::BindOrder {
                order_id,
                engine_id: 1,
                engine_sequence: sequence,
            },
        )
        .await;
        assert!(matches!(bound.outcome, Outcome::Intent { .. }));
    }

    let fill = EngineEvent {
        event_id: EventId {
            log_index: 2,
            ordinal: 0,
        },
        kind: EngineEventKind::Fill,
        order_sequence: 10,
        counterparty_sequence: Some(11),
        previous_sequence: None,
        side: LedgerSide::Buy,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(4),
        notional: Fixed::from_units(400),
        taker_fee: Fixed::ZERO,
        taker_fee_leg: FeeLeg::Quote,
        maker_fee: Fixed::ZERO,
        maker_fee_leg: FeeLeg::Quote,
    };
    let cancel_buy = EngineEvent {
        event_id: EventId {
            log_index: 3,
            ordinal: 0,
        },
        kind: EngineEventKind::Cancelled,
        order_sequence: 10,
        counterparty_sequence: None,
        previous_sequence: None,
        side: LedgerSide::Buy,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(6),
        notional: Fixed::ZERO,
        taker_fee: Fixed::ZERO,
        taker_fee_leg: FeeLeg::Quote,
        maker_fee: Fixed::ZERO,
        maker_fee_leg: FeeLeg::Quote,
    };
    let cancel_sell = EngineEvent {
        event_id: EventId {
            log_index: 3,
            ordinal: 1,
        },
        kind: EngineEventKind::Cancelled,
        order_sequence: 11,
        counterparty_sequence: None,
        previous_sequence: None,
        side: LedgerSide::Sell,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(6),
        notional: Fixed::ZERO,
        taker_fee: Fixed::ZERO,
        taker_fee_leg: FeeLeg::Quote,
        maker_fee: Fixed::ZERO,
        maker_fee_leg: FeeLeg::Quote,
    };
    let ingested = write_on_leader(
        &nodes,
        LedgerCommand::ApplyEngineEvents {
            target: 1,
            engine_id: 1,
            events: vec![fill, cancel_buy, cancel_sell],
        },
    )
    .await;
    assert!(matches!(
        ingested.outcome,
        Outcome::Ingested { applied: 3, .. }
    ));

    wait_for_account(&nodes, 21, QUOTE, Fixed::from_units(9_600), Fixed::ZERO).await;
    wait_for_account(&nodes, 21, BASE, Fixed::from_units(4), Fixed::ZERO).await;
    wait_for_account(&nodes, 22, BASE, Fixed::from_units(96), Fixed::ZERO).await;
    wait_for_account(&nodes, 22, QUOTE, Fixed::from_units(400), Fixed::ZERO).await;

    for node in &nodes {
        let state = node.state_machine.state().await;
        let buy = state.order(BUY).unwrap();
        assert_eq!(buy.state, matchengine_ledger::types::OrderState::Cancelled);
        assert_eq!(buy.filled_volume, Fixed::from_units(4));
        assert_eq!(buy.hold_amount, Fixed::ZERO);
        let sell = state.order(SELL).unwrap();
        assert_eq!(sell.state, matchengine_ledger::types::OrderState::Cancelled);
        assert_eq!(sell.filled_volume, Fixed::from_units(4));
        assert_eq!(sell.hold_amount, Fixed::ZERO);
        state.validate().unwrap();
    }

    for node in nodes {
        node.raft.shutdown().await.unwrap();
        node.server.shutdown().await;
        let _ = std::fs::remove_dir_all(node.dir);
    }
}
