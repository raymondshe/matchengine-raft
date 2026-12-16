//! End-to-end acceptance for ledger-only BFF placement (#37f).
//!
//! The BFF writes a `PlaceIntent` and never calls the engine. The ledger
//! dispatcher performs the only engine `Place`. The test asserts the bound
//! sequence, one engine order, and idempotent retry behavior.

use std::collections::BTreeMap;
use std::collections::HashMap;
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
use matchengine_ledger::dispatch::Dispatcher;
use matchengine_ledger::dispatch::EngineTarget;
use matchengine_ledger::ingest::GrpcEventSource;
use matchengine_ledger::ingest::IngestConfig;
use matchengine_ledger::ingest::Ingestor;
use matchengine_ledger::network::NoopNetworkFactory;
use matchengine_ledger::types::OrderState;
use matchengine_ledger::types::asset_id;
use matchengine_raft::MatchEngineTypeConfig;
use matchengine_raft::StorageConfig;
use matchengine_raft::build_match_engine_node;
use matchengine_raft::client::MatchEngineClient;
use matchengine_raft::default_raft_config;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use matchengine_raft::order_book::OrderType;
use matchengine_raft::order_book::SymbolConfig;
use matchengine_raft::order_book::VolumeUnit;
use openraft::async_runtime::WatchReceiver;

use crate::exchange_api::CancelParams;
use crate::exchange_api::PlaceParams;
use crate::exchange_api::QueryOrderParams;
use crate::freeze::Product;
use crate::state::AmendTicket;
use crate::state::BatchCancelTicket;
use crate::state::CancelTicket;
use crate::state::DemoApp;
use crate::state::OrderEntryMode;
use crate::state::PlaceBatchTicket;
use crate::state::PlaceOutcome;
use crate::state::PlaceTicket;
use crate::state::TargetSpec;

const ENGINE_ADDR: &str = "127.0.0.1:24995";
const ENGINE_ID: u64 = 1;
const LEDGER_TARGET: u64 = 1;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-bff-ledger-{label}-{}-{nanos}-{counter}",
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
            && metrics.current_leader == Some(ENGINE_ID)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("engine did not elect itself");
}

fn ticket(client_order_id: &str) -> PlaceTicket {
    PlaceTicket {
        side: OrderSide::Buy,
        user_id: 7,
        target: "btcusdt".to_string(),
        leverage: None,
        order_type: OrderType::Limit,
        tif: "GTC".to_string(),
        price: Some(Fixed::from_units(100)),
        volume: Fixed::from_units(1),
        volume_unit: VolumeUnit::Base,
        post_only: false,
        reduce_only: false,
        stop_price: None,
        display_volume: None,
        expiry_ms: None,
        maker_fee_rate: Fixed::ZERO,
        taker_fee_rate: Fixed::ZERO,
        client_order_id: Some(client_order_id.to_string()),
        wait_ms: None,
    }
}

fn accepted(outcome: PlaceOutcome) -> crate::state::OrderResult {
    match outcome {
        PlaceOutcome::Accepted(result) => result,
        PlaceOutcome::Pending(pending) => panic!(
            "expected a bound order, got state={} message={}",
            pending.state, pending.message
        ),
    }
}

