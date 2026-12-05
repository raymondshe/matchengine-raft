//! Recovery dispatcher: a committed PlaceIntent is submitted to the engine and bound.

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
use matchengine_raft::match_result::EventId;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use matchengine_raft::order_book::SymbolConfig;
use matchengine_raft::order_book::TimeInForce;
use matchengine_raft::store::MatchEngineRequest;
use openraft::async_runtime::WatchReceiver;

const ENGINE_ADDR: &str = "127.0.0.1:21991";

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-ledger-dispatch-{label}-{}-{nanos}-{counter}",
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

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn await_pending_wakes_an_idle_dispatcher() {
    let ledger_dir = unique_dir("await-pending");
    std::fs::create_dir_all(&ledger_dir).unwrap();
    let log =
        LedgerLogStore::open_with_segment_size_and_sync(ledger_dir.join("log"), 1 << 20, true)
            .unwrap();
    let state_machine = LedgerStateMachine::open(ledger_dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "ledger-await-pending".to_string(),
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
    let mut client = LedgerClient::connect(api.addr).await.unwrap();
    assert!(
        client
            .submit(&LedgerCommand::Deposit {
                user: 7,
                asset: 2,
                amount: Fixed::from_units(500),
                external_ref: 1,
            })
            .await
            .unwrap()
            .is_ok()
    );

    let targets = HashMap::from([(
        1,
        EngineTarget {
            http_addr: "127.0.0.1:1".to_string(),
            engine_id: 1,
        },
    )]);
    let mut dispatcher = Dispatcher::new(
        LedgerClient::connect(api.addr).await.unwrap(),
        targets.clone(),
        16,
        Duration::from_millis(25),
    )
    .unwrap()
    .with_lease(303, 5_000)
    .with_grace(0)
    .with_await_pending(Duration::from_millis(5_000));

    let waiter = tokio::spawn(async move {
        let ready = dispatcher.wait_for_work().await;
        (dispatcher, ready)
    });
    tokio::time::sleep(Duration::from_millis(50)).await;

    let mut engine_order = Order::new(
        OrderSide::Buy,
        Fixed::from_units(100),
        Fixed::from_units(1),
        0,
    );
    engine_order.symbol_id = 1;
    assert!(
        client
            .submit(&LedgerCommand::PlaceIntent {
                order_id: 100,
                client_key: 101,
                user: 7,
                target: 1,
                side: matchengine_ledger::types::OrderSide::Buy,
                base_asset: 1,
                quote_asset: 2,
                price: Fixed::from_units(100),
                volume: Fixed::from_units(1),
                hold_id: 110,
                hold_asset: 2,
                hold_amount: Fixed::from_units(100),
                engine_order,
            })
            .await
            .unwrap()
            .is_ok()
    );

    let (dispatcher, ready) = waiter.await.unwrap();
    assert!(
        ready,
        "the applied-sequence watch did not wake the dispatcher"
    );
    assert_eq!(dispatcher.stats().await_ready, 1);

    // The preview did not claim. Lease the record to another worker; a second
    // dispatcher must not wake for a merely-pending, unclaimable record.
    let claimer = LedgerClient::connect(api.addr).await.unwrap();
    assert_eq!(
        claimer
            .claim_outbox(999, now_ms(), 30_000, 16, &[])
            .await
            .unwrap()
            .len(),
        1
    );
    let mut other = Dispatcher::new(
        LedgerClient::connect(api.addr).await.unwrap(),
        targets,
        16,
        Duration::from_millis(25),
    )
    .unwrap()
    .with_lease(404, 5_000)
    .with_grace(0)
    .with_await_pending(Duration::from_millis(100));
    let began = Instant::now();
    assert!(other.wait_for_work().await);
    assert!(
        began.elapsed() >= Duration::from_millis(90),
        "returned after {:?}",
        began.elapsed()
    );
    assert_eq!(other.stats().await_timeouts, 1);

    api.shutdown().await;
    raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(ledger_dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn committed_place_intent_is_dispatched_and_bound_once() {
    let ledger_dir = unique_dir("ledger");
    let engine_dir = unique_dir("engine");
    std::fs::create_dir_all(&ledger_dir).unwrap();
    let log =
        LedgerLogStore::open_with_segment_size_and_sync(ledger_dir.join("log"), 1 << 20, true)
            .unwrap();
    let state_machine = LedgerStateMachine::open(ledger_dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "ledger-dispatch-e2e".to_string(),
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
        StorageConfig::new(&engine_dir).with_instance_prefix("dispatch-e2e"),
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

    let mut engine_order = Order::new(
        OrderSide::Buy,
        Fixed::from_units(100),
        Fixed::from_units(1),
        0,
    );
    engine_order.symbol_id = 1;
    assert!(
        ledger
            .submit(&LedgerCommand::PlaceIntent {
                order_id: 42,
                client_key: 43,
                user: 7,
                target: 1,
                side: matchengine_ledger::types::OrderSide::Buy,
                base_asset: 1,
                quote_asset: 2,
                price: Fixed::from_units(100),
                volume: Fixed::from_units(1),
                hold_id: 44,
                hold_asset: 2,
                hold_amount: Fixed::from_units(100),
                engine_order,
            })
            .await
            .unwrap()
            .is_ok()
    );
    assert_eq!(ledger.pending_outbox(10).await.unwrap().len(), 1);

    let targets = HashMap::from([(
        1,
        EngineTarget {
            http_addr: ENGINE_ADDR.to_string(),
            engine_id: 1,
        },
    )]);
    let mut first = Dispatcher::new(
        LedgerClient::connect(api.addr).await.unwrap(),
        targets.clone(),
        16,
        Duration::from_millis(50),
    )
    .unwrap()
    .with_lease(101, 5_000)
    .with_grace(0);
    let mut second = Dispatcher::new(
        LedgerClient::connect(api.addr).await.unwrap(),
        targets,
        16,
        Duration::from_millis(50),
    )
    .unwrap()
    .with_lease(202, 5_000)
    .with_grace(0);

    // Two recovery replicas run at once. The advisory claim gives the record
    // to exactly one of them; the other must not duplicate the engine write.
    let (first_scanned, second_scanned) = tokio::join!(first.run_once(), second.run_once());
    assert_eq!(
        first_scanned.unwrap() + second_scanned.unwrap(),
        1,
        "exactly one dispatcher should claim the pending record"
    );
    assert_eq!(first.stats().submitted + second.stats().submitted, 1);

    let raw = engine_client
        .read(&"orderbook_orders".to_string())
        .await
        .unwrap();
    let orders: Vec<Order> = serde_json::from_str(&raw).unwrap();
    assert_eq!(orders.len(), 1);
    assert_eq!(orders[0].sequence, 0);

    let mut check = LedgerClient::connect(api.addr).await.unwrap();
    let view = check.order(42).await.unwrap().unwrap();
    assert_eq!(view.order.state, OrderState::Open);
    assert_eq!(view.order.engine_sequence, Some(0));
    assert!(check.pending_outbox(10).await.unwrap().is_empty());

    // A second pass from either replica is a no-op and does not create a
    // second order.
    let scanned = first.run_once().await.unwrap() + second.run_once().await.unwrap();
    assert_eq!(scanned, 0);
    let raw = engine_client
        .read(&"orderbook_orders".to_string())
        .await
        .unwrap();
    let orders: Vec<Order> = serde_json::from_str(&raw).unwrap();
    assert_eq!(orders.len(), 1);

    // Application-level rejection parity: the engine reports FOK/post-only/
    // crossing failures as a `Rejected` event with `error: None`. The
    // dispatcher must reject the intent and must not bind the sequence.
    let mut ask = Order::new(
        OrderSide::Sell,
        Fixed::from_units(105),
        Fixed::from_units(1),
        0,
    );
    ask.symbol_id = 1;
    let ask_response = engine_client
        .write(&MatchEngineRequest::Place {
            order: ask,
            client_order_id: None,
        })
        .await
        .unwrap()
        .unwrap();
    assert!(ask_response.data.error.is_none());

    let mut fok_order = Order::new(
        OrderSide::Buy,
        Fixed::from_units(100),
        Fixed::from_units(1),
        0,
    );
    fok_order.symbol_id = 1;
    fok_order.tif = TimeInForce::Fok;
    assert!(
        ledger
            .submit(&LedgerCommand::PlaceIntent {
                order_id: 45,
                client_key: 46,
                user: 7,
                target: 1,
                side: matchengine_ledger::types::OrderSide::Buy,
                base_asset: 1,
                quote_asset: 2,
                price: Fixed::from_units(100),
                volume: Fixed::from_units(1),
                hold_id: 47,
                hold_asset: 2,
                hold_amount: Fixed::from_units(100),
                engine_order: fok_order,
            })
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        ledger
            .submit(&LedgerCommand::AmendIntent {
                order_id: 42,
                new_price: Fixed::from_units(110),
                new_volume: Fixed::from_units(1),
                new_hold_amount: Fixed::from_units(110),
            })
            .await
            .unwrap()
            .is_ok()
    );

    let dispatched = first.run_once().await.unwrap();
    assert_eq!(dispatched, 2, "both rejected intents must be dispatched");
    assert_eq!(first.stats().rejected, 2);
    assert_eq!(first.stats().amended, 0);

    let fok = check.order(45).await.unwrap().unwrap();
    assert_eq!(fok.order.state, OrderState::Rejected);
    assert_eq!(fok.order.engine_sequence, None);
    assert_eq!(fok.order.hold_amount, Fixed::ZERO);

    let open = check.order(42).await.unwrap().unwrap();
    assert_eq!(open.order.state, OrderState::Open);
    assert_eq!(open.order.engine_sequence, Some(0));
    assert_eq!(open.order.hold_amount, Fixed::from_units(100));
    assert!(open.order.pending_amend.is_none());
    assert_eq!(
        open.amend,
        Some(matchengine_ledger::types::OutboxState::Dead)
    );
    assert!(check.pending_outbox(10).await.unwrap().is_empty());
    assert_eq!(
        check.account(7, 2).await.unwrap().held,
        Fixed::from_units(100)
    );

    // A Pending record that an earlier dispatcher already claimed and that
    // outlives the safe sequence window is quarantined instead of retried:
    // that dispatcher may have written to the engine before its response was
    // lost, and the engine dedupe key may have been evicted, so a retry could
    // duplicate the order. A record that was merely queued behind a burst is
    // *not* quarantined (see the next block): age alone says the dispatcher
    // is behind, not that the intent is unrecoverable.
    let mut stale_order = Order::new(
        OrderSide::Buy,
        Fixed::from_units(90),
        Fixed::from_units(1),
        0,
    );
    stale_order.symbol_id = 1;
    assert!(
        ledger
            .submit(&LedgerCommand::PlaceIntent {
                order_id: 48,
                client_key: 49,
                user: 7,
                target: 1,
                side: matchengine_ledger::types::OrderSide::Buy,
                base_asset: 1,
                quote_asset: 2,
                price: Fixed::from_units(90),
                volume: Fixed::from_units(1),
                hold_id: 50,
                hold_asset: 2,
                hold_amount: Fixed::from_units(90),
                engine_order: stale_order,
            })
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

    let mut quarantine = Dispatcher::new(
        LedgerClient::connect(api.addr).await.unwrap(),
        HashMap::from([(
            1,
            EngineTarget {
                http_addr: ENGINE_ADDR.to_string(),
                engine_id: 1,
            },
        )]),
        16,
        Duration::from_millis(50),
    )
    .unwrap()
    .with_lease(303, 5_000)
    .with_grace(0)
    .with_quarantine_after(1);
    // Simulate the dispatcher that claimed this record and died before the
    // bind. The claim is replicated, so the next dispatcher knows the engine
    // may already hold the order. The 1 ms lease lapses before the run.
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let claimed = check.claim_outbox(777, now_ms, 1, 10, &[]).await.unwrap();
    assert_eq!(1, claimed.len(), "the stale record is claimable");
    assert_eq!(0, claimed[0].attempts, "the first claim reads as zero");
    tokio::time::sleep(Duration::from_millis(10)).await;
    let scanned = quarantine.run_once().await.unwrap();
    assert_eq!(scanned, 1, "the stale record is claimed once");
    assert_eq!(quarantine.stats().quarantined, 1);
    assert_eq!(quarantine.stats().submitted, 0);

    let stale = check.order(48).await.unwrap().unwrap();
    assert_eq!(stale.order.state, OrderState::Unknown);
    assert_eq!(stale.order.engine_sequence, None);
    assert_eq!(
        stale.submit,
        matchengine_ledger::types::OutboxState::Quarantined
    );
    assert_eq!(
        check.account(7, 2).await.unwrap().held,
        Fixed::from_units(190)
    );
    assert!(check.pending_outbox(10).await.unwrap().is_empty());

    let raw = engine_client
        .read(&"orderbook_orders".to_string())
        .await
        .unwrap();
    let orders: Vec<Order> = serde_json::from_str(&raw).unwrap();
    assert!(
        orders.iter().all(|order| order.id != 48),
        "a quarantined intent must not reach the engine"
    );

    // Operator reconciliation: once the engine sequence is known to be absent,
    // cancelling the intent releases the retained hold and closes the record.
    assert!(
        check
            .submit(&LedgerCommand::CancelOrder { order_id: 48 })
            .await
            .unwrap()
            .is_ok()
    );
    let cleared = check.order(48).await.unwrap().unwrap();
    assert_eq!(cleared.order.state, OrderState::Cancelled);
    assert_eq!(cleared.submit, matchengine_ledger::types::OutboxState::Done);
    assert_eq!(
        check.account(7, 2).await.unwrap().held,
        Fixed::from_units(100)
    );

    // A burst of placements can push a healthy record far behind the ledger
    // head before any dispatcher has seen it. That is not the eviction case:
    // no dispatcher can have written it yet, so the first claim must dispatch
    // it normally instead of quarantining it for being old.
    let mut burst_order = Order::new(
        OrderSide::Buy,
        Fixed::from_units(70),
        Fixed::from_units(1),
        0,
    );
    burst_order.symbol_id = 1;
    assert!(
        ledger
            .submit(&LedgerCommand::PlaceIntent {
                order_id: 70,
                client_key: 71,
                user: 7,
                target: 1,
                side: matchengine_ledger::types::OrderSide::Buy,
                base_asset: 1,
                quote_asset: 2,
                price: Fixed::from_units(70),
                volume: Fixed::from_units(1),
                hold_id: 72,
                hold_asset: 2,
                hold_amount: Fixed::from_units(70),
                engine_order: burst_order,
            })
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
                external_ref: 4,
            })
            .await
            .unwrap()
            .is_ok()
    );
    let mut burst = Dispatcher::new(
        LedgerClient::connect(api.addr).await.unwrap(),
        HashMap::from([(
            1,
            EngineTarget {
                http_addr: ENGINE_ADDR.to_string(),
                engine_id: 1,
            },
        )]),
        16,
        Duration::from_millis(50),
    )
    .unwrap()
    .with_lease(404, 5_000)
    .with_grace(0)
    .with_quarantine_after(1);
    assert_eq!(burst.run_once().await.unwrap(), 1);
    assert_eq!(burst.stats().submitted, 1);
    assert_eq!(burst.stats().quarantined, 0);
    let placed = check.order(70).await.unwrap().unwrap();
    assert_eq!(placed.order.state, OrderState::Open);
    let burst_sequence = placed.order.engine_sequence.expect("bound sequence");
    let raw = engine_client
        .read(&"orderbook_orders".to_string())
        .await
        .unwrap();
    let orders: Vec<Order> = serde_json::from_str(&raw).unwrap();
    assert!(
        orders.iter().any(|order| order.sequence == burst_sequence),
        "a stale first claim must still reach the engine"
    );

    // A stale Submit whose engine record is still retained is recovered by
    // lookup instead of being quarantined. The dispatcher must bind the
    // original sequence and must not write a second engine order.
    let mut recovered_order = Order::new(
        OrderSide::Buy,
        Fixed::from_units(80),
        Fixed::from_units(1),
        0,
    );
    recovered_order.symbol_id = 1;
    assert!(
        ledger
            .submit(&LedgerCommand::PlaceIntent {
                order_id: 60,
                client_key: 62,
                user: 7,
                target: 1,
                side: matchengine_ledger::types::OrderSide::Buy,
                base_asset: 1,
                quote_asset: 2,
                price: Fixed::from_units(80),
                volume: Fixed::from_units(1),
                hold_id: 63,
                hold_asset: 2,
                hold_amount: Fixed::from_units(80),
                engine_order: recovered_order,
            })
            .await
            .unwrap()
            .is_ok()
    );
    // Simulate a dispatcher crash after the engine write but before its bind:
    // the engine already has the deterministic `intent:60` order, while the
    // ledger still shows PendingSubmit. The recovery dispatcher must find the
    // retained engine submission and bind its original sequence rather than
    // writing a second order.
    let direct = engine_client
        .write(&MatchEngineRequest::Place {
            order: recovered_order,
            client_order_id: Some("intent:60".to_string()),
        })
        .await
        .unwrap()
        .unwrap();
    let direct_sequence = direct.data.sequence.expect("direct placement sequence");
    assert!(
        ledger
            .submit(&LedgerCommand::Deposit {
                user: 7,
                asset: 2,
                amount: Fixed::from_units(1),
                external_ref: 3,
            })
            .await
            .unwrap()
            .is_ok()
    );

    let mut recovery = Dispatcher::new(
        LedgerClient::connect(api.addr).await.unwrap(),
        HashMap::from([(
            1,
            EngineTarget {
                http_addr: ENGINE_ADDR.to_string(),
                engine_id: 1,
            },
        )]),
        16,
        Duration::from_millis(50),
    )
    .unwrap()
    .with_lease(505, 5_000)
    .with_grace(0)
    .with_quarantine_after(1);
    // The crashed dispatcher claimed this record before it wrote to the
    // engine; the durable claim is what tells the recovery pass to look the
    // submission up instead of writing a second order.
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let claimed = check.claim_outbox(888, now_ms, 1, 10, &[]).await.unwrap();
    assert_eq!(1, claimed.len(), "the pending record is claimable");
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(recovery.run_once().await.unwrap(), 1);
    assert_eq!(recovery.stats().recovered, 1);
    assert_eq!(recovery.stats().submitted, 0);
    assert_eq!(recovery.stats().quarantined, 0);

    let recovered = check.order(60).await.unwrap().unwrap();
    assert_eq!(recovered.order.state, OrderState::Open);
    assert_eq!(recovered.order.engine_sequence, Some(direct_sequence));
    assert!(check.pending_outbox(10).await.unwrap().is_empty());
    let raw = engine_client
        .read(&"orderbook_orders".to_string())
        .await
        .unwrap();
    let orders: Vec<Order> = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        1,
        orders
            .iter()
            .filter(|order| order.sequence == direct_sequence)
            .count(),
        "lookup recovery must not place a duplicate engine order"
    );
    assert_eq!(
        0,
        recovery.run_once().await.unwrap(),
        "the recovered record must not be dispatched again"
    );

    // The retention monitor is the backup for a stopped ingestor: a cursor
    // older than the engine's retained window closes the target even though no
    // worker observed `CursorExpired`.
    let applied = check
        .submit(&LedgerCommand::ApplyEngineEvents {
            target: 1,
            engine_id: 1,
            events: vec![EngineEvent {
                event_id: EventId {
                    log_index: 0,
                    ordinal: 0,
                },
                kind: EngineEventKind::Rested,
                order_sequence: 999,
                counterparty_sequence: None,
                previous_sequence: None,
                side: matchengine_ledger::types::OrderSide::Buy,
                price: Fixed::from_units(80),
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

    let mut monitor = Dispatcher::new(
        LedgerClient::connect(api.addr).await.unwrap(),
        HashMap::from([(
            1,
            EngineTarget {
                http_addr: ENGINE_ADDR.to_string(),
                engine_id: 1,
            },
        )]),
        16,
        Duration::from_millis(50),
    )
    .unwrap()
    .with_lease(606, 5_000)
    .with_retention_interval(Duration::from_millis(1));
    monitor.check_retention_once().await;
    assert_eq!(monitor.stats().retention_closed, 1);
    let state = state_machine.state().await;
    let status = state
        .target_status()
        .get(&1)
        .expect("monitor closes the stale target");
    assert!(status.close_only);
    assert!(status.reason.contains("older than retained engine event"));

    engine.shutdown().await.unwrap();
    api.shutdown().await;
    raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(engine_dir);
    let _ = std::fs::remove_dir_all(ledger_dir);
}
