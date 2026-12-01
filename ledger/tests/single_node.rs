use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

use matchengine_ledger::LedgerCommand;
use matchengine_ledger::LedgerLogStore;
use matchengine_ledger::LedgerRaft;
use matchengine_ledger::LedgerStateMachine;
use matchengine_ledger::Outcome;
use matchengine_ledger::network::NoopNetworkFactory;
use matchengine_raft::order_book::Fixed;
use openraft::BasicNode;
use openraft::async_runtime::WatchReceiver;

struct Harness {
    raft: LedgerRaft,
    state_machine: LedgerStateMachine,
}

fn unique_dir() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-ledger-{}-{stamp}-{counter}",
        std::process::id()
    ))
}

async fn open(dir: PathBuf) -> Harness {
    std::fs::create_dir_all(&dir).unwrap();
    let log =
        LedgerLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = LedgerStateMachine::open(dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "ledger-test".to_string(),
        election_timeout_min: 100,
        election_timeout_max: 200,
        heartbeat_interval: 50,
        ..Default::default()
    };
    let config = Arc::new(config.validate().unwrap());
    let raft = openraft::Raft::new(1, config, NoopNetworkFactory, log, state_machine.clone())
        .await
        .unwrap();

    Harness {
        raft,
        state_machine,
    }
}

async fn wait_for_leader(raft: &LedgerRaft) {
    for _ in 0..200 {
        if raft.metrics().borrow_watched().current_leader == Some(1) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("ledger did not elect itself");
}

async fn write(raft: &LedgerRaft, command: LedgerCommand) -> matchengine_ledger::Response {
    raft.client_write(command).await.unwrap().data
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_node_ledger_applies_reserves_and_recovers() {
    let dir = unique_dir();
    let harness = open(dir.clone()).await;
    harness
        .raft
        .initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_for_leader(&harness.raft).await;

    let deposit = write(
        &harness.raft,
        LedgerCommand::Deposit {
            user: 7,
            asset: 1,
            amount: Fixed::from_units(1_000),
            external_ref: 1,
        },
    )
    .await;
    assert!(matches!(deposit.outcome, Outcome::Applied { .. }));

    let reserve = write(
        &harness.raft,
        LedgerCommand::Reserve {
            hold_id: 1,
            user: 7,
            asset: 1,
            amount: Fixed::from_units(400),
        },
    )
    .await;
    assert!(matches!(reserve.outcome, Outcome::Applied { .. }));

    let release = write(
        &harness.raft,
        LedgerCommand::Release {
            hold_id: 1,
            amount: Fixed::from_units(100),
        },
    )
    .await;
    assert!(matches!(release.outcome, Outcome::Applied { .. }));

    let state = harness.state_machine.state().await;
    assert_eq!(state.available(7, 1), Fixed::from_units(700));
    assert_eq!(state.held(7, 1), Fixed::from_units(300));
    assert_eq!(state.holds()[&1].remaining, Fixed::from_units(300));
    state.validate().unwrap();

    let hash_before = state.state_hash().unwrap();
    harness.raft.trigger().snapshot().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    harness.raft.shutdown().await.unwrap();
    drop(harness.state_machine);
    drop(harness.raft);

    let recovered = open(dir.clone()).await;
    recovered
        .raft
        .wait_for_recovery(Some(Duration::from_secs(10)))
        .await
        .unwrap();
    let recovered_state = recovered.state_machine.state().await;
    assert_eq!(recovered_state.available(7, 1), Fixed::from_units(700));
    assert_eq!(recovered_state.held(7, 1), Fixed::from_units(300));
    assert_eq!(recovered_state.state_hash().unwrap(), hash_before);
    recovered_state.validate().unwrap();

    recovered.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn insufficient_funds_and_duplicate_external_ref_are_rejected() {
    let dir = unique_dir();
    let harness = open(dir.clone()).await;
    harness
        .raft
        .initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_for_leader(&harness.raft).await;

    let rejected = write(
        &harness.raft,
        LedgerCommand::Reserve {
            hold_id: 2,
            user: 9,
            asset: 1,
            amount: Fixed::from_units(1),
        },
    )
    .await;
    assert!(matches!(rejected.outcome, Outcome::Rejected { .. }));

    let deposit = LedgerCommand::Deposit {
        user: 9,
        asset: 1,
        amount: Fixed::from_units(10),
        external_ref: 2,
    };
    assert!(matches!(
        write(&harness.raft, deposit).await.outcome,
        Outcome::Applied { .. }
    ));
    assert!(matches!(
        write(&harness.raft, deposit).await.outcome,
        Outcome::Rejected { .. }
    ));

    harness.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grpc_api_submits_commands_and_queries_accounts() {
    let dir = unique_dir();
    let harness = open(dir.clone()).await;
    harness
        .raft
        .initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_for_leader(&harness.raft).await;

    let api = matchengine_ledger::api::spawn(harness.raft.clone(), harness.state_machine.clone())
        .await
        .unwrap();
    let mut client = matchengine_ledger::client::LedgerClient::connect(api.addr)
        .await
        .unwrap();

    let deposit = client
        .submit(&LedgerCommand::Deposit {
            user: 11,
            asset: 1,
            amount: Fixed::from_units(500),
            external_ref: 100,
        })
        .await
        .unwrap();
    assert!(deposit.is_ok());

    let reserve = client
        .submit(&LedgerCommand::Reserve {
            hold_id: 10,
            user: 11,
            asset: 1,
            amount: Fixed::from_units(200),
        })
        .await
        .unwrap();
    assert!(reserve.is_ok());

    let account = client.account(11, 1).await.unwrap();
    assert_eq!(account.available, Fixed::from_units(300));
    assert_eq!(account.held, Fixed::from_units(200));

    api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}
