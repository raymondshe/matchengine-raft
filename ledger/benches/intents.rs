//! In-process ledger intent-write benchmark.
//!
//! Starts a three-voter ledger cluster on loopback, deposits funds, then runs
//! closed-loop `PlaceIntent` clients directly against the leader's Raft handle.
//! This isolates the replicated write path (propose, quorum append, apply)
//! from the BFF and the engine read that precedes a placement in the lab.
//!
//! ```sh
//! cargo bench --bench intents
//! LEDGER_BENCH_FSYNC_MS=2 cargo bench --bench intents
//! LEDGER_BENCH_CLIENTS=1,8,64,256 cargo bench --bench intents
//! ```
//!
//! `LEDGER_BENCH_FSYNC_MS` unset means no fsync; `0` fsyncs every append;
//! `N > 0` fsyncs every N milliseconds.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_ledger::LedgerCommand;
use matchengine_ledger::LedgerLogStore;
use matchengine_ledger::LedgerRaft;
use matchengine_ledger::LedgerStateMachine;
use matchengine_ledger::Outcome;
use matchengine_ledger::network::grpc::LedgerGrpcNetworkFactory;
use matchengine_ledger::network::grpc::spawn_server;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use openraft::BasicNode;
use openraft::async_runtime::WatchReceiver;
use openraft::error::ClientWriteError;
use openraft::error::RaftError;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct Node {
    id: u64,
    raft: LedgerRaft,
    server: matchengine_ledger::network::grpc::RaftServerHandle,
    _dir: PathBuf,
}

fn unique_dir(id: u64) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-ledger-bench-{}-{stamp}-{counter}-{id}",
        std::process::id()
    ))
}

fn fsync_policy() -> Option<Duration> {
    match std::env::var("LEDGER_BENCH_FSYNC_MS") {
        Ok(value) => {
            let ms: u64 = value.parse().expect("LEDGER_BENCH_FSYNC_MS");
            Some(Duration::from_millis(ms))
        }
        Err(_) => None,
    }
}

async fn spawn_node(id: u64, fsync: Option<Duration>) -> Node {
    let dir = unique_dir(id);
    std::fs::create_dir_all(&dir).unwrap();
    let log =
        LedgerLogStore::open_with_segment_size_and_fsync(dir.join("log"), 1 << 20, fsync).unwrap();
    log.start_fsync_worker().unwrap();
    let state_machine = LedgerStateMachine::open(dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "ledger-bench".to_string(),
        election_timeout_min: 1_000,
        election_timeout_max: 2_000,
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
        state_machine,
    )
    .await
    .unwrap();
    let server = spawn_server(raft.clone(), SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .unwrap();
    Node {
        id,
        raft,
        server,
        _dir: dir,
    }
}

async fn wait_for_leader(nodes: &[Node]) -> u64 {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        for node in nodes {
            if let Some(leader) = node.raft.metrics().borrow_watched().current_leader
                && nodes.iter().any(|candidate| candidate.id == leader)
            {
                return leader;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "ledger cluster did not elect a leader"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn engine_order() -> Order {
    let mut order = Order::new(
        OrderSide::Buy,
        Fixed::from_units(1),
        Fixed::from_units(1),
        0,
    );
    order.symbol_id = 1;
    order
}

fn intent(order_id: u128) -> LedgerCommand {
    LedgerCommand::PlaceIntent {
        order_id,
        client_key: order_id,
        user: 7,
        target: 1,
        side: matchengine_ledger::types::OrderSide::Buy,
        base_asset: 1,
        quote_asset: 2,
        price: Fixed::from_units(1),
        volume: Fixed::from_units(1),
        hold_id: order_id,
        hold_asset: 2,
        hold_amount: Fixed::from_units(1),
        engine_order: engine_order(),
    }
}

async fn write(nodes: &[Node], command: LedgerCommand) -> matchengine_ledger::Response {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let leader_id = wait_for_leader(nodes).await;
        let leader = nodes.iter().find(|node| node.id == leader_id).unwrap();
        match leader.raft.client_write(command.clone()).await {
            Ok(response) => return response.data,
            Err(RaftError::APIError(ClientWriteError::ForwardToLeader(_))) => {
                assert!(tokio::time::Instant::now() < deadline, "no writable leader");
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(error) => panic!("write failed: {error}"),
        }
    }
}

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    let index = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

#[tokio::main(flavor = "multi_thread", worker_threads = 8)]
async fn main() {
    let fsync = fsync_policy();
    let clients: Vec<usize> = std::env::var("LEDGER_BENCH_CLIENTS")
        .unwrap_or_else(|_| "1,8,64".to_string())
        .split(',')
        .map(|value| value.trim().parse().expect("client count"))
        .collect();
    let per_client: usize = std::env::var("LEDGER_BENCH_PER_CLIENT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(2_000);

    let node_count: u64 = std::env::var("LEDGER_BENCH_NODES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(3);
    let mut nodes = Vec::new();
    for id in 1..=node_count {
        nodes.push(spawn_node(id, fsync).await);
    }
    let members = nodes
        .iter()
        .map(|node| (node.id, BasicNode::new(node.server.addr.to_string())))
        .collect::<BTreeMap<_, _>>();
    nodes[0].raft.initialize(members).await.unwrap();
    let leader_id = wait_for_leader(&nodes).await;
    let leader = nodes
        .iter()
        .find(|node| node.id == leader_id)
        .unwrap()
        .raft
        .clone();

    let deposit = write(
        &nodes,
        LedgerCommand::Deposit {
            user: 7,
            asset: 2,
            amount: Fixed::from_units(1_000_000_000),
            external_ref: 1,
        },
    )
    .await;
    assert!(matches!(deposit.outcome, Outcome::Applied { .. }));

    // Warm up the transport, apply path and allocator.
    for order_id in 1..=200u128 {
        write(&nodes, intent(order_id)).await;
    }

    println!(
        "ledger intent benchmark: 3 voters, fsync={:?}, leader={leader_id}",
        fsync
    );
    let next_id = Arc::new(AtomicU64::new(1_000));

    for client_count in clients {
        let mut tasks = Vec::with_capacity(client_count);
        let start = Instant::now();
        for _ in 0..client_count {
            let raft = leader.clone();
            let next_id = next_id.clone();
            tasks.push(tokio::spawn(async move {
                let mut latencies = Vec::with_capacity(per_client);
                for _ in 0..per_client {
                    let order_id = next_id.fetch_add(1, Ordering::Relaxed) as u128;
                    let began = Instant::now();
                    loop {
                        match raft.client_write(intent(order_id)).await {
                            Ok(_) => break,
                            Err(RaftError::APIError(ClientWriteError::ForwardToLeader(_))) => {
                                tokio::time::sleep(Duration::from_millis(1)).await;
                            }
                            Err(error) => panic!("intent write failed: {error}"),
                        }
                    }
                    latencies.push(began.elapsed());
                }
                latencies
            }));
        }
        let mut latencies = Vec::with_capacity(client_count * per_client);
        for task in tasks {
            latencies.extend(task.await.unwrap());
        }
        let elapsed = start.elapsed();
        latencies.sort_unstable();
        let ops = latencies.len();
        println!(
            "clients={client_count:>4} ops={ops:>6} {rps:>9.1} intents/s  p50={p50:>8.3?} p95={p95:>8.3?} p99={p99:>8.3?}",
            rps = ops as f64 / elapsed.as_secs_f64(),
            p50 = percentile(&latencies, 0.50),
            p95 = percentile(&latencies, 0.95),
            p99 = percentile(&latencies, 0.99),
        );
    }
}
