//! Dispatcher batching: one claimed page becomes one engine `Batch` entry and
//! one ledger `Batch` entry, while each intent keeps its own outcome.

use std::collections::BTreeMap;
use std::collections::HashMap;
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
use matchengine_ledger::client::LedgerClient;
use matchengine_ledger::dispatch::Dispatcher;
use matchengine_ledger::dispatch::EngineTarget;
use matchengine_ledger::network::NoopNetworkFactory;
use matchengine_ledger::types::EngineEvent;
use matchengine_ledger::types::EngineEventKind;
use matchengine_ledger::types::FeeLeg;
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
use matchengine_raft::order_book::TimeInForce;
use openraft::async_runtime::WatchReceiver;
use openraft::storage::RaftStateMachine;

const ENGINE_ADDR: &str = "127.0.0.1:21992";
const STALL_ENGINE_ADDR: &str = "127.0.0.1:21997";

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-ledger-dispatch-batch-{label}-{}-{nanos}-{counter}",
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

/// Reads the applied index at the same seam that acknowledges a client write.
///
/// OpenRaft's state-machine worker resolves the caller's response immediately
/// after applying an entry, but RaftCore republishes the `last_applied` metric
/// later. Reading the in-process metrics watcher here can therefore lag one
/// entry behind a write that has already committed. `applied_state` is updated
/// inside `apply` before the response is sent, so it is the authoritative
/// observation for entry-count assertions.
async fn applied_ledger_index(state_machine: &mut LedgerStateMachine) -> u64 {
    state_machine
        .applied_state()
        .await
        .expect("read ledger applied state")
        .0
        .map_or(0, |id| id.index())
}

fn intent_order(price: i128, tif: TimeInForce) -> Order {
    let mut order = Order::new(
        OrderSide::Buy,
        Fixed::from_units(price),
        Fixed::from_units(1),
        0,
    );
    order.symbol_id = 1;
    order.owner_id = Some(7);
    order.tif = tif;
    order
}

#[allow(clippy::too_many_arguments)]
async fn place_intent_on(
    ledger: &mut LedgerClient,
    target: u64,
    order_id: u128,
    client_key: u128,
    hold_id: u128,
    price: i128,
    tif: TimeInForce,
) {
    let order = intent_order(price, tif);
    let response = ledger
        .submit(&LedgerCommand::PlaceIntent {
            order_id,
            client_key,
            user: 7,
            target,
            side: matchengine_ledger::types::OrderSide::Buy,
            base_asset: 1,
            quote_asset: 2,
            price: Fixed::from_units(price),
            volume: Fixed::from_units(1),
            hold_id,
            hold_asset: 2,
            hold_amount: Fixed::from_units(price),
            engine_order: order,
        })
        .await
        .unwrap();
    assert!(response.is_ok(), "{response}");
}

