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
use matchengine_raft::store::MatchEngineRequest;
use openraft::async_runtime::WatchReceiver;

use crate::exchange_api::CancelParams;
use crate::exchange_api::CancelReplaceParams;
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
    let base = asset_id(&symbol.base_asset.code);
    assert!(
        ledger
            .submit(&LedgerCommand::Deposit {
                user: 7,
                asset: base,
                amount: Fixed::from_units(10),
                external_ref: 2,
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
        delivery_ledger_addr: None,
        delivery_ledger_shards: Vec::new(),
        delivery_contract: None,
        delivery_target: None,
        delivery_mark_addr: None,
        delivery_expiry_ts: None,
        delivery_last_trade_ts: None,
        delivery_settlement_ts: None,
        delivery_contract_type: None,
        delivery_display_alias: None,
        delivery_multiplier: None,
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
        options_multiplier: None,
        options_last_trade_ts: None,
        options_settlement_ts: None,
        options_cutoff_time: None,
        price_decimals: None,
        price_tick: None,
        quantity_decimals: None,
        quantity_step: None,
        quote_decimals: None,
        order_entry: Some(OrderEntryMode::Ledger),
        ledger_shards: Vec::new(),
        perp_ledger_shards: Vec::new(),
        market_hours: None,
    }];
    let app = DemoApp::new_with_config(
        targets.clone(),
        OrderEntryMode::Auto,
        Duration::from_secs(2),
    );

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
    let stream_ctx = app
        .backend_by_symbol("BTCUSDT")
        .unwrap()
        .stream_order(sequence)
        .await
        .expect("private stream resolves the ledger-bound spot order");
    assert_eq!(stream_ctx.user, 7);
    assert_eq!(stream_ctx.intent_id, Some(intent_id));
    assert_eq!(stream_ctx.client_order_id.as_deref(), Some("flow-1"));
    let (open_rows, version) = crate::exchange_api::open_orders_inner_for(
        &app,
        crate::exchange_api::OpenOrdersParams {
            symbol: Some("BTCUSDT".to_string()),
            user_id: Some(7),
        },
        false,
    )
    .await
    .unwrap();
    assert!(
        version.is_some(),
        "spot openOrders carries the engine cursor"
    );
    let open_row = open_rows
        .iter()
        .find(|row| row.order_id() == sequence)
        .expect("resting spot order is in user-scoped openOrders");
    assert_eq!(open_row.client_order_id(), "flow-1");
    assert_eq!(open_row.desk.as_ref().map(|desk| desk.parked), Some(false));
    assert!(
        open_row
            .desk
            .as_ref()
            .and_then(|desk| desk.economics.as_ref())
            .is_some(),
        "spot openOrders row carries its freeze estimate"
    );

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

            wait_ms: None,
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
            wait_ms: None,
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
    let exchange_intent_id = app
        .backend_by_symbol("BTCUSDT")
        .unwrap()
        .ledger_intent_id_for(7, "exchange-1")
        .unwrap();
    assert_eq!(
        ledger
            .order(exchange_intent_id)
            .await
            .unwrap()
            .unwrap()
            .client_order_id
            .as_deref(),
        Some("exchange-1")
    );

    // A second BFF instance (fresh process state) resolves and echoes the
    // durable clientOrderId from the ledger.
    let replica = DemoApp::new_with_config(
        targets.clone(),
        OrderEntryMode::Auto,
        Duration::from_secs(2),
    );
    let replica_order = crate::exchange_api::query_order_inner(
        &replica,
        QueryOrderParams {
            symbol: "BTCUSDT".to_string(),
            order_id: Some(exchange_order.order_id()),
            orig_client_order_id: None,
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    assert_eq!("exchange-1", replica_order.client_order_id());
    let engine_before_retry = engine_orders(&engine_client).await.len();
    let retried_on_replica = crate::exchange_api::place_inner(
        &replica,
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
            wait_ms: None,
            good_till_date: None,
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    assert_eq!(exchange_order.order_id(), retried_on_replica.order_id());
    assert_eq!("exchange-1", retried_on_replica.client_order_id());
    assert_eq!(
        engine_before_retry,
        engine_orders(&engine_client).await.len(),
        "retry after BFF restart must not place a duplicate engine order"
    );

    // Conflicting parameters with the same clientOrderId return 409.
    let conflict = match crate::exchange_api::place_inner(
        &app,
        PlaceParams {
            symbol: "BTCUSDT".to_string(),
            side: "BUY".to_string(),
            order_type: "LIMIT".to_string(),
            time_in_force: Some("GTC".to_string()),
            quantity: Some("1".to_string()),
            quote_order_qty: None,
            price: Some("98".to_string()),
            stop_price: None,
            reduce_only: None,
            iceberg_qty: None,
            new_client_order_id: Some("exchange-1".to_string()),
            new_order_resp_type: None,
            wait_ms: None,
            good_till_date: None,
            user_id: Some(7),
        },
    )
    .await
    {
        Ok(_) => panic!("conflicting client order id must be rejected"),
        Err(error) => error,
    };
    assert_eq!(409, conflict.status.as_u16());
    assert_eq!(-2010, conflict.code);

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

    // A different BFF instance (fresh process state) cancels by the durable
    // client order id; the original instance then projects the terminal state.
    let cancelled_exchange = crate::exchange_api::cancel_inner(
        &replica,
        CancelParams {
            symbol: "BTCUSDT".to_string(),
            order_id: None,
            orig_client_order_id: Some("exchange-1".to_string()),
            new_client_order_id: Some("cancel-1".to_string()),
            wait_ms: None,
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    assert_eq!("CANCELED", cancelled_exchange.status());
    assert_eq!("cancel-1", cancelled_exchange.client_order_id());
    let terminal_on_origin = crate::exchange_api::query_order_inner(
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
    assert_eq!("CANCELED", terminal_on_origin.status());
    assert_eq!("exchange-1", terminal_on_origin.client_order_id());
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

            wait_ms: None,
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

                    wait_ms: None,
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
    // #63g canonical symbol/feed/precision metadata across exchangeInfo,
    // backends and state.
    assert_eq!("BTCUSDT", open_info["symbols"][0]["symbol"]);
    assert_eq!("btcusdt", open_info["symbols"][0]["targetId"]);
    assert_eq!("btcusdt", open_info["symbols"][0]["marketDataSymbol"]);
    assert_eq!("TRADING", open_info["symbols"][0]["tradingStatus"]);
    assert!(open_info["symbols"][0]["expiryDate"].is_null());
    assert!(open_info["symbols"][0]["lastTradeTs"].is_null());
    assert!(open_info["symbols"][0]["settlementTs"].is_null());
    assert!(open_info["symbols"][0]["cutoffTime"].is_null());
    assert_eq!("0.0001", open_info["symbols"][0]["stepSize"]);
    assert_eq!("0.01", open_info["symbols"][0]["priceTick"]);
    assert_eq!(2, open_info["symbols"][0]["priceDecimals"]);
    assert_eq!("0.0001", open_info["symbols"][0]["quantityStep"]);
    assert_eq!(4, open_info["symbols"][0]["quantityDecimals"]);
    assert_eq!(4, open_info["symbols"][0]["quoteDecimals"]);
    let resolved = app.backends_resolved().await;
    let spot_info = resolved.spot.expect("spot backend");
    assert_eq!("BTCUSDT", spot_info.symbol);
    assert_eq!("btcusdt", spot_info.target_id);
    assert_eq!("btcusdt", spot_info.canonical_market_data_symbol);
    assert_eq!("0.01", spot_info.canonical_price_tick.as_deref().unwrap());
    assert_eq!(Some(2), spot_info.canonical_price_decimals);
    assert_eq!(
        "0.0001",
        spot_info.canonical_quantity_step.as_deref().unwrap()
    );
    assert_eq!(Some(4), spot_info.canonical_quantity_decimals);
    assert_eq!(Some(4), spot_info.canonical_quote_decimals);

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
    assert_eq!(closed_info["symbols"][0]["tradingStatus"], "CLOSE_ONLY");
    assert_eq!(closed_info["symbols"][0]["isSpotTradingAllowed"], false);
    let closed_state = app.state("btcusdt", 1, None, false).await.unwrap();
    assert_eq!(closed_state.backend.phase, "close_only");
    assert_eq!(closed_state.target_id, "btcusdt");
    assert_eq!(closed_state.backend.symbol, "BTCUSDT");
    assert_eq!(closed_state.backend.target_id, "btcusdt");
    assert_eq!(closed_state.backend.trading_status, "CLOSE_ONLY");
    assert_eq!(
        closed_state.backend.canonical_step_size.as_deref(),
        Some("0.0001")
    );
    assert_eq!(closed_state.backend.canonical_market_data_symbol, "btcusdt");
    assert_eq!(
        closed_state.backend.canonical_price_tick.as_deref(),
        Some("0.01")
    );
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

            wait_ms: None,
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

    // Use distinct owners and placements so the maker cannot accidentally
    // report its own (earlier) submission time as the trade time.
    assert!(
        ledger
            .submit(&LedgerCommand::Deposit {
                user: 8,
                asset: base,
                amount: Fixed::from_units(1),
                external_ref: 8888,
            })
            .await
            .unwrap()
            .is_ok()
    );
    let maker = accepted(app.place(ticket("clock-maker")).await.unwrap())
        .sequence
        .unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    let mut sell_ticket = ticket("clock-taker");
    sell_ticket.user_id = 8;
    sell_ticket.side = OrderSide::Sell;
    let taker = accepted(app.place(sell_ticket).await.unwrap())
        .sequence
        .unwrap();
    let backend = app.backend_by_symbol("BTCUSDT").unwrap();
    let time = backend
        .exchange_summary_by_sequence(taker)
        .await
        .unwrap()
        .unwrap()
        .engine_order
        .timestamp;
    assert!(
        time > backend
            .exchange_summary_by_sequence(maker)
            .await
            .unwrap()
            .unwrap()
            .engine_order
            .timestamp
    );
    let mut ids = Vec::new();
    for (owner, sequence) in [(7, maker), (8, taker)] {
        let params = crate::exchange_api::TradeHistoryParams {
            symbol: "BTCUSDT".into(),
            user_id: Some(owner),
            start_time: Some(time),
            end_time: Some(time),
            order_id: None,
            from_id: None,
            limit: None,
            cursor: None,
            before: None,
        };
        let (rows, _) = crate::exchange_api::trades_history_inner(&app, params, false)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["time"], time);
        assert_eq!(rows[0]["orderId"], sequence);
        ids.push(rows[0]["tradeId"].clone());
    }
    assert_eq!(ids[0], ids[1]);

    // #63b: FULL fills returns the exact engine fill and a terminal status.
    let sell = crate::exchange_api::place_inner(
        &app,
        PlaceParams {
            symbol: "BTCUSDT".to_string(),
            side: "SELL".to_string(),
            order_type: "LIMIT".to_string(),
            time_in_force: Some("GTC".to_string()),
            quantity: Some("1".to_string()),
            quote_order_qty: None,
            price: Some("100".to_string()),
            stop_price: None,
            reduce_only: None,
            iceberg_qty: None,
            new_client_order_id: Some("full-sell".to_string()),
            new_order_resp_type: Some("RESULT".to_string()),
            wait_ms: Some(2_000),
            good_till_date: None,
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    assert_eq!("NEW", sell.status());
    let buy_full = crate::exchange_api::place_inner(
        &app,
        PlaceParams {
            symbol: "BTCUSDT".to_string(),
            side: "BUY".to_string(),
            order_type: "LIMIT".to_string(),
            time_in_force: Some("GTC".to_string()),
            quantity: Some("1".to_string()),
            quote_order_qty: None,
            price: Some("101".to_string()),
            stop_price: None,
            reduce_only: None,
            iceberg_qty: None,
            new_client_order_id: Some("full-buy".to_string()),
            new_order_resp_type: Some("FULL".to_string()),
            wait_ms: Some(2_000),
            good_till_date: None,
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    assert_eq!("FILLED", buy_full.status());
    let buy_json = serde_json::to_value(&buy_full).unwrap();
    let fills = buy_json["fills"].as_array().expect("FULL fills array");
    assert_eq!(1, fills.len(), "{buy_json}");
    assert!(fills[0]["tradeId"].as_u64().is_some(), "{buy_json}");
    assert_eq!(
        serde_json::to_value(Fixed::from_units(1)).unwrap(),
        fills[0]["qty"]
    );
    assert_eq!(
        serde_json::to_value(Fixed::from_units(100)).unwrap(),
        fills[0]["price"]
    );

    // #63k: wait for the ingestor to apply both fills to the ledger, then
    // verify spot order/fill history exposes real durable orders/fills with
    // timestamps, client ids, fees and orderId/fromId/time/cursor filters.
    let history_backend = app.backend_by_symbol("BTCUSDT").unwrap();
    for _ in 0..200 {
        let buy = history_backend
            .exchange_summary_by_client_id(7, "full-buy")
            .await
            .unwrap();
        let sell = history_backend
            .exchange_summary_by_client_id(7, "full-sell")
            .await
            .unwrap();
        if buy.is_some_and(|view| view.status == "FILLED")
            && sell.is_some_and(|view| view.status == "FILLED")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let history_params = || crate::exchange_api::HistoryOrdersParams {
        symbol: "BTCUSDT".to_string(),
        order_id: None,
        from_id: None,
        start_time: None,
        end_time: None,
        limit: Some(100),
        cursor: None,
        before: None,
        user_id: Some(7),
    };
    let (all_orders, _) = crate::exchange_api::all_orders_inner(&app, history_params(), false)
        .await
        .unwrap();
    let all_json: Vec<serde_json::Value> = all_orders
        .iter()
        .map(|order| serde_json::to_value(order).unwrap())
        .collect();
    let found_sell = all_json
        .iter()
        .any(|order| order["clientOrderId"] == "full-sell" && order["status"] == "FILLED");
    let found_buy = all_json.iter().any(|order| {
        order["clientOrderId"] == "full-buy"
            && order["status"] == "FILLED"
            && order["time"].as_u64().unwrap_or(0) > 0
    });
    assert!(found_sell, "sell order absent: {all_json:?}");
    assert!(found_buy, "buy order absent: {all_json:?}");
    let buy_history = all_json
        .iter()
        .find(|order| order["clientOrderId"] == "full-buy")
        .unwrap();
    assert_eq!(buy_history["price"], "101");
    assert_eq!(buy_history["cummulativeQuoteQty"], "100");
    assert_eq!(
        buy_history["cummulativeQuoteQty"],
        buy_json["cummulativeQuoteQty"]
    );
    let queried = crate::exchange_api::query_order_inner(
        &app,
        QueryOrderParams {
            symbol: "BTCUSDT".into(),
            order_id: Some(buy_full.order_id()),
            orig_client_order_id: None,
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::to_value(queried).unwrap()["cummulativeQuoteQty"],
        "100"
    );
    let mut exact_params = history_params();
    exact_params.order_id = Some(buy_full.order_id());
    exact_params.limit = Some(1);
    let (exact, _) = crate::exchange_api::all_orders_inner(&app, exact_params, false)
        .await
        .unwrap();
    assert_eq!(1, exact.len());
    assert_eq!("full-buy", exact[0].client_order_id());
    // The floor is inclusive and shares the ledger sequence domain with
    // the exclusive cursor. The matching engine has its own counter.
    let summary = history_backend
        .exchange_summary_by_client_id(7, "full-buy")
        .await
        .unwrap()
        .unwrap();
    assert_ne!(Some(summary.created_seq), summary.engine_sequence);
    for order_id in [None, Some(buy_full.order_id())] {
        for (floor, expected) in [
            (summary.created_seq, true),
            (summary.created_seq + 1, false),
        ] {
            let mut params = history_params();
            params.order_id = order_id;
            params.from_id = Some(floor);
            let (rows, _) = crate::exchange_api::all_orders_inner(&app, params, false)
                .await
                .unwrap();
            assert_eq!(
                rows.iter().any(|row| row.client_order_id() == "full-buy"),
                expected
            );
        }
    }
    let mut window = history_params();
    window.from_id = Some(summary.created_seq);
    window.cursor = Some(summary.created_seq);
    let (empty, _) = crate::exchange_api::all_orders_inner(&app, window, false)
        .await
        .unwrap();
    assert!(empty.is_empty());
    let mut page_params = history_params();
    page_params.limit = Some(1);
    let (page, next_cursor) = crate::exchange_api::all_orders_inner(&app, page_params, false)
        .await
        .unwrap();
    assert_eq!(1, page.len());
    assert!(next_cursor.is_some(), "cursor expected when paging orders");
    let mut older_params = history_params();
    older_params.cursor = next_cursor;
    older_params.limit = Some(1);
    let (older, _) = crate::exchange_api::all_orders_inner(&app, older_params, false)
        .await
        .unwrap();
    assert_eq!(1, older.len());
    assert_ne!(page[0].client_order_id(), older[0].client_order_id());

    let trade_params = || crate::exchange_api::TradeHistoryParams {
        symbol: "BTCUSDT".to_string(),
        order_id: None,
        from_id: None,
        start_time: None,
        end_time: None,
        limit: Some(100),
        cursor: None,
        before: None,
        user_id: Some(7),
    };
    let (trades, _) = crate::exchange_api::trades_history_inner(&app, trade_params(), false)
        .await
        .unwrap();
    let buy_order_time = all_json
        .iter()
        .find(|order| order["clientOrderId"] == "full-buy")
        .and_then(|order| order["time"].as_u64())
        .expect("buy order timestamp");
    let buy_trade = trades
        .iter()
        .find(|row| row["clientOrderId"] == "full-buy")
        .expect("taker buy fill in myTrades");
    assert_eq!(buy_order_time, buy_trade["time"].as_u64().unwrap());
    assert!(!buy_trade["isMaker"].as_bool().unwrap());
    assert!(buy_trade["isBuyer"].as_bool().unwrap());
    assert_eq!("100", buy_trade["price"]);
    assert_eq!("1", buy_trade["qty"]);
    assert!(buy_trade["id"].as_u64().unwrap() > 0);
    assert!(buy_trade["time"].as_u64().unwrap() > 0);
    assert!(buy_trade["intentId"].as_str().is_some());
    assert!(
        !buy_trade["commissionAsset"]
            .as_str()
            .unwrap_or_default()
            .is_empty(),
        "{buy_trade}"
    );
    let sell_trade = trades
        .iter()
        .find(|row| row["clientOrderId"] == "full-sell")
        .expect("maker sell fill in myTrades");
    assert_eq!(buy_order_time, sell_trade["time"].as_u64().unwrap());
    assert!(sell_trade["isMaker"].as_bool().unwrap());
    assert!(!sell_trade["isBuyer"].as_bool().unwrap());
    assert_eq!(buy_trade["id"], sell_trade["id"]);
    for limit in [1, 2] {
        let mut walked = Vec::new();
        let mut cursor = None;
        loop {
            let mut params = trade_params();
            params.limit = Some(limit);
            params.cursor = cursor;
            let (page, next) = crate::exchange_api::trades_history_inner(&app, params, false)
                .await
                .unwrap();
            assert!(page.len() <= limit);
            walked.extend(page);
            if next.is_none() {
                break;
            }
            assert!(walked.len() < trades.len());
            cursor = next;
        }
        assert_eq!(walked, trades);
    }
    let mut legacy = trade_params();
    legacy.before = Some(buy_trade["id"].to_string());
    let (older, _) = crate::exchange_api::trades_history_inner(&app, legacy, false)
        .await
        .unwrap();
    assert!(older.iter().all(|row| row["id"] != buy_trade["id"]));
    let mut by_order = trade_params();
    by_order.order_id = Some(buy_full.order_id());
    let (filtered, _) = crate::exchange_api::trades_history_inner(&app, by_order, false)
        .await
        .unwrap();
    assert_eq!(1, filtered.len());
    assert_eq!("full-buy", filtered[0]["clientOrderId"]);
    let mut from_id = trade_params();
    from_id.from_id = Some(buy_trade["id"].as_u64().unwrap());
    let (filtered, _) = crate::exchange_api::trades_history_inner(&app, from_id, false)
        .await
        .unwrap();
    assert!(filtered.iter().any(|row| row["id"] == buy_trade["id"]));
    let mut future = trade_params();
    future.start_time = Some(crate::options_flow::now_ms() + 86_400_000);
    let (filtered, _) = crate::exchange_api::trades_history_inner(&app, future, false)
        .await
        .unwrap();
    assert!(filtered.is_empty());

    // #64n: concurrent intents can commit in a different order than their
    // intake timestamps. Trade history must sort by time (then trade id and
    // order sequence) and page with the time cursor rather than trade-id order.
    for (user, external_ref, asset, amount) in [
        (9u64, 9001u128, quote, Fixed::from_units(1_000)),
        (9u64, 9002u128, base, Fixed::from_units(10)),
    ] {
        assert!(
            ledger
                .submit(&LedgerCommand::Deposit {
                    user,
                    asset,
                    amount,
                    external_ref,
                })
                .await
                .unwrap()
                .is_ok()
        );
    }
    for (order_id, side, price, timestamp, client_order_id, hold_asset, hold_amount) in [
        (
            9_000_001u128,
            OrderSide::Sell,
            100i128,
            10_000u64,
            "mixed-old-time-maker",
            base,
            Fixed::from_units(1),
        ),
        (
            9_000_002u128,
            OrderSide::Buy,
            100i128,
            30_000u64,
            "mixed-old-time-taker",
            quote,
            Fixed::from_units(100),
        ),
        (
            9_000_003u128,
            OrderSide::Sell,
            101i128,
            50_000u64,
            "mixed-newer-id-maker",
            base,
            Fixed::from_units(1),
        ),
        (
            9_000_004u128,
            OrderSide::Buy,
            101i128,
            20_000u64,
            "mixed-newer-id-taker",
            quote,
            Fixed::from_units(101),
        ),
    ] {
        let ledger_side = match side {
            OrderSide::Buy => matchengine_ledger::types::OrderSide::Buy,
            OrderSide::Sell => matchengine_ledger::types::OrderSide::Sell,
        };
        let mut order = Order::new(side, Fixed::from_units(price), Fixed::from_units(1), 0);
        order.owner_id = Some(9);
        order.symbol_id = 1;
        order.timestamp = timestamp;
        assert!(
            ledger
                .submit(&LedgerCommand::PlaceIntentWithClientOrderId {
                    order_id,
                    client_key: order_id,
                    user: 9,
                    target: LEDGER_TARGET,
                    side: ledger_side,
                    base_asset: base,
                    quote_asset: quote,
                    price: Fixed::from_units(price),
                    volume: Fixed::from_units(1),
                    hold_id: order_id,
                    hold_asset,
                    hold_amount,
                    client_order_id: client_order_id.to_string(),
                    engine_order: order,
                })
                .await
                .unwrap()
                .is_ok()
        );
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let mut filled = true;
        for order_id in [9_000_001u128, 9_000_002, 9_000_003, 9_000_004] {
            if !ledger
                .order_shared(order_id)
                .await
                .unwrap()
                .is_some_and(|view| view.order.state == OrderState::Filled)
            {
                filled = false;
                break;
            }
        }
        if filled {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "direct mixed-timestamp ledger orders did not fill"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut mixed_params = trade_params();
    mixed_params.user_id = Some(9);
    let (mixed, _) = crate::exchange_api::trades_history_inner(&app, mixed_params, false)
        .await
        .unwrap();
    let mixed_ids: Vec<_> = mixed
        .iter()
        .map(|row| row["clientOrderId"].as_str().unwrap())
        .collect();
    assert_eq!(mixed.len(), 4, "{mixed:?}");
    assert!(
        mixed_ids[..2]
            .iter()
            .all(|id| id.starts_with("mixed-old-time")),
        "{mixed_ids:?}"
    );
    assert!(
        mixed_ids[2..]
            .iter()
            .all(|id| id.starts_with("mixed-newer-id")),
        "{mixed_ids:?}"
    );
    assert_eq!(mixed[0]["time"], 30_000);
    assert_eq!(mixed[2]["time"], 20_000);
    assert!(
        mixed[0]["tradeId"].as_u64().unwrap() < mixed[2]["tradeId"].as_u64().unwrap(),
        "the newer-time trade must have the earlier trade id: {mixed:?}"
    );
    let mut first_params = trade_params();
    first_params.user_id = Some(9);
    first_params.limit = Some(2);
    let (first_page, cursor) = crate::exchange_api::trades_history_inner(&app, first_params, false)
        .await
        .unwrap();
    assert_eq!(first_page.len(), 2);
    let cursor = cursor.expect("time cursor for a second page");
    assert!(cursor.starts_with("30000:"), "unexpected cursor {cursor}");
    let mut second_params = trade_params();
    second_params.user_id = Some(9);
    second_params.limit = Some(2);
    second_params.cursor = Some(cursor);
    let (second_page, next) = crate::exchange_api::trades_history_inner(&app, second_params, false)
        .await
        .unwrap();
    assert_eq!(second_page.len(), 2);
    assert!(next.is_none());
    assert_eq!(second_page[0]["time"], 20_000);

    // Repricing the remaining unit changes the live sequence, but the
    // original maker execution must stay queryable by its original ID.
    let mut maker = ticket("repriced-maker");
    maker.price = Some(Fixed::from_units(90));
    maker.volume = Fixed::from_units(2);
    let prior = accepted(app.place(maker).await.unwrap()).sequence.unwrap();
    let mut taker = ticket("reprice-counterparty");
    taker.side = OrderSide::Sell;
    taker.price = Some(Fixed::from_units(90));
    accepted(app.place(taker).await.unwrap());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while history_backend
        .exchange_summary_by_sequence(prior)
        .await
        .unwrap()
        .unwrap()
        .filled_volume
        == Fixed::ZERO
    {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let maker_trades = || async {
        let mut params = trade_params();
        params.order_id = Some(prior);
        crate::exchange_api::trades_history_inner(&app, params, false)
            .await
            .unwrap()
            .0
    };
    let before = maker_trades().await;
    assert_eq!(before.len(), 1);
    assert_eq!(before[0]["clientOrderId"], "repriced-maker");
    let changed = app
        .amend(AmendTicket {
            user_id: 7,
            target: "btcusdt".to_string(),
            side: OrderSide::Buy,
            price: Fixed::from_units(90),
            sequence: prior,
            new_price: Some(Fixed::from_units(89)),
            new_volume: None,
            wait_ms: Some(2_000),
        })
        .await
        .unwrap()
        .sequence
        .unwrap();
    assert_ne!(prior, changed);
    assert_eq!(maker_trades().await, before);
    app.cancel(CancelTicket {
        user_id: 7,
        target: "btcusdt".to_string(),
        side: OrderSide::Buy,
        price: Fixed::from_units(89),
        sequence: changed,
        wait_ms: Some(2_000),
    })
    .await
    .unwrap();

    // #63b: cancelReplace cancels the old order and places the replacement;
    // STOP_ON_FAILURE refuses to place when the cancel fails.
    let replace_source = crate::exchange_api::place_inner(
        &app,
        PlaceParams {
            symbol: "BTCUSDT".to_string(),
            side: "BUY".to_string(),
            order_type: "LIMIT".to_string(),
            time_in_force: Some("GTC".to_string()),
            quantity: Some("1".to_string()),
            quote_order_qty: None,
            price: Some("96".to_string()),
            stop_price: None,
            reduce_only: None,
            iceberg_qty: None,
            new_client_order_id: Some("replace-old".to_string()),
            new_order_resp_type: Some("RESULT".to_string()),
            wait_ms: Some(2_000),
            good_till_date: None,
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    let replaced = crate::exchange_api::cancel_replace_inner(
        &app,
        CancelReplaceParams {
            symbol: "BTCUSDT".to_string(),
            side: "BUY".to_string(),
            order_type: "LIMIT".to_string(),
            time_in_force: Some("GTC".to_string()),
            quantity: Some("1".to_string()),
            quote_order_qty: None,
            price: Some("95".to_string()),
            new_client_order_id: Some("replace-new".to_string()),
            new_order_resp_type: Some("RESULT".to_string()),
            cancel_replace_mode: Some("STOP_ON_FAILURE".to_string()),
            cancel_order_id: Some(replace_source.order_id()),
            orig_client_order_id: None,
            cancel_new_client_order_id: Some("replace-cancel".to_string()),
            wait_ms: Some(2_000),
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    assert_eq!("replace-new", replaced.client_order_id());
    assert_eq!("NEW", replaced.status());
    assert_ne!(replace_source.order_id(), replaced.order_id());
    let after_replace = engine_orders(&engine_client).await;
    assert!(
        after_replace
            .iter()
            .any(|order| order.price == Fixed::from_units(95))
    );
    assert!(
        !after_replace
            .iter()
            .any(|order| order.price == Fixed::from_units(96))
    );

    let before_failed_replace = after_replace.len();
    let failed_replace = crate::exchange_api::cancel_replace_inner(
        &app,
        CancelReplaceParams {
            symbol: "BTCUSDT".to_string(),
            side: "BUY".to_string(),
            order_type: "LIMIT".to_string(),
            time_in_force: Some("GTC".to_string()),
            quantity: Some("1".to_string()),
            quote_order_qty: None,
            price: Some("94".to_string()),
            new_client_order_id: Some("replace-should-not-exist".to_string()),
            new_order_resp_type: Some("RESULT".to_string()),
            cancel_replace_mode: Some("STOP_ON_FAILURE".to_string()),
            cancel_order_id: Some(u64::MAX),
            orig_client_order_id: None,
            cancel_new_client_order_id: None,
            wait_ms: Some(100),
            user_id: Some(7),
        },
    )
    .await;
    assert!(
        failed_replace.is_err(),
        "cancelReplace must stop on failure"
    );
    assert_eq!(
        before_failed_replace,
        engine_orders(&engine_client).await.len()
    );

    // Cancel-replace also resolves the resting order by origClientOrderId and
    // carries the persisted client id through the replacement.
    let replaced_by_client = crate::exchange_api::cancel_replace_inner(
        &app,
        CancelReplaceParams {
            symbol: "BTCUSDT".to_string(),
            side: "BUY".to_string(),
            order_type: "LIMIT".to_string(),
            time_in_force: Some("GTC".to_string()),
            quantity: Some("1".to_string()),
            quote_order_qty: None,
            price: Some("94".to_string()),
            new_client_order_id: Some("replace-by-orig".to_string()),
            new_order_resp_type: Some("RESULT".to_string()),
            cancel_replace_mode: Some("STOP_ON_FAILURE".to_string()),
            cancel_order_id: None,
            orig_client_order_id: Some("replace-new".to_string()),
            cancel_new_client_order_id: None,
            wait_ms: Some(2_000),
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    assert_eq!("replace-by-orig", replaced_by_client.client_order_id());
    assert_eq!("NEW", replaced_by_client.status());
    let after_by_orig = engine_orders(&engine_client).await;
    assert!(
        after_by_orig
            .iter()
            .any(|order| order.price == Fixed::from_units(94))
    );
    assert!(
        !after_by_orig
            .iter()
            .any(|order| order.price == Fixed::from_units(95))
    );

    // Spot mass-cancel is scoped to the requested symbol and side: cancel all
    // BUY orders leaves a SELL order on the same symbol untouched, and missing
    // or unknown symbols fail before touching the engine.
    let mut scope_buy = ticket("scope-cancel-buy");
    scope_buy.price = Some(Fixed::from_units(92));
    let scope_buy = accepted(app.place(scope_buy).await.unwrap());
    let scope_buy_sequence = scope_buy.sequence.expect("scope buy sequence");
    let scope_sell = crate::exchange_api::place_inner(
        &app,
        PlaceParams {
            symbol: "BTCUSDT".to_string(),
            side: "SELL".to_string(),
            order_type: "LIMIT".to_string(),
            time_in_force: Some("GTC".to_string()),
            quantity: Some("1".to_string()),
            quote_order_qty: None,
            price: Some("110".to_string()),
            stop_price: None,
            reduce_only: None,
            iceberg_qty: None,
            new_client_order_id: Some("scope-cancel-sell".to_string()),
            new_order_resp_type: Some("RESULT".to_string()),
            wait_ms: Some(2_000),
            good_till_date: None,
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    let scope_sell_sequence = scope_sell.order_id();
    let scope_report = crate::exchange_api::cancel_open_orders_inner(
        &app,
        crate::exchange_api::CancelAllOrdersParams {
            symbol: Some("BTCUSDT".to_string()),
            user_id: Some(7),
            side: Some("BUY".to_string()),
        },
    )
    .await
    .unwrap();
    assert!(
        scope_report["cancelled"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["orderId"].as_u64() == Some(scope_buy_sequence)),
        "scope_buy={scope_buy_sequence} report={scope_report}"
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let orders = engine_orders(&engine_client).await;
        if !orders
            .iter()
            .any(|order| order.sequence == scope_buy_sequence)
        {
            assert!(
                orders
                    .iter()
                    .any(|order| order.sequence == scope_sell_sequence),
                "SELL order was cancelled by a BUY-side mass cancel"
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "scoped mass cancel did not reach the engine"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        -1102,
        crate::exchange_api::cancel_open_orders_inner(
            &app,
            crate::exchange_api::CancelAllOrdersParams {
                symbol: None,
                user_id: Some(7),
                side: None,
            }
        )
        .await
        .unwrap_err()
        .code
    );
    assert_eq!(
        -1121,
        crate::exchange_api::cancel_open_orders_inner(
            &app,
            crate::exchange_api::CancelAllOrdersParams {
                symbol: Some("NOPE".to_string()),
                user_id: Some(7),
                side: None,
            }
        )
        .await
        .unwrap_err()
        .code
    );
    let scope_sell_canceled = crate::exchange_api::cancel_inner(
        &app,
        CancelParams {
            symbol: "BTCUSDT".to_string(),
            order_id: Some(scope_sell_sequence),
            orig_client_order_id: None,
            new_client_order_id: None,
            wait_ms: Some(2_000),
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    assert_eq!("CANCELED", scope_sell_canceled.status());

    // Keep one resting order to exercise a timed-out cancel after the
    // dispatcher stops: unresolved after the wait is PENDING_CANCEL, never
    // CANCELED/REJECTED.
    let pending_cancel_order = crate::exchange_api::place_inner(
        &app,
        PlaceParams {
            symbol: "BTCUSDT".to_string(),
            side: "BUY".to_string(),
            order_type: "LIMIT".to_string(),
            time_in_force: Some("GTC".to_string()),
            quantity: Some("1".to_string()),
            quote_order_qty: None,
            price: Some("93".to_string()),
            stop_price: None,
            reduce_only: None,
            iceberg_qty: None,
            new_client_order_id: Some("cancel-timeout-order".to_string()),
            new_order_resp_type: Some("RESULT".to_string()),
            wait_ms: Some(2_000),
            good_till_date: None,
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    assert_eq!("NEW", pending_cancel_order.status());

    let _ = shutdown_tx.send(());
    dispatcher_task.await.unwrap();

    // #63b regression: a timeout is never reported as REJECTED. With the
    // dispatcher stopped, place and cancel return explicit pending states.
    let timeout_place = crate::exchange_api::place_inner(
        &app,
        PlaceParams {
            symbol: "BTCUSDT".to_string(),
            side: "BUY".to_string(),
            order_type: "LIMIT".to_string(),
            time_in_force: Some("GTC".to_string()),
            quantity: Some("1".to_string()),
            quote_order_qty: None,
            price: Some("92".to_string()),
            stop_price: None,
            reduce_only: None,
            iceberg_qty: None,
            new_client_order_id: Some("flow-202-http".to_string()),
            new_order_resp_type: Some("FULL".to_string()),
            wait_ms: Some(50),
            good_till_date: None,
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    assert!(timeout_place.pending());
    assert_eq!("PENDING_NEW", timeout_place.status());
    let timeout_json = serde_json::to_value(&timeout_place).unwrap();
    assert_eq!("PENDING_NEW", timeout_json["status"]);
    assert!(timeout_json["fills"].is_array());

    let started = std::time::Instant::now();
    let timeout_cancel = crate::exchange_api::cancel_inner(
        &app,
        CancelParams {
            symbol: "BTCUSDT".to_string(),
            order_id: Some(pending_cancel_order.order_id()),
            orig_client_order_id: None,
            new_client_order_id: Some("cancel-timeout-ack".to_string()),
            wait_ms: Some(50),
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    assert!(started.elapsed() >= Duration::from_millis(50));
    assert_eq!("PENDING_CANCEL", timeout_cancel.status());
    let ledger_view = app
        .backend_by_symbol("BTCUSDT")
        .unwrap()
        .ledger_view_by_sequence(pending_cancel_order.order_id())
        .await
        .unwrap()
        .unwrap();
    assert!(ledger_view.order.cancel_pending);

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
                pending.status_url.contains("/api/v1/orders/"),
                "{}",
                pending.status_url
            );
            assert!(
                elapsed >= Duration::from_millis(50),
                "wait returned after {elapsed:?}"
            );
            // Another BFF instance reports the durable pending intent while
            // the dispatcher is stopped.
            let pending_intent: u128 = pending.intent_id.parse().unwrap();
            let replica_status = replica
                .order_status("btcusdt", pending_intent)
                .await
                .unwrap();
            assert_eq!("pending_submit", replica_status.state);
            assert_eq!("PENDING_NEW", replica_status.status);
            assert_eq!(
                Some("flow-202-timeout"),
                replica_status.client_order_id.as_deref()
            );
        }
        PlaceOutcome::Accepted(result) => panic!(
            "a 50 ms wait with no dispatcher must return 202, got state={:?} sequence={:?}",
            result.state, result.sequence
        ),
    }

    // Restart the dispatcher: the timed-out PENDING_CANCEL is no longer
    // stranded; it reaches the engine and the terminal ledger event.
    let recovery_client = LedgerClient::connect(api.addr).await.unwrap();
    let mut recovery_dispatcher = Dispatcher::new(
        recovery_client,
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
    let (recovery_shutdown_tx, recovery_shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let recovery_task = tokio::spawn(async move {
        recovery_dispatcher
            .run_until(async {
                let _ = recovery_shutdown_rx.await;
            })
            .await;
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let view = app
            .backend_by_symbol("BTCUSDT")
            .unwrap()
            .ledger_view_by_sequence(pending_cancel_order.order_id())
            .await
            .unwrap();
        let terminal = view.as_ref().is_some_and(|view| {
            matches!(
                view.order.state,
                matchengine_ledger::types::OrderState::Cancelled
            )
        });
        if terminal
            && !engine_orders(&engine_client)
                .await
                .iter()
                .any(|order| order.sequence == pending_cancel_order.order_id())
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "PENDING_CANCEL never reached terminal state after dispatcher recovery: {view:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let _ = recovery_shutdown_tx.send(());
    recovery_task.await.unwrap();

    // #60f: the spot wallet lists every known spot-ledger asset, including a
    // bridge collateral code advertised by another target (here USD from a
    // GBP/USD perpetual target). The extra asset is queried on the shared spot
    // ledger instead of being omitted by the pair-only balance view.
    let mut wallet_targets = targets.clone();
    let mut bridge_target = targets[0].clone();
    bridge_target.id = "gbpusd-perp".to_string();
    bridge_target.label = "GBP/USD Perp".to_string();
    bridge_target.product = Product::Perpetual;
    bridge_target.engine = "127.0.0.1:1".to_string();
    bridge_target.engine_id = 2;
    bridge_target.ledger_addr = None;
    bridge_target.ledger_target = None;
    wallet_targets.push(bridge_target);
    let wallet_app =
        DemoApp::new_with_config(wallet_targets, OrderEntryMode::Auto, Duration::from_secs(2));
    let wallet_assets = wallet_app.assets("btcusdt", 7).await.unwrap();
    assert!(
        wallet_assets
            .balances
            .iter()
            .any(|balance| balance.asset == "USD"),
        "spot wallet must include assets advertised by other targets: {:?}",
        wallet_assets.balances
    );
    assert!(
        wallet_assets
            .balances
            .iter()
            .any(|balance| balance.asset == "BTC")
    );
    assert!(
        wallet_assets
            .balances
            .iter()
            .any(|balance| balance.asset == "USDT")
    );

    // Private-stream bind race: an engine order whose ledger binding is not
    // visible yet must still resolve to its owner through a fresh book read
    // after the bounded wait, with no fabricated `clientOrderId: "0"`.
    let mut orphan = Order::new(
        OrderSide::Buy,
        Fixed::from_units(50),
        Fixed::from_units(1),
        0,
    );
    orphan.symbol_id = 1;
    orphan.owner_id = Some(7);
    let orphan_sequence = engine_client
        .write(&MatchEngineRequest::Place {
            order: orphan,
            client_order_id: None,
        })
        .await
        .unwrap()
        .unwrap()
        .data
        .sequence
        .expect("orphan engine order sequence");
    let orphan_backend = app.backend_by_symbol("BTCUSDT").unwrap();
    let started = tokio::time::Instant::now();
    let orphan_ctx = orphan_backend
        .stream_order(orphan_sequence)
        .await
        .expect("unbound engine order resolves through the fresh full-book fallback");
    assert_eq!(orphan_ctx.user, 7);
    assert_eq!(orphan_ctx.client_order_id, None);
    assert_eq!(orphan_ctx.client_key, 0);
    assert_eq!(orphan_ctx.intent_id, None);
    assert!(
        started.elapsed() >= Duration::from_millis(20),
        "the resolver must wait out the bind window before falling back: {:?}",
        started.elapsed()
    );
    // An unbound resting engine order must not appear as a normal `NEW` row
    // in openOrders or the private snapshot.
    let (open_orders, _) = crate::exchange_api::open_orders_inner_for(
        &app,
        crate::exchange_api::OpenOrdersParams {
            symbol: Some("BTCUSDT".to_string()),
            user_id: Some(7),
        },
        false,
    )
    .await
    .unwrap();
    assert!(
        open_orders
            .iter()
            .all(|row| row.order_id() != orphan_sequence),
        "unbound engine order leaked into openOrders"
    );
    let user_orders = orphan_backend.user_open_orders(7).await.unwrap();
    assert!(
        user_orders
            .iter()
            .all(|row| row.engine_order.sequence != orphan_sequence),
        "unbound engine order leaked into the private snapshot"
    );
    // Owner verification blocks cleanup by another user.
    let Err(conflict) = app
        .cancel(CancelTicket {
            user_id: 8,
            target: "btcusdt".to_string(),
            side: OrderSide::Buy,
            price: Fixed::from_units(50),
            sequence: orphan_sequence,
            wait_ms: None,
        })
        .await
    else {
        panic!("another user must not cancel an unbound order");
    };
    assert_eq!("not_order_owner", conflict.kind);
    // A supported public cancel by engine sequence removes the orphan.
    let cancelled = app
        .cancel(CancelTicket {
            user_id: 7,
            target: "btcusdt".to_string(),
            side: OrderSide::Buy,
            price: Fixed::from_units(50),
            sequence: orphan_sequence,
            wait_ms: None,
        })
        .await
        .expect("owner can cancel an unbound engine order");
    assert_eq!("CANCELED", cancelled.status);
    assert!(
        engine_orders(&engine_client)
            .await
            .iter()
            .all(|order| order.sequence != orphan_sequence),
        "orphan engine order survived the direct sequence cancel"
    );

    let _ = ingest_shutdown_tx.send(());
    ingestor_task.await.unwrap();
    engine.shutdown().await.unwrap();
    api.shutdown().await;
    raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(ledger_dir);
    let _ = std::fs::remove_dir_all(engine_dir);
}

/// #64a regression: a `/api/v1/state` snapshot cached inside its 1 s TTL must
/// still be invalidated when an out-of-process dispatcher binds, cancels or
/// amends an order (the engine event cursor advances). `fresh=true` must also
/// bypass the cache for post-write reconciliation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn state_cache_follows_out_of_process_dispatcher_bind_cancel_and_amend() {
    const TEST_ENGINE_ADDR: &str = "127.0.0.1:24994";
    let ledger_dir = unique_dir("freshness-ledger");
    let engine_dir = unique_dir("freshness-engine");
    std::fs::create_dir_all(&ledger_dir).unwrap();
    std::fs::create_dir_all(&engine_dir).unwrap();

    let log =
        LedgerLogStore::open_with_segment_size_and_sync(ledger_dir.join("log"), 1 << 20, true)
            .unwrap();
    let state_machine = LedgerStateMachine::open(ledger_dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "bff-state-freshness".to_string(),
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
    for (asset, amount, external_ref) in [
        (quote, 1_000, 1),
        (asset_id(&symbol.base_asset.code), 10, 2),
    ] {
        assert!(
            ledger
                .submit(&LedgerCommand::Deposit {
                    user: 7,
                    asset,
                    amount: Fixed::from_units(amount),
                    external_ref,
                })
                .await
                .unwrap()
                .is_ok()
        );
    }

    let engine = build_match_engine_node(
        ENGINE_ID,
        TEST_ENGINE_ADDR.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_dir).with_instance_prefix("bff-state-freshness"),
    )
    .await
    .unwrap();
    let engine_client =
        MatchEngineClient::<MatchEngineTypeConfig>::new(ENGINE_ID, TEST_ENGINE_ADDR.to_string());
    engine_client.init().await.unwrap().unwrap();
    wait_engine_leader(&engine_client).await;
    engine_client
        .provision_symbol(symbol.clone())
        .await
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let ingestor_client = LedgerClient::connect(api.addr).await.unwrap();
    let source = GrpcEventSource::connect(TEST_ENGINE_ADDR).await.unwrap();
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

    let target = TargetSpec {
        id: "btcusdt".to_string(),
        label: "BTC/USDT".to_string(),
        engine: TEST_ENGINE_ADDR.to_string(),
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
        delivery_ledger_addr: None,
        delivery_ledger_shards: Vec::new(),
        delivery_contract: None,
        delivery_target: None,
        delivery_mark_addr: None,
        delivery_expiry_ts: None,
        delivery_last_trade_ts: None,
        delivery_settlement_ts: None,
        delivery_contract_type: None,
        delivery_display_alias: None,
        delivery_multiplier: None,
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
        options_multiplier: None,
        options_last_trade_ts: None,
        options_settlement_ts: None,
        options_cutoff_time: None,
        price_decimals: None,
        price_tick: None,
        quantity_decimals: None,
        quantity_step: None,
        quote_decimals: None,
        order_entry: Some(OrderEntryMode::Ledger),
        ledger_shards: Vec::new(),
        perp_ledger_shards: Vec::new(),
        market_hours: None,
    };
    let app = DemoApp::new_with_config(
        vec![target.clone()],
        OrderEntryMode::Auto,
        Duration::from_secs(2),
    );

    // 1. Place with the dispatcher stopped: the intent stays pending and the
    // state cache is warmed with an empty order book.
    let mut first_ticket = ticket("freshness-1");
    first_ticket.wait_ms = Some(0);
    let pending = match app.place(first_ticket).await.unwrap() {
        PlaceOutcome::Pending(pending) => pending,
        PlaceOutcome::Accepted(_) => panic!("no dispatcher is running yet"),
    };
    let first_intent: u128 = pending.intent_id.parse().unwrap();
    let warm_empty = app.state("btcusdt", 1, Some(7), false).await.unwrap();
    assert!(warm_empty.orders.items.is_empty());
    let warm_empty_version = warm_empty.state_version;

    // 2. Start the dispatcher (delayed bind). As soon as the intent binds, a
    // non-fresh state read must reflect the new order even within the TTL.
    let mut dispatcher = Dispatcher::new(
        LedgerClient::connect(api.addr).await.unwrap(),
        HashMap::from([(
            LEDGER_TARGET,
            EngineTarget {
                http_addr: TEST_ENGINE_ADDR.to_string(),
                engine_id: ENGINE_ID,
            },
        )]),
        128,
        Duration::from_millis(10),
    )
    .unwrap()
    .with_grace(0);
    let (dispatch_shutdown_tx, dispatch_shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let dispatch_task = tokio::spawn(async move {
        dispatcher
            .run_until(async {
                let _ = dispatch_shutdown_rx.await;
            })
            .await;
    });
    let bound_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let first_sequence = loop {
        let view = ledger.order(first_intent).await.unwrap().unwrap();
        if view.order.state == OrderState::Open
            && let Some(sequence) = view.order.engine_sequence
        {
            break sequence;
        }
        assert!(
            tokio::time::Instant::now() < bound_deadline,
            "delayed dispatcher did not bind the first intent: {view:?}"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    };
    let after_bind = app.state("btcusdt", 1, Some(7), false).await.unwrap();
    assert!(
        after_bind
            .orders
            .items
            .iter()
            .any(|entry| entry.order.sequence == first_sequence),
        "cached state hid the dispatcher-bound order: sequences={:?} version={:?}",
        after_bind
            .orders
            .items
            .iter()
            .map(|entry| entry.order.sequence)
            .collect::<Vec<_>>(),
        after_bind.state_version
    );
    assert_ne!(after_bind.state_version, warm_empty_version);
    let after_bind_fresh = app
        .state_with_fresh("btcusdt", 1, Some(7), false, true)
        .await
        .unwrap();
    assert_eq!(after_bind_fresh.orders.items.len(), 1);
    assert_eq!(after_bind_fresh.state_version, after_bind.state_version);

    // 3. Warm the cache again, then cancel through the ledger directly (an
    // out-of-process mutation). The next cached-TTL state read must be empty.
    let warm_open = app.state("btcusdt", 1, Some(7), false).await.unwrap();
    assert_eq!(warm_open.orders.items.len(), 1);
    assert!(
        ledger
            .submit(&LedgerCommand::CancelIntent {
                order_id: first_intent
            })
            .await
            .unwrap()
            .is_ok()
    );
    let cancel_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let view = ledger.order(first_intent).await.unwrap().unwrap();
        let orders = engine_orders(&engine_client).await;
        if view.order.state == OrderState::Cancelled && orders.is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < cancel_deadline,
            "out-of-process cancel did not settle: {view:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let after_cancel = app.state("btcusdt", 1, Some(7), false).await.unwrap();
    assert!(
        after_cancel.orders.items.is_empty(),
        "cached state hid the out-of-process cancel: sequences={:?} version={:?}",
        after_cancel
            .orders
            .items
            .iter()
            .map(|entry| entry.order.sequence)
            .collect::<Vec<_>>(),
        after_cancel.state_version
    );
    assert_ne!(after_cancel.state_version, warm_open.state_version);

    // 4. Place a second order, warm the cache, then amend it out-of-process.
    let mut second_ticket = ticket("freshness-2");
    second_ticket.wait_ms = Some(0);
    let second_pending = match app.place(second_ticket).await.unwrap() {
        PlaceOutcome::Pending(pending) => pending,
        PlaceOutcome::Accepted(_) => panic!("ledger-only placement must be pending"),
    };
    let second_intent: u128 = second_pending.intent_id.parse().unwrap();
    let second_bound_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let second_sequence = loop {
        let view = ledger.order(second_intent).await.unwrap().unwrap();
        if view.order.state == OrderState::Open
            && let Some(sequence) = view.order.engine_sequence
        {
            break sequence;
        }
        assert!(
            tokio::time::Instant::now() < second_bound_deadline,
            "dispatcher did not bind the second intent: {view:?}"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    };
    let warm_second = app.state("btcusdt", 1, Some(7), false).await.unwrap();
    assert!(
        warm_second
            .orders
            .items
            .iter()
            .any(|entry| entry.order.sequence == second_sequence)
    );
    let view = ledger.order(second_intent).await.unwrap().unwrap();
    assert!(
        ledger
            .submit(&LedgerCommand::AmendIntent {
                order_id: second_intent,
                new_price: Fixed::from_units(99),
                new_volume: Fixed::from_units(1),
                new_hold_amount: view.order.hold_amount,
            })
            .await
            .unwrap()
            .is_ok()
    );
    let amend_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let amended_sequence = loop {
        let view = ledger.order(second_intent).await.unwrap().unwrap();
        let orders = engine_orders(&engine_client).await;
        if view.order.pending_amend.is_none()
            && view.order.price == Fixed::from_units(99)
            && let Some(sequence) = view.order.engine_sequence
            && orders
                .iter()
                .any(|order| order.sequence == sequence && order.price == Fixed::from_units(99))
        {
            break sequence;
        }
        assert!(
            tokio::time::Instant::now() < amend_deadline,
            "out-of-process amend did not settle: {view:?} orders={orders:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    let after_amend = app.state("btcusdt", 1, Some(7), false).await.unwrap();
    let entry = after_amend
        .orders
        .items
        .iter()
        .find(|entry| entry.order.sequence == amended_sequence)
        .unwrap_or_else(|| {
            let sequences: Vec<u64> = after_amend
                .orders
                .items
                .iter()
                .map(|entry| entry.order.sequence)
                .collect();
            panic!(
                "cached state hid the out-of-process amend: seq={amended_sequence} sequences={sequences:?} version={:?}",
                after_amend.state_version
            )
        });
    assert_eq!(entry.order.price, Fixed::from_units(99));
    assert!(
        !after_amend
            .orders
            .items
            .iter()
            .any(|entry| entry.order.sequence == second_sequence)
    );
    assert_ne!(after_amend.state_version, warm_second.state_version);

    let _ = dispatch_shutdown_tx.send(());
    dispatch_task.await.unwrap();
    let _ = ingest_shutdown_tx.send(());
    ingestor_task.await.unwrap();
    engine.shutdown().await.unwrap();
    api.shutdown().await;
    raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(ledger_dir);
    let _ = std::fs::remove_dir_all(engine_dir);
}
