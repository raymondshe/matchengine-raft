//! End-to-end settlement: real match engine -> event log -> ledger ingestor.

use std::collections::BTreeMap;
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
use matchengine_ledger::ingest::GrpcEventSource;
use matchengine_ledger::ingest::IngestConfig;
use matchengine_ledger::ingest::Ingestor;
use matchengine_ledger::ingest::RaftLedgerSink;
use matchengine_ledger::network::NoopNetworkFactory;
use matchengine_ledger::types::OrderSide as LedgerSide;
use matchengine_ledger::types::OrderState;
use matchengine_raft::MatchEngineTypeConfig;
use matchengine_raft::StorageConfig;
use matchengine_raft::build_match_engine_node;
use matchengine_raft::client::MatchEngineClient;
use matchengine_raft::default_raft_config;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use matchengine_raft::order_book::SymbolConfig;
use matchengine_raft::store::MatchEngineRequest;
use openraft::BasicNode;
use openraft::async_runtime::WatchReceiver;

type EngineClient = MatchEngineClient<MatchEngineTypeConfig>;

const ENGINE_ADDR: &str = "127.0.0.1:27015";

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-ledger-ingest-{label}-{}-{stamp}-{counter}",
        std::process::id()
    ))
}

struct LedgerHarness {
    raft: LedgerRaft,
    state_machine: LedgerStateMachine,
}

async fn open_ledger(dir: PathBuf) -> LedgerHarness {
    std::fs::create_dir_all(&dir).unwrap();
    let log =
        LedgerLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = LedgerStateMachine::open(dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "ledger-ingest-e2e".to_string(),
        election_timeout_min: 100,
        election_timeout_max: 200,
        heartbeat_interval: 50,
        ..Default::default()
    };
    let config = Arc::new(config.validate().unwrap());
    let raft = openraft::Raft::new(1, config, NoopNetworkFactory, log, state_machine.clone())
        .await
        .unwrap();
    LedgerHarness {
        raft,
        state_machine,
    }
}