async fn engine_orders(client: &MatchEngineClient<MatchEngineTypeConfig>) -> Vec<Order> {
    let raw = client.read(&"orderbook_orders".to_string()).await.unwrap();
    serde_json::from_str(&raw).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ledger_only_place_is_submitted_once_by_the_dispatcher() {
    let ledger_dir = unique_dir("ledger");
    let engine_dir = unique_dir("engine");
    std::fs::create_dir_all(&ledger_dir).unwrap();
    std::fs::create_dir_all(&engine_dir).unwrap();

    let log =
        LedgerLogStore::open_with_segment_size_and_sync(ledger_dir.join("log"), 1 << 20, true)
            .unwrap();
    let state_machine = LedgerStateMachine::open(ledger_dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "bff-ledger-order-entry".to_string(),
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

    let symbol = SymbolConfig::new(1, 2, 4).unwrap();
    let quote = asset_id(&symbol.quote_asset.code);
    let mut ledger = LedgerClient::connect(api.addr).await.unwrap();
    assert!(
        ledger
            .submit(&LedgerCommand::Deposit {
                user: 7,
                asset: quote,
                amount: Fixed::from_units(1_000),
                external_ref: 1,
            })
            .await
            .unwrap()
            .is_ok()
    );

    let engine = build_match_engine_node(
        ENGINE_ID,
        ENGINE_ADDR.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_dir).with_instance_prefix("bff-ledger-order-entry"),
    )
    .await
    .unwrap();
    let engine_client =
        MatchEngineClient::<MatchEngineTypeConfig>::new(ENGINE_ID, ENGINE_ADDR.to_string());
    engine_client.init().await.unwrap().unwrap();
    wait_engine_leader(&engine_client).await;
    engine_client
        .provision_symbol(symbol.clone())
        .await
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let dispatcher_client = LedgerClient::connect(api.addr).await.unwrap();
    let ingestor_client = LedgerClient::connect(api.addr).await.unwrap();
    let source = GrpcEventSource::connect(ENGINE_ADDR).await.unwrap();
    let mut ingestor = Ingestor::new(
        source,
        ingestor_client,
        IngestConfig {
            target: LEDGER_TARGET,
            engine_id: ENGINE_ID,
            page_limit: 128,
            idle_wait_ms: 10,
            retry_initial: Duration::from_millis(10),
            retry_max: Duration::from_millis(50),
            unknown_sequence_grace: Duration::from_secs(5),
            stall_log_interval: Duration::from_secs(30),
        },
    )
    .await
    .unwrap();
    let (ingest_shutdown_tx, ingest_shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let ingestor_task = tokio::spawn(async move {
        ingestor
            .run_until(async {
                let _ = ingest_shutdown_rx.await;
            })
            .await;
    });
    let mut dispatcher = Dispatcher::new(
        dispatcher_client,
        HashMap::from([(
            LEDGER_TARGET,
            EngineTarget {
                http_addr: ENGINE_ADDR.to_string(),
                engine_id: ENGINE_ID,
            },
        )]),
        128,
        Duration::from_millis(10),
    )
    .unwrap()
    .with_grace(0);
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let dispatcher_task = tokio::spawn(async move {
        dispatcher
            .run_until(async {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    let targets = vec![TargetSpec {
        id: "btcusdt".to_string(),
        label: "BTC/USDT".to_string(),
        engine: ENGINE_ADDR.to_string(),
        engine_id: ENGINE_ID,
        product: Product::Spot,
        phase: "trading".to_string(),
        chain_revision: 0,
        group: String::new(),
        engine_members: Vec::new(),
        ledger_addr: Some(api.addr.to_string()),
        ledger_target: Some(LEDGER_TARGET),
        perp_ledger_addr: None,
        perp_instrument: None,
        perp_target: None,
        perp_mark_addr: None,
        options_ledger_addr: None,
        options_contract: None,
        options_target: None,
        options_pricer_addr: None,
        market_data_addr: None,
        market_data_symbol: None,
        options_underlying: None,
        options_expiry_ts: None,
        options_strike: None,
        options_right: None,
        price_decimals: None,
        price_tick: None,
        quantity_decimals: None,
        quantity_step: None,
        quote_decimals: None,
        order_entry: Some(OrderEntryMode::Ledger),
    }];
    let app = DemoApp::new_with_config(targets, OrderEntryMode::Auto, Duration::from_secs(2));

    let first = accepted(app.place(ticket("flow-1")).await.unwrap());
    let sequence = first.sequence.expect("dispatcher-bound sequence");
    assert_eq!(first.state.as_deref(), Some("open"));
    let intent_id: u128 = first.intent_id.as_deref().unwrap().parse().unwrap();

    let view = ledger.order(intent_id).await.unwrap().unwrap();
    assert_eq!(view.order.state, OrderState::Open);
    assert_eq!(view.order.engine_sequence, Some(sequence));

    let orders = engine_orders(&engine_client).await;
    assert_eq!(
        1,
        orders.len(),
        "the dispatcher must write exactly one order"
    );
    assert_eq!(sequence, orders[0].sequence);

    // The same client key returns the existing intent and performs no second
    // engine write.
    let retry = accepted(app.place(ticket("flow-1")).await.unwrap());
    assert_eq!(Some(sequence), retry.sequence);
    assert_eq!(retry.intent_id, first.intent_id);
    assert!(retry.events.is_empty());
    assert_eq!(1, engine_orders(&engine_client).await.len());

    // A ledger-only amend is dispatched and confirmed without the BFF writing
    // the engine. A same-price reduction keeps the resting sequence.
    let amended = app
        .amend(AmendTicket {
            user_id: 7,
            target: "btcusdt".to_string(),
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            sequence,
            new_price: None,
            new_volume: Some(Fixed::from_raw(500_000_000_000_000_000)),
        })
        .await
        .unwrap();
    assert!(amended.error.is_none(), "{:?}", amended.error);
    assert_eq!(Some(sequence), amended.sequence);
    let view = ledger.order(intent_id).await.unwrap().unwrap();
    assert_eq!(
        view.order.open_volume(),
        Fixed::from_raw(500_000_000_000_000_000)
    );
    assert_eq!(1, engine_orders(&engine_client).await.len());

    // The Binance-compatible layer uses the same ledger-only path. Place at a
    // different price, query by orderId and by origClientOrderId, then cancel
    // by the client id.
    let exchange_order = crate::exchange_api::place_inner(
        &app,
        PlaceParams {
            symbol: "BTCUSDT".to_string(),
            side: "BUY".to_string(),
            order_type: "LIMIT".to_string(),
            time_in_force: Some("GTC".to_string()),
            quantity: Some("1".to_string()),
            quote_order_qty: None,
            price: Some("99".to_string()),
            stop_price: None,
            reduce_only: None,
            iceberg_qty: None,
            new_client_order_id: Some("exchange-1".to_string()),
            new_order_resp_type: Some("FULL".to_string()),
            good_till_date: None,
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    assert_eq!("BTCUSDT", exchange_order.symbol());
    assert_eq!("exchange-1", exchange_order.client_order_id());
    assert_eq!("NEW", exchange_order.status());
    assert!(exchange_order.order_id() > sequence);
    assert_eq!(2, engine_orders(&engine_client).await.len());

    let queried = crate::exchange_api::query_order_inner(
        &app,
        QueryOrderParams {
            symbol: "BTCUSDT".to_string(),
            order_id: Some(exchange_order.order_id()),
            orig_client_order_id: None,
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    assert_eq!(exchange_order.order_id(), queried.order_id());

    let queried_by_client = crate::exchange_api::query_order_inner(
        &app,
        QueryOrderParams {
            symbol: "BTCUSDT".to_string(),
            order_id: None,
            orig_client_order_id: Some("exchange-1".to_string()),
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    assert_eq!(exchange_order.order_id(), queried_by_client.order_id());
    assert_eq!("exchange-1", queried_by_client.client_order_id());

    let cancelled_exchange = crate::exchange_api::cancel_inner(
        &app,
        CancelParams {
            symbol: "BTCUSDT".to_string(),
            order_id: None,
            orig_client_order_id: Some("exchange-1".to_string()),
            new_client_order_id: Some("cancel-1".to_string()),
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    assert_eq!("CANCELED", cancelled_exchange.status());
    assert_eq!(1, engine_orders(&engine_client).await.len());

    // The direct cancel is dispatched by the ledger worker and the ingestor
    // applies the terminal engine event, releasing the hold.
    let cancelled = app
        .cancel(CancelTicket {
            user_id: 7,
            target: "btcusdt".to_string(),
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            sequence,
        })
        .await
        .unwrap();
    assert_eq!(cancelled.state.as_deref(), Some("cancelled"));
    assert!(engine_orders(&engine_client).await.is_empty());
    assert!(
        ledger
            .submit(&LedgerCommand::CancelOrder {
                order_id: intent_id
            })
            .await
            .unwrap()
            .is_ok()
    );
    let view = ledger.order(intent_id).await.unwrap().unwrap();
    assert_eq!(view.order.state, OrderState::Cancelled);

    // Batch placement reserves both intents in one ledger `SubmitBatch` entry;
    // the dispatcher binds them. Batch cancel records both cancels in one
    // ledger entry and the dispatcher performs the engine cancels.
    let batch = app
        .place_batch(PlaceBatchTicket {
            orders: vec![ticket("batch-a"), ticket("batch-b")],
        })
        .await
        .unwrap();
    assert_eq!(2, batch.results.len());
    let mut batch_sequences = Vec::with_capacity(batch.results.len());
    for item in &batch.results {
        assert!(item.result.error.is_none(), "{:?}", item.result.error);
        assert_eq!(item.result.state.as_deref(), Some("open"));
        batch_sequences.push(item.result.sequence.expect("dispatcher-bound sequence"));
    }
    assert_eq!(2, engine_orders(&engine_client).await.len());

    let cancels = app
        .cancel_batch(BatchCancelTicket {
            orders: batch_sequences
                .iter()
                .map(|sequence| CancelTicket {
                    user_id: 7,
                    target: "btcusdt".to_string(),
                    side: OrderSide::Buy,
                    price: Fixed::from_units(100),
                    sequence: *sequence,
                })
                .collect(),
        })
        .await
        .unwrap();
    assert_eq!(2, cancels.results.len());
    for item in &cancels.results {
        assert_eq!(item.result.state.as_deref(), Some("pending_cancel"));
    }
    for _ in 0..200 {
        if engine_orders(&engine_client).await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(engine_orders(&engine_client).await.is_empty());

    // TERM-001/#60a smoke: phase=trading must mean the ledger gate accepts a
    // minimum order, and a closed gate must surface as close_only/BREAK in
    // every phase surface instead of advertising trading.
    app.refresh_effective_phases_forced().await;
    assert_eq!(app.target_phases().targets[0].phase, "trading");
    assert_eq!(app.backends().spot.expect("spot target").phase, "trading");
    let open_info = serde_json::to_value(
        crate::exchange_api::exchange_info_inner(&app)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(open_info["symbols"][0]["status"], "TRADING");
    assert_eq!(open_info["symbols"][0]["phase"], "trading");
    assert_eq!(open_info["symbols"][0]["isSpotTradingAllowed"], true);

    assert!(
        ledger
            .submit(&LedgerCommand::SetTargetStatus {
                target: LEDGER_TARGET,
                close_only: true,
                reason: "phase-gate smoke close".to_string(),
            })
            .await
            .unwrap()
            .is_ok()
    );
    app.refresh_effective_phases_forced().await;
    assert_eq!(app.target_phases().targets[0].phase, "close_only");
    assert_eq!(
        app.backends().spot.expect("spot target").phase,
        "close_only"
    );
    let closed_info = serde_json::to_value(
        crate::exchange_api::exchange_info_inner(&app)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(closed_info["symbols"][0]["status"], "BREAK");
    assert_eq!(closed_info["symbols"][0]["phase"], "close_only");
    assert_eq!(closed_info["symbols"][0]["isSpotTradingAllowed"], false);
    let closed_state = app.state("btcusdt", 1, None, false).await.unwrap();
    assert_eq!(closed_state.backend.phase, "close_only");
    let closed_error = match app.place(ticket("closed-gate-order")).await {
        Err(error) => error,
        Ok(_) => panic!("a closed ledger gate must reject new orders"),
    };
    assert_eq!(closed_error.status, actix_web::http::StatusCode::CONFLICT);
    assert_eq!(closed_error.kind, "ledger_rejected");
    assert_eq!(closed_error.message, "target_closed");
    assert!(engine_orders(&engine_client).await.is_empty());

    assert!(
        ledger
            .submit(&LedgerCommand::SetTargetStatus {
                target: LEDGER_TARGET,
                close_only: false,
                reason: "phase-gate smoke open".to_string(),
            })
            .await
            .unwrap()
            .is_ok()
    );
    app.refresh_effective_phases_forced().await;
    assert_eq!(app.target_phases().targets[0].phase, "trading");
    let mut minimum = ticket("phase-minimum-order");
    minimum.volume = symbol.base_lot;
    minimum.price = Some(Fixed::from_units(100));
    let minimum = accepted(app.place(minimum).await.unwrap());
    let minimum_sequence = minimum.sequence.expect("minimum order bound");
    assert_eq!(minimum.state.as_deref(), Some("open"));
    let cancelled_minimum = app
        .cancel(CancelTicket {
            user_id: 7,
            target: "btcusdt".to_string(),
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            sequence: minimum_sequence,
        })
        .await
        .unwrap();
    assert!(
        cancelled_minimum.error.is_none(),
        "{:?}",
        cancelled_minimum.error
    );
    for _ in 0..200 {
        if engine_orders(&engine_client).await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(engine_orders(&engine_client).await.is_empty());

    let _ = shutdown_tx.send(());
    dispatcher_task.await.unwrap();

    // A per-request `wait_ms` forces the 202 handoff timeout branch: the
    // intent is durable, the dispatcher is stopped, and the BFF returns the
    // status URL instead of failing or writing the engine itself.
    let mut timeout_ticket = ticket("flow-202-timeout");
    timeout_ticket.wait_ms = Some(50);
    let started = std::time::Instant::now();
    let outcome = app.place(timeout_ticket).await.unwrap();
    let elapsed = started.elapsed();
    match outcome {
        PlaceOutcome::Pending(pending) => {
            assert_eq!(pending.state, "pending_submit");
            assert!(
                pending.status_url.contains("/demo/api/orders/"),
                "{}",
                pending.status_url
            );
            assert!(
                elapsed >= Duration::from_millis(50),
                "wait returned after {elapsed:?}"
            );
        }
        PlaceOutcome::Accepted(result) => panic!(
            "a 50 ms wait with no dispatcher must return 202, got state={:?} sequence={:?}",
            result.state, result.sequence
        ),
    }

    let _ = ingest_shutdown_tx.send(());
    ingestor_task.await.unwrap();
    engine.shutdown().await.unwrap();
    api.shutdown().await;
    raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(ledger_dir);
    let _ = std::fs::remove_dir_all(engine_dir);
}