#[allow(clippy::too_many_arguments)]
async fn place_intent(
    ledger: &mut LedgerClient,
    order_id: u128,
    client_key: u128,
    hold_id: u128,
    price: i128,
    tif: TimeInForce,
) {
    place_intent_on(ledger, 1, order_id, client_key, hold_id, price, tif).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claimed_page_is_coalesced_into_one_engine_and_ledger_batch() {
    let ledger_dir = unique_dir("ledger");
    let engine_dir = unique_dir("engine");
    std::fs::create_dir_all(&ledger_dir).unwrap();
    let log =
        LedgerLogStore::open_with_segment_size_and_sync(ledger_dir.join("log"), 1 << 20, true)
            .unwrap();
    let mut state_machine = LedgerStateMachine::open(ledger_dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "ledger-dispatch-batch".to_string(),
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
    raft.initialize(BTreeMap::from([(1, openraft::BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_ledger_leader(&raft).await;
    let api = matchengine_ledger::api::spawn(raft.clone(), state_machine.clone())
        .await
        .unwrap();
    let mut ledger = LedgerClient::connect(api.addr).await.unwrap();
    assert!(
        ledger
            .submit(&LedgerCommand::Deposit {
                user: 7,
                asset: 2,
                amount: Fixed::from_units(1_000),
                external_ref: 1,
            })
            .await
            .unwrap()
            .is_ok()
    );

    let engine = build_match_engine_node(
        1,
        ENGINE_ADDR.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_dir).with_instance_prefix("dispatch-batch"),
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

    // Four intents in one claimed page: two GTC orders rest, an IOC order is
    // cancelled inside its engine entry (BindAndFinish), and a FOK order on an
    // empty book is rejected (RejectOrder). Every outcome must survive the
    // coalesced path.
    place_intent(&mut ledger, 10, 20, 30, 90, TimeInForce::Gtc).await;
    place_intent(&mut ledger, 11, 21, 31, 91, TimeInForce::Gtc).await;
    place_intent(&mut ledger, 12, 22, 32, 95, TimeInForce::Ioc).await;
    place_intent(&mut ledger, 13, 23, 33, 100, TimeInForce::Fok).await;
    assert_eq!(ledger.pending_outbox(10).await.unwrap().len(), 4);
    let views = ledger.orders(&[10, 99]).await.unwrap();
    assert!(views[0].is_some(), "GetOrders returns the existing intent");
    assert!(
        views[1].is_none(),
        "GetOrders preserves unknown order slots"
    );

    let applied_before = applied_ledger_index(&mut state_machine).await;
    let engine_before = engine_client
        .metrics()
        .await
        .unwrap()
        .last_log_index
        .unwrap_or(0);

    let targets = HashMap::from([(
        1,
        EngineTarget {
            http_addr: ENGINE_ADDR.to_string(),
            engine_id: 1,
        },
    )]);
    let mut dispatcher = Dispatcher::new(
        LedgerClient::connect(api.addr).await.unwrap(),
        targets,
        16,
        Duration::from_millis(50),
    )
    .unwrap()
    .with_lease(707, 5_000)
    .with_grace(0)
    .with_batch_max(8);

    assert_eq!(dispatcher.run_once().await.unwrap(), 4);
    let stats = dispatcher.stats();
    assert_eq!(stats.batched, 1, "one engine Batch for the page");
    assert_eq!(stats.submitted, 3, "two resting + one IOC placement");
    assert_eq!(stats.rejected, 1, "the FOK order is rejected");
    assert_eq!(stats.failures, 0);

    // One ledger entry for the claim and one for the bind/finish/reject page.
    // The per-record path would need one entry per intent. (The state `seq`
    // advances once per sub-command, so the Raft log is the entry count.)
    assert_eq!(
        applied_ledger_index(&mut state_machine).await,
        applied_before + 2,
        "the page must commit as one ledger Batch entry"
    );
    // One engine entry for the whole page.
    assert_eq!(
        engine_client
            .metrics()
            .await
            .unwrap()
            .last_log_index
            .unwrap_or(0),
        engine_before + 1,
        "the page must commit as one engine Batch entry"
    );

    let mut check = LedgerClient::connect(api.addr).await.unwrap();
    let resting = check.order(10).await.unwrap().unwrap();
    assert_eq!(resting.order.state, OrderState::Open);
    let first_sequence = resting.order.engine_sequence.expect("first bind");
    let second = check.order(11).await.unwrap().unwrap();
    assert_eq!(second.order.state, OrderState::Open);
    let second_sequence = second.order.engine_sequence.expect("second bind");
    assert_ne!(first_sequence, second_sequence);

    let ioc = check.order(12).await.unwrap().unwrap();
    assert_eq!(ioc.order.state, OrderState::Cancelled);
    assert_eq!(ioc.order.engine_sequence, Some(2));

    let fok = check.order(13).await.unwrap().unwrap();
    assert_eq!(fok.order.state, OrderState::Rejected);
    assert_eq!(fok.order.engine_sequence, None);
    assert_eq!(fok.order.hold_amount, Fixed::ZERO);

    assert!(check.pending_outbox(10).await.unwrap().is_empty());
    assert_eq!(
        check.account(7, 2).await.unwrap().held,
        Fixed::from_units(181)
    );

    let raw = engine_client
        .read(&"orderbook_orders".to_string())
        .await
        .unwrap();
    let orders: Vec<Order> = serde_json::from_str(&raw).unwrap();
    assert_eq!(orders.len(), 2, "only the two GTC orders rest");
    assert!(orders.iter().any(|order| order.sequence == first_sequence));
    assert!(orders.iter().any(|order| order.sequence == second_sequence));

    // A second pass is a no-op: nothing is re-sent or re-bound.
    let applied_after = applied_ledger_index(&mut state_machine).await;
    let engine_after = engine_client
        .metrics()
        .await
        .unwrap()
        .last_log_index
        .unwrap_or(0);
    assert_eq!(dispatcher.run_once().await.unwrap(), 0);
    assert_eq!(
        applied_ledger_index(&mut state_machine).await,
        applied_after
    );
    assert_eq!(
        engine_client
            .metrics()
            .await
            .unwrap()
            .last_log_index
            .unwrap_or(0),
        engine_after
    );

    // A second amend on the same order is a new outbox generation. The
    // dispatcher's per-record retry throttle must not hold it for a second
    // because an earlier amend for `(order, Amend)` was just attempted.
    assert!(
        ledger
            .submit(&LedgerCommand::AmendIntent {
                order_id: 10,
                new_price: Fixed::from_units(95),
                new_volume: Fixed::from_units(1),
                new_hold_amount: Fixed::from_units(95),
            })
            .await
            .unwrap()
            .is_ok()
    );
    assert_eq!(dispatcher.run_once().await.unwrap(), 1);
    let raw = engine_client
        .read(&"orderbook_orders".to_string())
        .await
        .unwrap();
    let amended: Vec<Order> = serde_json::from_str(&raw).unwrap();
    let amended_sequence = amended
        .iter()
        .find(|order| order.price == Fixed::from_units(95))
        .expect("engine order moved to the amended price")
        .sequence;
    assert!(
        ledger
            .submit(&LedgerCommand::ConfirmAmend { order_id: 10 })
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        ledger
            .submit(&LedgerCommand::BindOrder {
                order_id: 10,
                engine_id: 1,
                engine_sequence: amended_sequence,
            })
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        ledger
            .submit(&LedgerCommand::AmendIntent {
                order_id: 10,
                new_price: Fixed::from_units(96),
                new_volume: Fixed::from_units(1),
                new_hold_amount: Fixed::from_units(96),
            })
            .await
            .unwrap()
            .is_ok()
    );
    assert_eq!(
        dispatcher.run_once().await.unwrap(),
        1,
        "a new amend generation must dispatch immediately after the previous one"
    );
    assert_eq!(dispatcher.stats().amended, 2);
    let raw = engine_client
        .read(&"orderbook_orders".to_string())
        .await
        .unwrap();
    let repriced: Vec<Order> = serde_json::from_str(&raw).unwrap();
    assert!(
        repriced
            .iter()
            .any(|order| order.price == Fixed::from_units(96)),
        "the second amend reaches the engine without a 1 s throttle"
    );

    engine.shutdown().await.unwrap();
    api.shutdown().await;
    raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(engine_dir);
    let _ = std::fs::remove_dir_all(ledger_dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stalled_targets_do_not_block_the_live_target() {
    let ledger_dir = unique_dir("stall-ledger");
    let engine_dir = unique_dir("stall-engine");
    std::fs::create_dir_all(&ledger_dir).unwrap();
    let log =
        LedgerLogStore::open_with_segment_size_and_sync(ledger_dir.join("log"), 1 << 20, true)
            .unwrap();
    let state_machine = LedgerStateMachine::open(ledger_dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "ledger-dispatch-stall".to_string(),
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
    raft.initialize(BTreeMap::from([(1, openraft::BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_ledger_leader(&raft).await;
    let api = matchengine_ledger::api::spawn(raft.clone(), state_machine.clone())
        .await
        .unwrap();
    let mut ledger = LedgerClient::connect(api.addr).await.unwrap();
    assert!(
        ledger
            .submit(&LedgerCommand::Deposit {
                user: 7,
                asset: 2,
                amount: Fixed::from_units(10_000),
                external_ref: 1,
            })
            .await
            .unwrap()
            .is_ok()
    );

    let engine = build_match_engine_node(
        1,
        STALL_ENGINE_ADDR.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_dir).with_instance_prefix("dispatch-stall"),
    )
    .await
    .unwrap();
    let engine_client =
        MatchEngineClient::<MatchEngineTypeConfig>::new(1, STALL_ENGINE_ADDR.to_string());
    engine_client.init().await.unwrap().unwrap();
    wait_engine_leader(&engine_client).await;
    engine_client
        .provision_symbol(SymbolConfig::new(1, 2, 4).unwrap())
        .await
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    place_intent_on(&mut ledger, 1, 10, 20, 30, 90, TimeInForce::Gtc).await;
    for (target, order_id) in [(2, 20), (3, 21), (4, 22)] {
        place_intent_on(
            &mut ledger,
            target,
            order_id,
            order_id + 100,
            order_id + 100,
            90,
            TimeInForce::Gtc,
        )
        .await;
    }

    // Accept TCP connections but never answer HTTP/2, so each stalled target
    // waits for the dispatcher's 5 s RPC timeout.
    let mut stalled = Vec::new();
    for port in [21_993u16, 21_994, 21_995] {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .unwrap();
        stalled.push(tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(20)).await;
            drop(stream);
        }));
    }

    let targets = HashMap::from([
        (
            1,
            EngineTarget {
                http_addr: STALL_ENGINE_ADDR.to_string(),
                engine_id: 1,
            },
        ),
        (
            2,
            EngineTarget {
                http_addr: "127.0.0.1:20993".to_string(),
                engine_id: 2,
            },
        ),
        (
            3,
            EngineTarget {
                http_addr: "127.0.0.1:20994".to_string(),
                engine_id: 3,
            },
        ),
        (
            4,
            EngineTarget {
                http_addr: "127.0.0.1:20995".to_string(),
                engine_id: 4,
            },
        ),
    ]);
    let mut dispatcher = Dispatcher::new(
        LedgerClient::connect(api.addr).await.unwrap(),
        targets,
        16,
        Duration::from_millis(50),
    )
    .unwrap()
    .with_lease(909, 20_000)
    .with_grace(0)
    .with_batch_max(8)
    .with_target_concurrency(4);

    let started = Instant::now();
    let dispatched = dispatcher.run_once().await.unwrap();
    let elapsed = started.elapsed();
    assert_eq!(dispatched, 1, "only the live target dispatches a batch");
    assert!(
        elapsed < Duration::from_secs(10),
        "three stalled targets ran serially: {elapsed:?}"
    );

    let mut check = LedgerClient::connect(api.addr).await.unwrap();
    let live = check.order(10).await.unwrap().unwrap();
    assert_eq!(live.order.state, OrderState::Open);
    for order_id in [20, 21, 22] {
        assert_eq!(
            check.order(order_id).await.unwrap().unwrap().order.state,
            OrderState::PendingSubmit
        );
    }

    for task in stalled {
        task.abort();
    }
    engine.shutdown().await.unwrap();
    api.shutdown().await;
    raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(engine_dir);
    let _ = std::fs::remove_dir_all(ledger_dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pending_amend_reconciles_from_the_engine_and_cancel_breaks_a_stuck_amend() {
    const RECONCILE_ENGINE_ADDR: &str = "127.0.0.1:21998";
    let ledger_dir = unique_dir("reconcile-ledger");
    let engine_dir = unique_dir("reconcile-engine");
    std::fs::create_dir_all(&ledger_dir).unwrap();
    std::fs::create_dir_all(&engine_dir).unwrap();
    let log =
        LedgerLogStore::open_with_segment_size_and_sync(ledger_dir.join("log"), 1 << 20, true)
            .unwrap();
    let state_machine = LedgerStateMachine::open(ledger_dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "ledger-dispatch-reconcile".to_string(),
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
    raft.initialize(BTreeMap::from([(1, openraft::BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_ledger_leader(&raft).await;
    let api = matchengine_ledger::api::spawn(raft.clone(), state_machine.clone())
        .await
        .unwrap();
    let mut ledger = LedgerClient::connect(api.addr).await.unwrap();
    assert!(
        ledger
            .submit(&LedgerCommand::Deposit {
                user: 7,
                asset: 2,
                amount: Fixed::from_units(1_000),
                external_ref: 1,
            })
            .await
            .unwrap()
            .is_ok()
    );

    let engine = build_match_engine_node(
        1,
        RECONCILE_ENGINE_ADDR.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_dir).with_instance_prefix("dispatch-reconcile"),
    )
    .await
    .unwrap();
    let engine_client =
        MatchEngineClient::<MatchEngineTypeConfig>::new(1, RECONCILE_ENGINE_ADDR.to_string());
    engine_client.init().await.unwrap().unwrap();
    wait_engine_leader(&engine_client).await;
    engine_client
        .provision_symbol(SymbolConfig::new(1, 2, 4).unwrap())
        .await
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let targets = HashMap::from([(
        1,
        EngineTarget {
            http_addr: RECONCILE_ENGINE_ADDR.to_string(),
            engine_id: 1,
        },
    )]);
    let mut dispatcher = Dispatcher::new(
        LedgerClient::connect(api.addr).await.unwrap(),
        targets.clone(),
        16,
        Duration::from_millis(50),
    )
    .unwrap()
    .with_lease(808, 5_000)
    .with_grace(0)
    .with_reconcile_interval(Duration::from_millis(1));

    // Place and amend order 20; the engine applies the amend but no ingestor
    // consumes the `Amended` event, leaving the ledger's pending amend stuck.
    place_intent_on(&mut ledger, 1, 20, 120, 220, 90, TimeInForce::Gtc).await;
    assert_eq!(dispatcher.run_once().await.unwrap(), 1);
    let old_sequence = ledger
        .order(20)
        .await
        .unwrap()
        .unwrap()
        .order
        .engine_sequence
        .expect("initial bind");
    assert!(
        ledger
            .submit(&LedgerCommand::AmendIntent {
                order_id: 20,
                new_price: Fixed::from_units(95),
                new_volume: Fixed::from_units(1),
                new_hold_amount: Fixed::from_units(95),
            })
            .await
            .unwrap()
            .is_ok()
    );
    assert_eq!(dispatcher.run_once().await.unwrap(), 1);
    assert_eq!(dispatcher.stats().amended, 1);
    let raw = engine_client
        .read(&"orderbook_orders".to_string())
        .await
        .unwrap();
    let orders: Vec<Order> = serde_json::from_str(&raw).unwrap();
    let moved = orders
        .iter()
        .find(|order| order.price == Fixed::from_units(95))
        .expect("engine moved the amended order");
    let moved_sequence = moved.sequence;
    assert_ne!(old_sequence, moved_sequence);
    let stuck = ledger.order(20).await.unwrap().unwrap();
    assert!(stuck.order.pending_amend.is_some());
    assert_eq!(
        stuck.amend,
        Some(matchengine_ledger::types::OutboxState::Done)
    );

    // Advance the replicated ledger cursor to the engine's latest event
    // without consuming the real Amended event; reconciliation must then read
    // the live book and finish the pending amend.
    let last_event = engine_client
        .events_status()
        .await
        .unwrap()
        .last_event_id
        .expect("engine retains the placement/amend events");
    let applied = ledger
        .submit(&LedgerCommand::ApplyEngineEvents {
            target: 1,
            engine_id: 1,
            events: vec![EngineEvent {
                event_id: last_event,
                kind: EngineEventKind::Rested,
                order_sequence: 999_999,
                counterparty_sequence: None,
                previous_sequence: None,
                side: matchengine_ledger::types::OrderSide::Buy,
                price: Fixed::from_units(1),
                volume: Fixed::from_units(1),
                notional: Fixed::ZERO,
                taker_fee: Fixed::ZERO,
                taker_fee_leg: FeeLeg::Quote,
                maker_fee: Fixed::ZERO,
                maker_fee_leg: FeeLeg::Quote,
            }],
        })
        .await
        .unwrap();
    assert!(applied.is_ok(), "{applied}");
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert_eq!(dispatcher.run_once().await.unwrap(), 1);
    assert_eq!(dispatcher.stats().amends_reconciled, 1);
    let reconciled = ledger.order(20).await.unwrap().unwrap();
    assert_eq!(reconciled.order.price, Fixed::from_units(95));
    assert_eq!(reconciled.order.engine_sequence, Some(moved_sequence));
    assert!(reconciled.order.pending_amend.is_none());
    assert!(
        ledger
            .order_by_sequence(1, old_sequence)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        ledger
            .order_by_sequence(1, moved_sequence)
            .await
            .unwrap()
            .unwrap()
            .order
            .id,
        20
    );

    // A stuck pending amend also resolves through the cancel path instead of
    // deferring forever.
    place_intent_on(&mut ledger, 1, 21, 121, 221, 80, TimeInForce::Gtc).await;
    assert_eq!(dispatcher.run_once().await.unwrap(), 1);
    assert!(
        ledger
            .submit(&LedgerCommand::AmendIntent {
                order_id: 21,
                new_price: Fixed::from_units(85),
                new_volume: Fixed::from_units(1),
                new_hold_amount: Fixed::from_units(85),
            })
            .await
            .unwrap()
            .is_ok()
    );
    assert_eq!(dispatcher.run_once().await.unwrap(), 1);
    assert_eq!(dispatcher.stats().amended, 2);
    let raw = engine_client
        .read(&"orderbook_orders".to_string())
        .await
        .unwrap();
    let orders: Vec<Order> = serde_json::from_str(&raw).unwrap();
    let second_moved = orders
        .iter()
        .find(|order| order.price == Fixed::from_units(85))
        .expect("second amended order moved")
        .sequence;
    let last_event = engine_client
        .events_status()
        .await
        .unwrap()
        .last_event_id
        .unwrap();
    let applied = ledger
        .submit(&LedgerCommand::ApplyEngineEvents {
            target: 1,
            engine_id: 1,
            events: vec![EngineEvent {
                event_id: last_event,
                kind: EngineEventKind::Rested,
                order_sequence: 999_998,
                counterparty_sequence: None,
                previous_sequence: None,
                side: matchengine_ledger::types::OrderSide::Buy,
                price: Fixed::from_units(1),
                volume: Fixed::from_units(1),
                notional: Fixed::ZERO,
                taker_fee: Fixed::ZERO,
                taker_fee_leg: FeeLeg::Quote,
                maker_fee: Fixed::ZERO,
                maker_fee_leg: FeeLeg::Quote,
            }],
        })
        .await
        .unwrap();
    assert!(applied.is_ok(), "{applied}");
    assert!(
        ledger
            .submit(&LedgerCommand::CancelIntent { order_id: 21 })
            .await
            .unwrap()
            .is_ok()
    );
    let mut cancel_dispatcher = Dispatcher::new(
        LedgerClient::connect(api.addr).await.unwrap(),
        targets,
        16,
        Duration::from_millis(50),
    )
    .unwrap()
    .with_lease(809, 5_000)
    .with_grace(0)
    .with_reconcile_interval(Duration::ZERO);
    assert_eq!(cancel_dispatcher.run_once().await.unwrap(), 1);
    let raw = engine_client
        .read(&"orderbook_orders".to_string())
        .await
        .unwrap();
    let orders: Vec<Order> = serde_json::from_str(&raw).unwrap();
    assert!(
        orders.iter().all(|order| order.sequence != second_moved),
        "cancel with a pending amend must remove the live engine order"
    );
    let mid_cancel = ledger.order(21).await.unwrap().unwrap();
    assert!(mid_cancel.order.pending_amend.is_none());
    assert_eq!(mid_cancel.order.engine_sequence, Some(second_moved));
    assert!(mid_cancel.order.cancel_pending);

    // Consume the engine's Cancelled event for the new sequence; the intent
    // must release its hold and clear both pending flags.
    let last_event = engine_client
        .events_status()
        .await
        .unwrap()
        .last_event_id
        .unwrap();
    let cancelled = ledger
        .submit(&LedgerCommand::ApplyEngineEvents {
            target: 1,
            engine_id: 1,
            events: vec![EngineEvent {
                event_id: last_event,
                kind: EngineEventKind::Cancelled,
                order_sequence: second_moved,
                counterparty_sequence: None,
                previous_sequence: None,
                side: matchengine_ledger::types::OrderSide::Buy,
                price: Fixed::from_units(85),
                volume: Fixed::from_units(1),
                notional: Fixed::ZERO,
                taker_fee: Fixed::ZERO,
                taker_fee_leg: FeeLeg::Quote,
                maker_fee: Fixed::ZERO,
                maker_fee_leg: FeeLeg::Quote,
            }],
        })
        .await
        .unwrap();
    assert!(cancelled.is_ok(), "{cancelled}");
    let done = ledger.order(21).await.unwrap().unwrap();
    assert_eq!(done.order.state, OrderState::Cancelled);
    assert!(!done.order.cancel_pending);
    assert!(done.order.pending_amend.is_none());
    assert_eq!(
        ledger.account(7, 2).await.unwrap().held,
        Fixed::from_units(95)
    );

    engine.shutdown().await.unwrap();
    api.shutdown().await;
    raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(engine_dir);
    let _ = std::fs::remove_dir_all(ledger_dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_submit_bind_conflicts_recover_or_quarantine_once() {
    const CONFLICT_ENGINE_ADDR: &str = "127.0.0.1:21989";
    let ledger_dir = unique_dir("conflict-ledger");
    let engine_dir = unique_dir("conflict-engine");
    std::fs::create_dir_all(&ledger_dir).unwrap();
    std::fs::create_dir_all(&engine_dir).unwrap();
    let log =
        LedgerLogStore::open_with_segment_size_and_sync(ledger_dir.join("log"), 1 << 20, true)
            .unwrap();
    let state_machine = LedgerStateMachine::open(ledger_dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "ledger-dispatch-conflict".to_string(),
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
    raft.initialize(BTreeMap::from([(1, openraft::BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_ledger_leader(&raft).await;
    let api = matchengine_ledger::api::spawn(raft.clone(), state_machine.clone())
        .await
        .unwrap();
    let mut ledger = LedgerClient::connect(api.addr).await.unwrap();
    assert!(
        ledger
            .submit(&LedgerCommand::Deposit {
                user: 7,
                asset: 2,
                amount: Fixed::from_units(10_000),
                external_ref: 1,
            })
            .await
            .unwrap()
            .is_ok()
    );

    let engine = build_match_engine_node(
        1,
        CONFLICT_ENGINE_ADDR.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_dir).with_instance_prefix("dispatch-conflict"),
    )
    .await
    .unwrap();
    let engine_client =
        MatchEngineClient::<MatchEngineTypeConfig>::new(1, CONFLICT_ENGINE_ADDR.to_string());
    engine_client.init().await.unwrap().unwrap();
    wait_engine_leader(&engine_client).await;
    engine_client
        .provision_symbol(SymbolConfig::new(1, 2, 4).unwrap())
        .await
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let targets = HashMap::from([(
        1,
        EngineTarget {
            http_addr: CONFLICT_ENGINE_ADDR.to_string(),
            engine_id: 1,
        },
    )]);

    // Terminal conflict: intent 40 has an engine submission at the sequence
    // still mapped to a retained cancelled ledger order 30. Recovery takes the
    // sequence over instead of looping.
    place_intent_on(&mut ledger, 1, 40, 140, 240, 80, TimeInForce::Gtc).await;
    let direct = engine_client
        .write(&matchengine_raft::store::MatchEngineRequest::Place {
            order: intent_order(80, TimeInForce::Gtc),
            client_order_id: Some("intent:40".to_string()),
        })
        .await
        .unwrap()
        .unwrap();
    let first_sequence = direct.data.sequence.expect("direct placement sequence");
    place_intent_on(&mut ledger, 1, 30, 130, 230, 80, TimeInForce::Gtc).await;
    assert!(
        ledger
            .submit(&LedgerCommand::BindOrder {
                order_id: 30,
                engine_id: 1,
                engine_sequence: first_sequence,
            })
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        ledger
            .submit(&LedgerCommand::CancelOrder { order_id: 30 })
            .await
            .unwrap()
            .is_ok()
    );
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let claimed = ledger.claim_outbox(701, now_ms, 1, 16, &[]).await.unwrap();
    assert!(
        claimed.iter().any(|record| record.order_id == 40),
        "{claimed:?}"
    );
    tokio::time::sleep(Duration::from_millis(10)).await;
    let mut recovery = Dispatcher::new(
        LedgerClient::connect(api.addr).await.unwrap(),
        targets.clone(),
        16,
        Duration::from_millis(50),
    )
    .unwrap()
    .with_lease(702, 5_000)
    .with_grace(0)
    .with_quarantine_after(1)
    .with_reconcile_interval(Duration::ZERO);
    assert_eq!(recovery.run_once().await.unwrap(), 1);
    assert_eq!(recovery.stats().recovered, 1);
    assert_eq!(recovery.stats().failures, 0);
    let recovered = ledger.order(40).await.unwrap().unwrap();
    assert_eq!(recovered.order.state, OrderState::Open);
    assert_eq!(recovered.order.engine_sequence, Some(first_sequence));
    assert_eq!(
        ledger
            .order(30)
            .await
            .unwrap()
            .unwrap()
            .order
            .engine_sequence,
        None
    );
    assert_eq!(
        ledger
            .order_by_sequence(1, first_sequence)
            .await
            .unwrap()
            .unwrap()
            .order
            .id,
        40
    );

    // Non-terminal conflict: intent 41 has an engine submission at the
    // sequence owned by live intent 31. Recovery quarantines 41 once with an
    // explicit reason and stops retrying.
    place_intent_on(&mut ledger, 1, 41, 141, 241, 81, TimeInForce::Gtc).await;
    let direct = engine_client
        .write(&matchengine_raft::store::MatchEngineRequest::Place {
            order: intent_order(81, TimeInForce::Gtc),
            client_order_id: Some("intent:41".to_string()),
        })
        .await
        .unwrap()
        .unwrap();
    let second_sequence = direct.data.sequence.expect("second direct sequence");
    place_intent_on(&mut ledger, 1, 31, 131, 231, 81, TimeInForce::Gtc).await;
    assert!(
        ledger
            .submit(&LedgerCommand::BindOrder {
                order_id: 31,
                engine_id: 1,
                engine_sequence: second_sequence,
            })
            .await
            .unwrap()
            .is_ok()
    );
    let claimed = ledger.claim_outbox(703, now_ms, 1, 16, &[]).await.unwrap();
    assert!(
        claimed.iter().any(|record| record.order_id == 41),
        "{claimed:?}"
    );
    tokio::time::sleep(Duration::from_millis(10)).await;
    let mut quarantine = Dispatcher::new(
        LedgerClient::connect(api.addr).await.unwrap(),
        targets.clone(),
        16,
        Duration::from_millis(50),
    )
    .unwrap()
    .with_lease(704, 5_000)
    .with_grace(0)
    .with_quarantine_after(1)
    .with_reconcile_interval(Duration::ZERO);
    assert_eq!(quarantine.run_once().await.unwrap(), 1);
    assert_eq!(quarantine.stats().quarantined, 1);
    assert_eq!(quarantine.stats().failures, 0);
    let quarantined = ledger.order(41).await.unwrap().unwrap();
    assert_eq!(quarantined.order.state, OrderState::Unknown);
    assert_eq!(quarantined.order.engine_sequence, None);
    assert_eq!(
        quarantined.submit,
        matchengine_ledger::types::OutboxState::Quarantined
    );
    assert_eq!(quarantine.run_once().await.unwrap(), 0);
    assert_eq!(quarantine.stats().quarantined, 1);
    assert_eq!(quarantine.stats().failures, 0);

    // Stale Cancel: the order is still resting in the engine, so the stale
    // cancel dispatches the engine cancel instead of quarantining the record
    // and leaving an orphan order behind.
    place_intent_on(&mut ledger, 1, 50, 150, 250, 82, TimeInForce::Gtc).await;
    let direct = engine_client
        .write(&matchengine_raft::store::MatchEngineRequest::Place {
            order: intent_order(82, TimeInForce::Gtc),
            client_order_id: Some("intent:50".to_string()),
        })
        .await
        .unwrap()
        .unwrap();
    let cancel_sequence = direct.data.sequence.expect("cancel placement sequence");
    assert!(
        ledger
            .submit(&LedgerCommand::BindOrder {
                order_id: 50,
                engine_id: 1,
                engine_sequence: cancel_sequence,
            })
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        ledger
            .submit(&LedgerCommand::CancelIntent { order_id: 50 })
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        ledger
            .submit(&LedgerCommand::Deposit {
                user: 7,
                asset: 2,
                amount: Fixed::from_units(1),
                external_ref: 2,
            })
            .await
            .unwrap()
            .is_ok()
    );
    let claimed = ledger.claim_outbox(705, now_ms, 1, 16, &[]).await.unwrap();
    assert!(
        claimed.iter().any(|record| record.order_id == 50
            && record.kind == matchengine_ledger::types::OutboxKind::Cancel),
        "{claimed:?}"
    );
    tokio::time::sleep(Duration::from_millis(10)).await;
    let mut stale_cancel = Dispatcher::new(
        LedgerClient::connect(api.addr).await.unwrap(),
        targets,
        16,
        Duration::from_millis(50),
    )
    .unwrap()
    .with_lease(706, 5_000)
    .with_grace(0)
    .with_quarantine_after(1)
    .with_reconcile_interval(Duration::ZERO);
    assert_eq!(stale_cancel.run_once().await.unwrap(), 1);
    assert_eq!(stale_cancel.stats().cancelled, 1);
    assert_eq!(stale_cancel.stats().quarantined, 0);
    assert_eq!(stale_cancel.stats().failures, 0);
    let raw = engine_client
        .read(&"orderbook_orders".to_string())
        .await
        .unwrap();
    let orders: Vec<Order> = serde_json::from_str(&raw).unwrap();
    assert!(
        orders.iter().all(|order| order.sequence != cancel_sequence),
        "stale cancel left the engine order resting"
    );
    let cancel_view = ledger.order(50).await.unwrap().unwrap();
    assert_eq!(
        cancel_view.cancel,
        Some(matchengine_ledger::types::OutboxState::Pending)
    );
    assert!(cancel_view.order.cancel_pending);

    engine.shutdown().await.unwrap();
    api.shutdown().await;
    raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(engine_dir);
    let _ = std::fs::remove_dir_all(ledger_dir);
}
