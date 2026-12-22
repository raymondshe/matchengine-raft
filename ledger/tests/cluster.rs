use std::collections::BTreeMap;
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_ledger::LedgerCommand;
use matchengine_ledger::LedgerLogStore;
use matchengine_ledger::LedgerRaft;
use matchengine_ledger::LedgerStateMachine;
use matchengine_ledger::LedgerTypeConfig;
use matchengine_ledger::Outcome;
use matchengine_ledger::api;
use matchengine_ledger::api::pb::SubmitRequest;
use matchengine_ledger::api::pb::ledger_api_client::LedgerApiClient;
use matchengine_ledger::client::LedgerClient;
use matchengine_ledger::client::LedgerReadMode;
use matchengine_ledger::network::grpc::LedgerGrpcNetwork;
use matchengine_ledger::network::grpc::LedgerGrpcNetworkFactory;
use matchengine_ledger::network::grpc::RaftServerHandle;
use matchengine_ledger::network::grpc::spawn_server;
use matchengine_ledger::wire;
use matchengine_raft::order_book::Fixed;
use openraft::BasicNode;
use openraft::OptionalSend;
use openraft::async_runtime::WatchReceiver;
use openraft::error::ClientWriteError;
use openraft::error::RPCError;
use openraft::error::RaftError;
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
use openraft::type_config::alias::SnapshotOf;
use openraft::type_config::alias::VoteOf;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct TestNode {
    id: u64,
    dir: PathBuf,
    raft: LedgerRaft,
    state_machine: LedgerStateMachine,
    server: RaftServerHandle,
    partitioned: Arc<AtomicBool>,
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

struct PartitionedNetworkFactory {
    inner: LedgerGrpcNetworkFactory,
    partitioned: Arc<AtomicBool>,
}

impl PartitionedNetworkFactory {
    fn new(local_id: u64, partitioned: Arc<AtomicBool>) -> Self {
        Self {
            inner: LedgerGrpcNetworkFactory::new(local_id),
            partitioned,
        }
    }
}

struct PartitionedNetwork {
    inner: LedgerGrpcNetwork,
    partitioned: Arc<AtomicBool>,
}

fn partition_error<T>() -> Result<T, RPCError<LedgerTypeConfig>> {
    Err(RPCError::Unreachable(Unreachable::from_string(
        "test network partition",
    )))
}

impl RaftNetworkFactory<LedgerTypeConfig> for PartitionedNetworkFactory {
    type Network = PartitionedNetwork;

    async fn new_client(&mut self, target: u64, node: &BasicNode) -> Self::Network {
        PartitionedNetwork {
            inner: self.inner.new_client(target, node).await,
            partitioned: self.partitioned.clone(),
        }
    }

    async fn new_heartbeat_client(&mut self, target: u64, node: &BasicNode) -> Self::Network {
        PartitionedNetwork {
            inner: self.inner.new_heartbeat_client(target, node).await,
            partitioned: self.partitioned.clone(),
        }
    }

    async fn new_snapshot_client(&mut self, target: u64, node: &BasicNode) -> Self::Network {
        PartitionedNetwork {
            inner: self.inner.new_snapshot_client(target, node).await,
            partitioned: self.partitioned.clone(),
        }
    }
}

impl RaftNetworkV2<LedgerTypeConfig> for PartitionedNetwork {
    type SnapshotData = Arc<[u8]>;

    async fn append_entries(
        &mut self,
        rpc: AppendEntriesRequest<LedgerTypeConfig>,
        option: RPCOption,
    ) -> Result<AppendResult<LedgerTypeConfig>, RPCError<LedgerTypeConfig>> {
        if self.partitioned.load(Ordering::SeqCst) {
            return partition_error();
        }
        self.inner.append_entries(rpc, option).await
    }

    async fn vote(
        &mut self,
        rpc: VoteRequest<LedgerTypeConfig>,
        option: RPCOption,
    ) -> Result<VoteResponse<LedgerTypeConfig>, RPCError<LedgerTypeConfig>> {
        if self.partitioned.load(Ordering::SeqCst) {
            return partition_error();
        }
        self.inner.vote(rpc, option).await
    }

    async fn pre_vote(
        &mut self,
        rpc: VoteRequest<LedgerTypeConfig>,
        option: RPCOption,
    ) -> Result<VoteResponse<LedgerTypeConfig>, RPCError<LedgerTypeConfig>> {
        if self.partitioned.load(Ordering::SeqCst) {
            return partition_error();
        }
        self.inner.pre_vote(rpc, option).await
    }

    async fn full_snapshot(
        &mut self,
        vote: VoteOf<LedgerTypeConfig>,
        snapshot: SnapshotOf<LedgerTypeConfig, Self::SnapshotData>,
        cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        option: RPCOption,
    ) -> Result<SnapshotResponse<LedgerTypeConfig>, StreamingError<LedgerTypeConfig>> {
        if self.partitioned.load(Ordering::SeqCst) {
            return Err(StreamingError::Unreachable(Unreachable::from_string(
                "test network partition",
            )));
        }
        self.inner
            .full_snapshot(vote, snapshot, cancel, option)
            .await
    }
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
    spawn_node_at(id, [127, 0, 0, 1]).await
}

async fn spawn_node_at(id: u64, ip: [u8; 4]) -> TestNode {
    spawn_node_on(id, SocketAddr::from((ip, 0))).await
}

async fn spawn_node_on(id: u64, raft_addr: SocketAddr) -> TestNode {
    let dir = unique_dir(id);
    std::fs::create_dir_all(&dir).unwrap();
    let log =
        LedgerLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = LedgerStateMachine::open(dir.join("snapshot")).unwrap();
    let config = test_config();
    let partitioned = Arc::new(AtomicBool::new(false));
    let raft = openraft::Raft::new(
        id,
        config,
        PartitionedNetworkFactory::new(id, partitioned.clone()),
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
        partitioned,
    }
}

async fn restart_node(id: u64, dir: PathBuf, raft_addr: SocketAddr) -> TestNode {
    let log =
        LedgerLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = LedgerStateMachine::open(dir.join("snapshot")).unwrap();
    let partitioned = Arc::new(AtomicBool::new(false));
    let raft = openraft::Raft::new(
        id,
        test_config(),
        PartitionedNetworkFactory::new(id, partitioned.clone()),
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
        partitioned,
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

async fn deposit_units(nodes: &[TestNode], external_ref: u128) -> Fixed {
    let amount = Fixed::from_units(1);
    write_on_leader(
        nodes,
        LedgerCommand::Deposit {
            user: 21,
            asset: 1,
            amount,
            external_ref,
        },
    )
    .await;
    amount
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rolling_restart_keeps_the_cluster_writable() {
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

    let mut units = 0;
    let first = deposit_units(&nodes, 100).await;
    units += 1;
    wait_for_account(&nodes, 21, 1, first, Fixed::ZERO).await;

    let followers = nodes
        .iter()
        .filter(|node| node.id != leader)
        .map(|node| node.id)
        .collect::<Vec<_>>();
    for (index, id) in followers.iter().enumerate() {
        let position = nodes.iter().position(|node| node.id == *id).unwrap();
        let node = nodes.remove(position);
        let dir = node.dir.clone();
        let addr = node.server.addr;
        node.raft.shutdown().await.unwrap();
        node.server.shutdown().await;

        let _ = deposit_units(&nodes, 101 + index as u128).await;
        units += 1;

        let restarted = restart_node(*id, dir, addr).await;
        nodes.push(restarted);
        wait_for_account(&nodes, 21, 1, Fixed::from_units(units), Fixed::ZERO).await;
    }

    // The leader goes last: the remaining two voters must elect a replacement
    // and accept a write while the old leader is down.
    let leader = wait_for_leader(&nodes, Duration::from_secs(10)).await;
    let position = nodes.iter().position(|node| node.id == leader).unwrap();
    let node = nodes.remove(position);
    let dir = node.dir.clone();
    let addr = node.server.addr;
    node.raft.shutdown().await.unwrap();
    node.server.shutdown().await;

    let replacement = wait_for_leader(&nodes, Duration::from_secs(10)).await;
    assert_ne!(leader, replacement);
    let _ = deposit_units(&nodes, 200).await;
    units += 1;

    let restarted = restart_node(leader, dir, addr).await;
    nodes.push(restarted);
    wait_for_account(&nodes, 21, 1, Fixed::from_units(units), Fixed::ZERO).await;

    for node in nodes {
        node.raft.shutdown().await.unwrap();
        node.server.shutdown().await;
        let _ = std::fs::remove_dir_all(node.dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn partitioned_leader_steps_down_and_rejoins() {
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
            amount: Fixed::from_units(1),
            external_ref: 400,
        },
    )
    .await;
    wait_for_account(&nodes, 21, 1, Fixed::from_units(1), Fixed::ZERO).await;

    // Isolate the leader: it can reach nobody, and nobody can reach it. The
    // two followers still have a quorum and must elect a replacement.
    let position = nodes.iter().position(|node| node.id == leader).unwrap();
    let mut isolated = nodes.remove(position);
    let isolated_addr = isolated.server.addr;
    isolated.partitioned.store(true, Ordering::SeqCst);
    isolated.server.shutdown().await;

    let replacement = wait_for_leader(&nodes, Duration::from_secs(15)).await;
    assert_ne!(leader, replacement);

    write_on_leader(
        &nodes,
        LedgerCommand::Deposit {
            user: 21,
            asset: 1,
            amount: Fixed::from_units(5),
            external_ref: 401,
        },
    )
    .await;
    wait_for_account(&nodes, 21, 1, Fixed::from_units(6), Fixed::ZERO).await;

    // Heal the partition. The old leader must drop its term, become a
    // follower of the replacement and apply the write it missed.
    isolated.partitioned.store(false, Ordering::SeqCst);
    isolated.server = spawn_server(isolated.raft.clone(), isolated_addr)
        .await
        .unwrap();
    let isolated_id = isolated.id;
    nodes.push(isolated);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let node = nodes.iter().find(|node| node.id == isolated_id).unwrap();
        let metrics = node.raft.metrics().borrow_watched().clone();
        if metrics.state == openraft::ServerState::Follower
            && metrics.current_leader == Some(replacement)
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the isolated leader did not rejoin as a follower"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    wait_for_account(&nodes, 21, 1, Fixed::from_units(6), Fixed::ZERO).await;

    for node in nodes {
        node.raft.shutdown().await.unwrap();
        node.server.shutdown().await;
        let _ = std::fs::remove_dir_all(node.dir);
    }
}

/// A read-only client can serve local queries from a follower with a
/// read-your-writes barrier; the read must not require the cached leader.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prefer_follower_reads_serve_local_state_without_the_leader() {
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

    let mut apis = Vec::with_capacity(nodes.len());
    for node in &nodes {
        apis.push(Some(
            api::spawn(node.raft.clone(), node.state_machine.clone())
                .await
                .unwrap(),
        ));
    }

    let deposit = write_on_leader(
        &nodes,
        LedgerCommand::Deposit {
            user: 21,
            asset: 1,
            amount: Fixed::from_units(7),
            external_ref: 700,
        },
    )
    .await;
    let barrier = deposit.seq.saturating_add(1);
    wait_for_account(&nodes, 21, 1, Fixed::from_units(7), Fixed::ZERO).await;

    let follower_index = nodes.iter().position(|node| node.id != leader).unwrap();
    let follower_api = apis[follower_index].as_ref().unwrap().addr;
    let reader = LedgerClient::connect(follower_api)
        .await
        .unwrap()
        .with_read_mode(LedgerReadMode::PreferFollower);
    let view = reader.account_shared_at(21, 1, barrier).await.unwrap();
    assert_eq!(view.available, Fixed::from_units(7));
    assert!(view.seq >= barrier);

    // Once the client has observed the sequence, the implicit barrier lets a
    // subsequent read work with no leader at all.
    let view = reader.account_shared(21, 1).await.unwrap();
    assert_eq!(view.available, Fixed::from_units(7));

    let mut nodes = nodes;
    let follower = nodes.remove(follower_index);
    for node in nodes {
        node.raft.shutdown().await.unwrap();
        node.server.shutdown().await;
        let _ = std::fs::remove_dir_all(node.dir);
    }
    for (index, api) in apis.iter_mut().enumerate() {
        if index != follower_index
            && let Some(api) = api.take()
        {
            api.shutdown().await;
        }
    }
    let view = reader.account_shared(21, 1).await.unwrap();
    assert_eq!(view.available, Fixed::from_units(7));

    follower.raft.shutdown().await.unwrap();
    follower.server.shutdown().await;
    if let Some(api) = apis[follower_index].take() {
        api.shutdown().await;
    }
    let _ = std::fs::remove_dir_all(follower.dir);
}

/// Same-host bare metal uses Raft 7200/7201/7202 and API 7100/7101/7102. The
/// follower must advertise the leader's own API port, not the follower's
/// uniform API port, or every redirected client loops back to the follower.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_host_follower_redirect_uses_per_node_api_ports() {
    const API_BASE: u16 = 25_400;
    const RAFT_BASE: u16 = 25_500;
    const API_PORT_OFFSET: u16 = 100;

    let mut nodes = Vec::new();
    let mut apis = Vec::new();
    for id in 1u64..=3 {
        let raft_addr = SocketAddr::from(([127, 0, 0, 1], RAFT_BASE + id as u16 - 1));
        let node = spawn_node_on(id, raft_addr).await;
        let api_addr = SocketAddr::from(([127, 0, 0, 1], API_BASE + id as u16 - 1));
        let api = api::spawn_at(
            node.raft.clone(),
            node.state_machine.clone(),
            api_addr,
            API_PORT_OFFSET,
        )
        .await
        .unwrap();
        nodes.push(node);
        apis.push(api);
    }
    let members = nodes
        .iter()
        .map(|node| (node.id, BasicNode::new(node.server.addr.to_string())))
        .collect::<BTreeMap<_, _>>();
    nodes[0].raft.initialize(members).await.unwrap();
    let leader = wait_for_leader(&nodes, Duration::from_secs(10)).await;
    // Every voter must know the leader before the follower can advertise the
    // leader API address in a redirect.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if nodes
            .iter()
            .all(|node| current_leader(&node.raft) == Some(leader))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "voters did not converge on leader {leader}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let follower_index = nodes.iter().position(|node| node.id != leader).unwrap();
    let follower_api = apis[follower_index].addr;
    let leader_api = format!("127.0.0.1:{}", API_BASE + leader as u16 - 1);

    // The follower's raw redirect must name the leader's API port. A newly
    // promoted/loaded voter can briefly redirect without the leader node
    // attached; retry until the metadata is present.
    let mut raw = LedgerApiClient::connect(format!("http://{follower_api}"))
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let advertised = loop {
        let mut command = Vec::new();
        wire::encode_command(&LedgerCommand::Noop, &mut command).unwrap();
        match raw
            .submit(SubmitRequest {
                command: command.into(),
            })
            .await
        {
            Err(error) if error.code() == tonic::Code::FailedPrecondition => {
                if let Some(addr) = error.metadata().get("leader-addr") {
                    break addr.to_str().unwrap().to_string();
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "redirect never named the leader: {error:?}"
                );
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(error) => panic!("follower submit failed: {error:?}"),
            Ok(_) => panic!("follower accepted a write"),
        }
    };
    assert_eq!(advertised, leader_api);

    // The production client follows that address and commits on the leader.
    let mut client = LedgerClient::connect_uri(&format!("http://{follower_api}"))
        .await
        .unwrap();
    let deposit = client
        .submit(&LedgerCommand::Deposit {
            user: 77,
            asset: 1,
            amount: Fixed::from_units(5),
            external_ref: 1,
        })
        .await
        .unwrap();
    assert!(deposit.is_ok(), "{deposit:?}");
    let view = client.account_shared(77, 1).await.unwrap();
    assert_eq!(view.available, Fixed::from_units(5));

    for api in apis {
        api.shutdown().await;
    }
    for node in nodes {
        node.raft.shutdown().await.unwrap();
        node.server.shutdown().await;
        let _ = std::fs::remove_dir_all(node.dir);
    }
}
