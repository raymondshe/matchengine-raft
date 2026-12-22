//! 1M-account ledger gRPC soak (#41d).
//!
//! Builds the same 1M-user / 2M-account-row / 1M-hold fixture as the `accounts`
//! benchmark, restores it into a fresh one-voter ledger, and measures gRPC
//! `GetAccount` reads plus `Submit(Deposit)` writes.
//!
//! ```sh
//! cargo bench --manifest-path ledger/Cargo.toml --features bench-support --bench grpc_accounts
//! LEDGER_BENCH_GRPC_CLIENTS=8 LEDGER_BENCH_GRPC_READS=1000000 \
//!   LEDGER_BENCH_GRPC_WRITES=100000 \
//!   cargo bench --manifest-path ledger/Cargo.toml --features bench-support --bench grpc_accounts
//! ```

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_ledger::LedgerCommand;
use matchengine_ledger::LedgerLogStore;
use matchengine_ledger::LedgerState;
use matchengine_ledger::LedgerStateMachine;
use matchengine_ledger::client::LedgerClient;
use matchengine_ledger::network::NoopNetworkFactory;
use matchengine_raft::order_book::Fixed;
use openraft::BasicNode;
use openraft::async_runtime::WatchReceiver;

const ASSET: u32 = 1;
const STARTING: i128 = 1_000;
const HELD: i128 = 100;

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
}

fn unique_dir() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "matchengine-ledger-grpc-{}-{stamp}",
        std::process::id()
    ))
}

fn fixture(users: usize) -> LedgerState {
    let mut state = LedgerState::default();
    for index in 1..=users {
        let user = index as u64;
        let deposit = LedgerCommand::Deposit {
            user,
            asset: ASSET,
            amount: Fixed::from_units(STARTING),
            external_ref: index as u128,
        };
        let response = state.apply(&deposit);
        assert!(response.is_ok(), "{response}");
        let reserve = LedgerCommand::Reserve {
            hold_id: index as u128,
            user,
            asset: ASSET,
            amount: Fixed::from_units(HELD),
        };
        let response = state.apply(&reserve);
        assert!(response.is_ok(), "{response}");
    }
    state
}

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    let index = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

fn report(label: &str, mut latencies: Vec<Duration>, elapsed: Duration) {
    latencies.sort_unstable();
    let p50 = percentile(&latencies, 0.50);
    let p99 = percentile(&latencies, 0.99);
    let max = latencies.last().copied().unwrap_or_default();
    let rps = if elapsed.is_zero() {
        0.0
    } else {
        latencies.len() as f64 / elapsed.as_secs_f64()
    };
    println!(
        "{label}: n={} p50={p50:?} p99={p99:?} max={max:?} rps={rps:.1}",
        latencies.len()
    );
}