fn ledger_engine_order(side: LedgerSide, price: i128, volume: i128) -> Order {
    let side = match side {
        LedgerSide::Buy => OrderSide::Buy,
        LedgerSide::Sell => OrderSide::Sell,
    };
    let mut order = Order::new(side, Fixed::from_units(price), Fixed::from_units(volume), 0);
    order.symbol_id = 1;
    order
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

async fn wait_engine_leader(client: &EngineClient) {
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
async fn real_engine_fills_are_ingested_and_settled_once() {
    let ledger_dir = unique_dir("ledger");
    let engine_dir = unique_dir("engine");
    let ledger = open_ledger(ledger_dir.clone()).await;
    ledger
        .raft
        .initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_ledger_leader(&ledger.raft).await;

    let engine = build_match_engine_node(
        1,
        ENGINE_ADDR.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_dir).with_instance_prefix("ingest-e2e"),
    )
    .await
    .unwrap();
    let engine_client = EngineClient::new(1, ENGINE_ADDR.to_string());
    engine_client.init().await.unwrap().unwrap();
    wait_engine_leader(&engine_client).await;
    engine_client
        .provision_symbol(SymbolConfig::new(1, 2, 4).unwrap())
        .await
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Reserve both sides in the ledger before the engine call.
    for (user, asset, amount, external_ref) in
        [(31, 2u32, 10_000i128, 400u128), (32, 1u32, 10i128, 401u128)]
    {
        assert!(
            ledger
                .raft
                .client_write(LedgerCommand::Deposit {
                    user,
                    asset,
                    amount: Fixed::from_units(amount),
                    external_ref,
                })
                .await
                .unwrap()
                .data
                .is_ok()
        );
    }
    for (order_id, client_key, user, side, hold_asset, hold_amount) in [
        (
            9_000u128,
            99_000u128,
            31u64,
            LedgerSide::Buy,
            2u32,
            1_000i128,
        ),
        (9_001u128, 99_001u128, 32u64, LedgerSide::Sell, 1u32, 10i128),
    ] {
        assert!(
            ledger
                .raft
                .client_write(LedgerCommand::PlaceIntent {
                    order_id,
                    client_key,
                    user,
                    target: 1,
                    side,
                    base_asset: 1,
                    quote_asset: 2,
                    price: Fixed::from_units(100),
                    volume: Fixed::from_units(10),
                    hold_id: order_id + 1_000,
                    hold_asset,
                    hold_amount: Fixed::from_units(hold_amount),
                    engine_order: ledger_engine_order(side, 100, 10),
                })
                .await
                .unwrap()
                .data
                .is_ok()
        );
    }

    let mut maker = Order::new(
        OrderSide::Sell,
        Fixed::from_units(100),
        Fixed::from_units(10),
        0,
    );
    maker.symbol_id = 1;
    let maker_response = engine_client
        .write(&MatchEngineRequest::Place {
            order: maker,
            client_order_id: Some("ingest-maker".to_string()),
        })
        .await
        .unwrap()
        .unwrap();
    let maker_sequence = maker_response.data.sequence.unwrap();

    let mut taker = Order::new(
        OrderSide::Buy,
        Fixed::from_units(100),
        Fixed::from_units(10),
        0,
    );
    taker.symbol_id = 1;
    let taker_response = engine_client
        .write(&MatchEngineRequest::Place {
            order: taker,
            client_order_id: Some("ingest-taker".to_string()),
        })
        .await
        .unwrap()
        .unwrap();
    let taker_sequence = taker_response.data.sequence.unwrap();

    for (order_id, sequence) in [(9_000u128, taker_sequence), (9_001u128, maker_sequence)] {
        assert!(
            ledger
                .raft
                .client_write(LedgerCommand::BindOrder {
                    order_id,
                    engine_id: 1,
                    engine_sequence: sequence,
                })
                .await
                .unwrap()
                .data
                .is_ok()
        );
    }

    let sink = RaftLedgerSink {
        raft: ledger.raft.clone(),
        state_machine: ledger.state_machine.clone(),
    };
    let mut source = None;
    for _ in 0..100 {
        match GrpcEventSource::connect(ENGINE_ADDR).await {
            Ok(connected) => {
                source = Some(connected);
                break;
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    }
    let source = source.expect("engine gRPC event service did not become reachable");
    let mut ingestor = Ingestor::new(
        source,
        sink,
        IngestConfig {
            target: 1,
            engine_id: 1,
            page_limit: 100,
            idle_wait_ms: 0,
            retry_initial: Duration::from_millis(10),
            retry_max: Duration::from_millis(50),
            unknown_sequence_grace: Duration::from_secs(5),
            stall_log_interval: Duration::from_secs(30),
        },
    )
    .await
    .unwrap();

    let mut total_applied = 0;
    for _ in 0..10 {
        let report = ingestor.run_once().await.unwrap();
        total_applied += report.applied;
        if report.fetched == 0 {
            break;
        }
    }
    assert!(total_applied >= 2, "expected rested + fill events");
    assert!(ingestor.cursor().is_some());

    let state = ledger.state_machine.state().await;
    assert_eq!(state.order(9_000).unwrap().state, OrderState::Filled);
    assert_eq!(state.order(9_001).unwrap().state, OrderState::Filled);
    assert_eq!(
        state.order(9_000).unwrap().filled_volume,
        Fixed::from_units(10)
    );
    assert_eq!(state.available(31, 1), Fixed::from_units(10));
    assert_eq!(state.available(31, 2), Fixed::from_units(9_000));
    assert_eq!(state.available(32, 2), Fixed::from_units(1_000));
    assert_eq!(state.held(31, 2), Fixed::ZERO);
    assert_eq!(state.held(32, 1), Fixed::ZERO);
    state.validate().unwrap();

    // Replaying the same events is idempotent.
    let cursor = ingestor.cursor();
    let report = ingestor.run_once().await.unwrap();
    assert_eq!(report.fetched, 0);
    assert_eq!(ingestor.cursor(), cursor);
    let state = ledger.state_machine.state().await;
    assert_eq!(state.available(31, 1), Fixed::from_units(10));
    state.validate().unwrap();

    engine.shutdown().await.unwrap();
    ledger.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(engine_dir);
    let _ = std::fs::remove_dir_all(ledger_dir);
}
