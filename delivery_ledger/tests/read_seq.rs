//! Read-your-writes barrier regression for the delivery ledger.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_delivery_ledger::DeliveryCommand;
use matchengine_delivery_ledger::DeliveryLogStore;
use matchengine_delivery_ledger::DeliveryRaft;
use matchengine_delivery_ledger::DeliveryStateMachine;
use matchengine_delivery_ledger::api;
use matchengine_delivery_ledger::api::pb::AccountRequest;
use matchengine_delivery_ledger::api::pb::ledger_api_client::LedgerApiClient;
use matchengine_delivery_ledger::network::NoopNetworkFactory;
use matchengine_raft::order_book::Fixed;
use openraft::BasicNode;
use openraft::RaftSnapshotBuilder;
use openraft::async_runtime::WatchReceiver;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn unique_dir() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-delivery-read-seq-{}-{stamp}-{counter}",
        std::process::id()
    ))
}

struct Harness {
    dir: PathBuf,
    raft: DeliveryRaft,
    state_machine: DeliveryStateMachine,
}

async fn open(dir: PathBuf) -> Harness {
    std::fs::create_dir_all(&dir).unwrap();
    let log =
        DeliveryLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = DeliveryStateMachine::open(dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "delivery-read-seq-test".to_string(),
        election_timeout_min: 100,
        election_timeout_max: 200,
        heartbeat_interval: 50,
        ..Default::default()
    };
    let config = Arc::new(config.validate().unwrap());
    let raft = openraft::Raft::new(1, config, NoopNetworkFactory, log, state_machine.clone())
        .await
        .unwrap();
    raft.initialize(BTreeMap::from([(1, BasicNode::new("delivery-1"))]))
        .await
        .unwrap();
    for _ in 0..200 {
        if raft.metrics().borrow_watched().current_leader == Some(1) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(raft.metrics().borrow_watched().current_leader, Some(1));
    Harness {
        dir,
        raft,
        state_machine,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_follower_cannot_serve_a_read_before_its_min_seq_barrier() {
    let harness = open(unique_dir()).await;

    let mut snapshotter = harness.state_machine.clone();
    snapshotter.build_snapshot().await.unwrap();
    let stale_root = unique_dir();
    let stale_snapshot_dir = stale_root.join("snapshot");
    std::fs::create_dir_all(&stale_snapshot_dir).unwrap();
    std::fs::copy(
        harness.dir.join("snapshot").join("current.snap"),
        stale_snapshot_dir.join("current.snap"),
    )
    .unwrap();
    let stale_state = DeliveryStateMachine::open(&stale_snapshot_dir).unwrap();
    assert_eq!(stale_state.seq().await, 0);
    let stale_api = api::spawn(harness.raft.clone(), stale_state).await.unwrap();

    let response = harness
        .raft
        .client_write(DeliveryCommand::CreditCollateral {
            transfer_id: 1,
            user: 7,
            asset: 2,
            amount: Fixed::from_units(100),
        })
        .await
        .unwrap()
        .data;
    assert!(response.is_ok(), "{:?}", response.outcome);
    assert_eq!(response.seq, 1);
    assert_eq!(harness.state_machine.seq().await, 1);

    let mut stale_client = LedgerApiClient::connect(format!("http://{}", stale_api.addr))
        .await
        .unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        stale_client.get_account(AccountRequest {
            user: 7,
            asset: 2,
            min_seq: response.seq,
        }),
    )
    .await
    .expect("the stale read barrier should settle");
    let error = result.expect_err("stale follower must not return a stale account view");
    assert!(
        error.message().contains("below min_seq"),
        "unexpected stale-read result: {error:?}"
    );
    assert!(
        matches!(
            error.code(),
            tonic::Code::Unavailable | tonic::Code::FailedPrecondition
        ),
        "unexpected stale-read status: {error:?}"
    );

    stale_api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&harness.dir);
    let _ = std::fs::remove_dir_all(&stale_root);
}