async fn wait_for_leader(raft: &matchengine_ledger::LedgerRaft) {
    for _ in 0..300 {
        if raft.metrics().borrow_watched().current_leader == Some(1) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("ledger did not elect itself");
}

#[tokio::main(flavor = "multi_thread", worker_threads = 8)]
async fn main() {
    let users = env_usize("LEDGER_BENCH_GRPC_USERS", 1_000_000);
    let reads = env_usize("LEDGER_BENCH_GRPC_READS", 1_000_000);
    let read_clients = env_usize("LEDGER_BENCH_GRPC_CLIENTS", 1).min(reads);
    let writes = env_usize("LEDGER_BENCH_GRPC_WRITES", 100_000);

    let setup = Instant::now();
    let state = fixture(users);
    let stats = state.stats();
    let dir = unique_dir();
    let snapshot_bytes = matchengine_ledger::store::state_machine::write_benchmark_snapshot(
        &dir.join("snapshot"),
        &state,
    )
    .expect("write benchmark snapshot");
    let setup_elapsed = setup.elapsed();
    drop(state);
    println!(
        "fixture: users={users} accounts={} holds={} snapshot_bytes={snapshot_bytes} setup={setup_elapsed:?}",
        stats.account_rows, stats.holds
    );
    println!(
        "runtime: raft_core_workers={} (0=shared runtime)",
        matchengine_ledger_kit::runtime::core_workers().unwrap_or(0)
    );

    let start = Instant::now();
    let log = LedgerLogStore::open_with_segment_size_and_fsync(dir.join("log"), 1 << 20, None)
        .expect("open log");
    let state_machine = LedgerStateMachine::open(dir.join("snapshot")).expect("open snapshot");
    let config = openraft::Config {
        cluster_name: "ledger-grpc-bench".to_string(),
        election_timeout_min: 100,
        election_timeout_max: 200,
        heartbeat_interval: 50,
        snapshot_policy: openraft::SnapshotPolicy::Never,
        ..Default::default()
    };
    let (raft, raft_runtime) = matchengine_ledger_kit::runtime::build_raft(
        1,
        Arc::new(config.validate().unwrap()),
        NoopNetworkFactory,
        log,
        state_machine.clone(),
    )
    .await
    .expect("start raft");
    raft.initialize(BTreeMap::from([(1, BasicNode::new("ledger-grpc-bench"))]))
        .await
        .expect("initialize raft");
    wait_for_leader(&raft).await;
    let api = matchengine_ledger::api::spawn(raft.clone(), state_machine)
        .await
        .expect("start api");
    let client = Arc::new(
        LedgerClient::connect(api.addr)
            .await
            .expect("connect ledger client"),
    );
    let startup_elapsed = start.elapsed();
    let warm = client.account_shared(1, ASSET).await.expect("warm read");
    assert_eq!(warm.held, Fixed::from_units(HELD));
    println!("startup: open_raft_api={startup_elapsed:?}");

    let reads_per_client = reads / read_clients;
    let read_started = Instant::now();
    let mut tasks = Vec::with_capacity(read_clients);
    for task in 0..read_clients {
        let client = client.clone();
        tasks.push(tokio::spawn(async move {
            let mut latencies = Vec::with_capacity(reads_per_client);
            for index in 0..reads_per_client {
                let user = ((task * reads_per_client + index) % users) as u64 + 1;
                let started = Instant::now();
                let view = client
                    .account_shared(user, ASSET)
                    .await
                    .expect("get account");
                latencies.push(started.elapsed());
                assert_eq!(view.held, Fixed::from_units(HELD));
            }
            latencies
        }));
    }
    let mut read_latencies = Vec::with_capacity(reads_per_client * read_clients);
    for task in tasks {
        read_latencies.extend(task.await.expect("read task"));
    }
    let read_elapsed = read_started.elapsed();
    report(
        &format!("grpc GetAccount clients={read_clients}"),
        read_latencies,
        read_elapsed,
    );

    let write_started = Instant::now();
    let mut write_latencies = Vec::with_capacity(writes);
    for index in 0..writes {
        let user = (index % users) as u64 + 1;
        let external_ref = users as u128 + index as u128 + 1;
        let command = LedgerCommand::Deposit {
            user,
            asset: ASSET,
            amount: Fixed::from_units(1),
            external_ref,
        };
        let started = Instant::now();
        let response = client
            .submit_shared(&command)
            .await
            .expect("submit deposit");
        write_latencies.push(started.elapsed());
        assert!(response.is_ok(), "{response}");
    }
    let write_elapsed = write_started.elapsed();
    report("grpc Submit(Deposit)", write_latencies, write_elapsed);

    let final_view = client.account_shared(1, ASSET).await.expect("final read");
    assert_eq!(final_view.held, Fixed::from_units(HELD));
    assert!(final_view.available >= Fixed::from_units(STARTING - HELD));
    println!(
        "final: seq={} sample_available={} sample_held={}",
        client.last_seq(),
        final_view.available,
        final_view.held
    );

    drop(client);
    api.shutdown().await;
    let _ = raft.shutdown().await;
    if let Some(runtime) = raft_runtime {
        runtime.shutdown().await;
    }
    let _ = std::fs::remove_dir_all(&dir);
}
