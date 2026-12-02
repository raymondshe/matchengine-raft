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

fn test_config() -> Arc<openraft::Config> {
    let config = openraft::Config {
        cluster_name: "ledger-cluster-test".to_string(),
        // Production timings: the old 100/300 ms heartbeat/election pair is too
        // tight for the streaming AppendStream handshake in a debug test build.
        election_timeout_min: 1500,
        election_timeout_max: 3000,
        heartbeat_interval: 500,
        enable_pre_vote: Some(true),
        snapshot_policy: openraft::SnapshotPolicy::Never,
        ..Default::default()
    };
    Arc::new(config.validate().unwrap())
}

async fn spawn_node(id: u64) -> TestNode {
    let dir = unique_dir(id);
    std::fs::create_dir_all(&dir).unwrap();
    let log =
        LedgerLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = LedgerStateMachine::open(dir.join("snapshot")).unwrap();
    let config = test_config();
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

async fn restart_node(id: u64, dir: PathBuf, raft_addr: SocketAddr) -> TestNode {
    let log =
        LedgerLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = LedgerStateMachine::open(dir.join("snapshot")).unwrap();
    let raft = openraft::Raft::new(
        id,
        test_config(),
        LedgerGrpcNetworkFactory::new(id),
        log,
        state_machine.clone(),
    )
    .await
    .unwrap();
    let server = spawn_server(raft.clone(), raft_addr).await.unwrap();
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
            if let Some(leader) = current_leader(&node.raft)
                && nodes.iter().any(|candidate| candidate.id == leader)
            {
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

    for node in &nodes {
        node.raft.shutdown().await.unwrap();
    }
    for node in nodes {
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
    for node in &nodes {
        node.raft.shutdown().await.unwrap();
    }
    learner.server.shutdown().await;
    let _ = std::fs::remove_dir_all(&learner.dir);
    for node in nodes {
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

    for node in &nodes {
        node.raft.shutdown().await.unwrap();
    }
    for node in nodes {
        node.server.shutdown().await;
        let _ = std::fs::remove_dir_all(node.dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quorum_loss_fails_closed_and_recovers() {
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

    write_on_leader(
        &nodes,
        LedgerCommand::Deposit {
            user: 21,
            asset: 1,
            amount: Fixed::from_units(10),
            external_ref: 1,
        },
    )
    .await;
    wait_for_account(&nodes, 21, 1, Fixed::from_units(10), Fixed::ZERO).await;

    // Keep the leader and stop the other two voters. The leader must not commit
    // without a quorum.
    let leader_position = nodes.iter().position(|node| node.id == leader).unwrap();
    let mut stopped = Vec::new();
    for index in (0..nodes.len()).rev() {
        if index != leader_position {
            stopped.push(nodes.remove(index));
        }
    }
    let mut restart_nodes = Vec::new();
    for node in stopped {
        let id = node.id;
        let dir = node.dir.clone();
        let addr = node.server.addr;
        node.raft.shutdown().await.unwrap();
        node.server.shutdown().await;
        restart_nodes.push((id, dir, addr));
    }
    assert_eq!(
        1,
        nodes.len(),
        "the leader should be the only running voter"
    );

    let failed_write = nodes[0].raft.client_write(LedgerCommand::Deposit {
        user: 99,
        asset: 1,
        amount: Fixed::from_units(10),
        external_ref: 2,
    });
    let result = tokio::time::timeout(Duration::from_secs(2), failed_write).await;
    assert!(
        result.is_err() || result.unwrap().is_err(),
        "a write must fail closed without a quorum"
    );

    // Stop the leader too, then restart the whole cell. A full restart gives
    // every voter a fresh transport and proves recovery when the quorum returns.
    let leader_node = nodes.pop().unwrap();
    restart_nodes.push((
        leader_node.id,
        leader_node.dir.clone(),
        leader_node.server.addr,
    ));
    leader_node.raft.shutdown().await.unwrap();
    leader_node.server.shutdown().await;

    let mut recovered = Vec::new();
    for (id, dir, addr) in restart_nodes {
        recovered.push(restart_node(id, dir, addr).await);
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let ready = recovered.iter().all(|node| {
            let metrics = node.raft.metrics().borrow_watched().clone();
            metrics.current_leader.is_some() && metrics.last_log_index.unwrap_or(0) >= 2
        });
        if ready {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "restarted voters did not load the log"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let response = write_on_leader(
        &recovered,
        LedgerCommand::Deposit {
            user: 21,
            asset: 1,
            amount: Fixed::from_units(5),
            external_ref: 3,
        },
    )
    .await;
    assert!(matches!(response.outcome, Outcome::Applied { .. }));
    wait_for_account(&recovered, 21, 1, Fixed::from_units(15), Fixed::ZERO).await;

    for node in recovered {
        node.raft.shutdown().await.unwrap();
        node.server.shutdown().await;
        let _ = std::fs::remove_dir_all(node.dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reverted_uncommitted_tail_is_truncated() {
    use openraft::Entry;
    use openraft::EntryPayload;
    use openraft::LogId;
    use openraft::entry::RaftEntry;
    use openraft::storage::RaftLogStorageExt;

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

    write_on_leader(
        &nodes,
        LedgerCommand::Deposit {
            user: 21,
            asset: 1,
            amount: Fixed::from_units(10),
            external_ref: 1,
        },
    )
    .await;
    wait_for_account(&nodes, 21, 1, Fixed::from_units(10), Fixed::ZERO).await;

    // Take the leader out; the other two voters elect a new leader and commit
    // an entry at the index the old leader would have reused.
    let leader_position = nodes.iter().position(|node| node.id == leader).unwrap();
    let old_leader = nodes.remove(leader_position);
    let last_log_id = old_leader
        .raft
        .metrics()
        .borrow_watched()
        .last_applied
        .expect("the initialized cluster has a committed log");
    let old_leader_addr = old_leader.server.addr;
    old_leader.raft.shutdown().await.unwrap();
    old_leader.server.shutdown().await;

    wait_for_leader(&nodes, Duration::from_secs(10)).await;
    write_on_leader(
        &nodes,
        LedgerCommand::Deposit {
            user: 21,
            asset: 1,
            amount: Fixed::from_units(5),
            external_ref: 3,
        },
    )
    .await;
    wait_for_account(&nodes, 21, 1, Fixed::from_units(15), Fixed::ZERO).await;

    // Simulate the old leader having accepted a write in the window before its
    // lease expired: the command is durable in its WAL but was never
    // replicated to a quorum. The new leader's entry at the same index must
    // win and the stale tail must be truncated.
    let injected_log_id = LogId::new(*last_log_id.committed_leader_id(), last_log_id.index + 1);
    let mut log =
        LedgerLogStore::open_with_segment_size_and_sync(old_leader.dir.join("log"), 1 << 20, true)
            .unwrap();
    log.blocking_append([Entry::new(
        injected_log_id,
        EntryPayload::Normal(LedgerCommand::Deposit {
            user: 99,
            asset: 1,
            amount: Fixed::from_units(10),
            external_ref: 4,
        }),
    )])
    .await
    .unwrap();
    drop(log);

    let restarted = restart_node(old_leader.id, old_leader.dir.clone(), old_leader_addr).await;
    nodes.push(restarted);

    wait_for_account(&nodes, 21, 1, Fixed::from_units(15), Fixed::ZERO).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let caught_up = nodes.iter().all(|node| {
            let metrics = node.raft.metrics().borrow_watched().clone();
            metrics
                .last_applied
                .is_some_and(|id| id.index >= injected_log_id.index)
        });
        if caught_up {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the reverted voter did not apply the committed entry"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    for node in &nodes {
        let state = node.state_machine.state().await;
        assert_eq!(
            Fixed::ZERO,
            state.available(99, 1),
            "an uncommitted tail must never reach the state machine"
        );
    }

    for node in nodes {
        node.raft.shutdown().await.unwrap();
        node.server.shutdown().await;
        let _ = std::fs::remove_dir_all(node.dir);
    }
}
