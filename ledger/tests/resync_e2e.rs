//! Forced-gap recovery: an engine with a tiny retained window evicts events
//! after the ledger cursor, and `ledger-cli resync` advances from the durable
//! events_bridge-format JSONL archive.

use std::collections::BTreeMap;
use std::io::Write;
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
use matchengine_ledger::client::LedgerClient;
use matchengine_ledger::ingest::engine_event_from_match;
use matchengine_ledger::network::NoopNetworkFactory;
use matchengine_raft::MatchEngineTypeConfig;
use matchengine_raft::StorageConfig;
use matchengine_raft::build_match_engine_node;
use matchengine_raft::client::MatchEngineClient;
use matchengine_raft::default_raft_config;
use matchengine_raft::network::api::EventsRequest;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use matchengine_raft::order_book::SymbolConfig;
use matchengine_raft::store::MatchEngineRequest;
use openraft::BasicNode;
use openraft::async_runtime::WatchReceiver;

const ENGINE_ADDR: &str = "127.0.0.1:21996";
static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-ledger-resync-{label}-{}-{nanos}-{counter}",
        std::process::id()
    ))
}

async fn wait_ledger_leader(raft: &LedgerRaft) {
    for _ in 0..200 {
        if raft.metrics().borrow_watched().current_leader == Some(1) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("ledger did not elect itself");
}

async fn wait_engine_leader(client: &MatchEngineClient<MatchEngineTypeConfig>) {
    for _ in 0..200 {
        if let Ok(metrics) = client.metrics().await
            && metrics.current_leader == Some(1)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("engine did not elect itself");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resync_recovers_events_evicted_before_the_ledger_cursor() {
    let ledger_dir = unique_dir("ledger");
    let engine_dir = unique_dir("engine");
    let archive_path = unique_dir("archive").with_extension("jsonl");
    std::fs::create_dir_all(&ledger_dir).unwrap();
    let log =
        LedgerLogStore::open_with_segment_size_and_sync(ledger_dir.join("log"), 1 << 20, true)
            .unwrap();
    let state_machine = LedgerStateMachine::open(ledger_dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "ledger-resync-e2e".to_string(),
        election_timeout_min: 100,
        election_timeout_max: 200,
        heartbeat_interval: 50,
        ..Default::default()
    };
    let raft = openraft::Raft::new(
        1,
        Arc::new(config.validate().unwrap()),
        NoopNetworkFactory,
        log,
        state_machine.clone(),
    )
    .await
    .unwrap();
    raft.initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_ledger_leader(&raft).await;
    let api = matchengine_ledger::api::spawn(raft.clone(), state_machine.clone())
        .await
        .unwrap();
    let mut ledger = LedgerClient::connect(api.addr).await.unwrap();

    // A three-event retained window makes the eviction deterministic.
    let engine = build_match_engine_node(
        1,
        ENGINE_ADDR.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_dir)
            .with_instance_prefix("resync-e2e")
            .with_max_events(3),
    )
    .await
    .unwrap();
    let engine_client = MatchEngineClient::<MatchEngineTypeConfig>::new(1, ENGINE_ADDR.to_string());
    engine_client.init().await.unwrap().unwrap();
    wait_engine_leader(&engine_client).await;
    engine_client
        .provision_symbol(SymbolConfig::new(1, 2, 4).unwrap())
        .await
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let mut archive = std::io::BufWriter::new(std::fs::File::create(&archive_path).unwrap());
    let mut archive_cursor = None;
    let mut first_event = None;
    for index in 0..8 {
        let mut order = Order::new(
            OrderSide::Buy,
            Fixed::from_units(100 - index),
            Fixed::from_units(1),
            0,
        );
        order.symbol_id = 1;
        engine_client
            .write(&MatchEngineRequest::place(order))
            .await
            .unwrap()
            .unwrap();
        let page = engine_client
            .events(&EventsRequest {
                after: archive_cursor,
                limit: Some(100),
                wait_ms: Some(0),
            })
            .await
            .unwrap()
            .unwrap();
        for event in page.events {
            if first_event.is_none() {
                first_event = Some(event.event_id);
            }
            writeln!(archive, "{}", serde_json::to_string(&event).unwrap()).unwrap();
            archive_cursor = Some(event.event_id);
        }
        archive.flush().unwrap();
    }

    let oldest = engine_client
        .events_status()
        .await
        .unwrap()
        .oldest_event_id
        .expect("engine retains a window");
    let first_event = first_event.expect("archive has events");
    assert!(
        oldest > first_event,
        "the first event must be evicted before the ledger cursor reaches it"
    );

    // A ledger that applied only the first archived event now has a cursor
    // older than the engine's retained window.
    let first = engine_event_from_match(
        &serde_json::from_str::<matchengine_raft::match_result::MatchEvent>(
            std::fs::read_to_string(&archive_path)
                .unwrap()
                .lines()
                .next()
                .unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    let applied = ledger
        .submit(&LedgerCommand::ApplyEngineEvents {
            target: 1,
            engine_id: 1,
            events: vec![first],
        })
        .await
        .unwrap();
    assert!(applied.is_ok(), "{applied}");
    assert_eq!(Some(first_event), ledger.cursor(1, 1).await.unwrap());

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_ledger-cli"))
        .args([
            "--addr",
            &api.addr.to_string(),
            "resync",
            "--archive",
            archive_path.to_str().unwrap(),
            "--target",
            "1",
            "--engine-id",
            "1",
            "--batch",
            "2",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "resync failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let last = archive_cursor.expect("archive cursor");
    assert_eq!(Some(last), ledger.cursor(1, 1).await.unwrap());
    assert!(ledger.cursor(1, 1).await.unwrap().unwrap() >= oldest);
    let hash_after = state_machine.state().await.state_hash().unwrap();
    state_machine.state().await.validate().unwrap();

    // Replaying the same archive is a no-op: the cursor and state hash stay
    // fixed, proving the resync neither skips nor duplicates an event.
    let rerun = std::process::Command::new(env!("CARGO_BIN_EXE_ledger-cli"))
        .args([
            "--addr",
            &api.addr.to_string(),
            "resync",
            "--archive",
            archive_path.to_str().unwrap(),
            "--target",
            "1",
            "--engine-id",
            "1",
            "--batch",
            "2",
        ])
        .output()
        .unwrap();
    assert!(
        rerun.status.success(),
        "resync rerun failed: {}",
        String::from_utf8_lossy(&rerun.stderr)
    );
    assert_eq!(Some(last), ledger.cursor(1, 1).await.unwrap());
    assert_eq!(
        hash_after,
        state_machine.state().await.state_hash().unwrap()
    );

    engine.shutdown().await.unwrap();
    api.shutdown().await;
    raft.shutdown().await.unwrap();
    let _ = std::fs::remove_file(archive_path);
    let _ = std::fs::remove_dir_all(engine_dir);
    let _ = std::fs::remove_dir_all(ledger_dir);
}
