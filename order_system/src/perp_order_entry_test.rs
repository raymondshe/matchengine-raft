//! End-to-end acceptance for the BFF serving a perpetual target from the
//! perp ledger while the spot path remains available.
//!
//! The BFF reserves perp margin through `PlacePerpIntent`, performs the engine
//! write inline (until the standalone perp dispatcher lands), binds the engine
//! sequence, and exposes the perp account/position through the state and
//! assets APIs.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_perp_ledger::PerpCommand;
use matchengine_perp_ledger::PerpLogStore;
use matchengine_perp_ledger::PerpRaft;
use matchengine_perp_ledger::PerpStateMachine;
use matchengine_perp_ledger::client::PerpLedgerClient;
use matchengine_perp_ledger::dispatch::EngineTarget;
use matchengine_perp_ledger::dispatch::PerpDispatcher;
use matchengine_perp_ledger::network::NoopNetworkFactory;
use matchengine_perp_ledger::types::InstrumentSpec;
use matchengine_perp_ledger::types::MarginTier;
use matchengine_perp_ledger::types::OrderState as PerpOrderState;
use matchengine_raft::MatchEngineTypeConfig;
use matchengine_raft::StorageConfig;
use matchengine_raft::build_match_engine_node;
use matchengine_raft::client::MatchEngineClient;
use matchengine_raft::default_raft_config;
use matchengine_raft::order_book::FeeAssetPolicy;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use matchengine_raft::order_book::OrderType;
use matchengine_raft::order_book::SymbolConfig;
use matchengine_raft::order_book::VolumeUnit;
use openraft::async_runtime::WatchReceiver;

use crate::freeze::Product;
use crate::state::AmendTicket;
use crate::state::CancelTicket;
use crate::state::ConditionalTicket;
use crate::state::DemoApp;
use crate::state::OrderEntryMode;
use crate::state::PlaceOutcome;
use crate::state::PlaceTicket;
use crate::state::TargetSpec;
use crate::state::WalletTransferTicket;

const ENGINE_ADDR: &str = "127.0.0.1:24996";
const ENGINE_ID: u64 = 1;
const PERP_TARGET: u64 = 1;
const PERP_INSTRUMENT: u32 = 1;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-bff-perp-{label}-{}-{nanos}-{counter}",
        std::process::id()
    ))
}

async fn wait_perp_leader(raft: &PerpRaft) {
    for _ in 0..200 {
        if raft.metrics().borrow_watched().current_leader == Some(1) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("perp ledger did not elect itself");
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

fn instrument(base_asset: u32, quote_asset: u32) -> InstrumentSpec {
    InstrumentSpec {
        instrument_id: PERP_INSTRUMENT,
        target: PERP_TARGET,
        symbol_id: 1,
        base_asset,
        quote_asset,
        settlement_asset: quote_asset,
        price_tick: Fixed::from_units(1),
        qty_step: Fixed::from_units(1),
        max_leverage: 20,
        margin_tiers: vec![MarginTier {
            max_notional: Fixed::from_units(1_000_000),
            max_leverage: 20,
            maintenance_margin_rate: Fixed::from_units(1) / Fixed::from_units(100),
        }],
        funding_interval_ms: 8 * 60 * 60 * 1000,
        funding_notional: matchengine_perp_ledger::types::FundingNotional::Mark,
        funding_rate_cap: Fixed::from_units(1) / Fixed::from_units(100),
        interest_rate: Fixed::ZERO,
        liquidation_fee_rate: Fixed::ZERO,
        maker_fee_rate: Fixed::ZERO,
        taker_fee_rate: Fixed::ZERO,
        max_position: Fixed::from_units(1_000),
        max_order: Fixed::from_units(1_000),
        price_band_bps: 500,
        insurance_pool: 1,
        max_mark_age_ms: 5_000,
        max_mark_deviation_bps: 500,
    }
}

fn ticket(client_order_id: &str) -> PlaceTicket {
    PlaceTicket {
        side: OrderSide::Buy,
        user_id: 7,
        target: "btcusdt".to_string(),
        leverage: Some(10),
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

async fn wait_for_open(app: &DemoApp, intent_id: u128) -> u64 {
    for _ in 0..200 {
        let status = app.order_status("btcusdt", intent_id).await.unwrap();
        if status.state == "open"
            && let Some(sequence) = status.engine_sequence
        {
            return sequence;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("perp dispatcher did not bind the intent");
}

async fn wait_for_terminal(app: &DemoApp, intent_id: u128) {
    for _ in 0..200 {
        let status = app.order_status("btcusdt", intent_id).await.unwrap();
        if matches!(status.state.as_str(), "cancelled" | "rejected" | "expired") {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("perp dispatcher did not finish the cancel");
}

async fn engine_orders(client: &MatchEngineClient<MatchEngineTypeConfig>) -> Vec<Order> {
    let raw = client.read(&"orderbook_orders".to_string()).await.unwrap();
    serde_json::from_str(&raw).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bff_serves_a_perp_target_and_binds_the_perp_intent() {
    let perp_dir = unique_dir("ledger");
    let engine_dir = unique_dir("engine");
    std::fs::create_dir_all(&perp_dir).unwrap();
    std::fs::create_dir_all(&engine_dir).unwrap();

    let log =
        PerpLogStore::open_with_segment_size_and_sync(perp_dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = PerpStateMachine::open(perp_dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "bff-perp-order-entry".to_string(),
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
    raft.initialize(BTreeMap::from([(1, openraft::BasicNode::new("perp-1"))]))
        .await
        .unwrap();
    wait_perp_leader(&raft).await;
    let perp_api = matchengine_perp_ledger::api::spawn(raft.clone(), state_machine.clone())
        .await
        .unwrap();
    let perp = PerpLedgerClient::connect_lazy_uri(&perp_api.addr.to_string()).unwrap();

    let symbol = SymbolConfig::new(1, 2, 4)
        .unwrap()
        .with_fee_asset_policy(FeeAssetPolicy::Quote);
    let base = matchengine_ledger::types::asset_id(&symbol.base_asset.code);
    let quote = matchengine_ledger::types::asset_id(&symbol.quote_asset.code);
    assert!(
        perp.submit(&PerpCommand::ConfigureInstrument {
            spec: instrument(base, quote)
        })
        .await
        .unwrap()
        .is_ok()
    );
    assert!(
        perp.submit(&PerpCommand::CreditCollateral {
            transfer_id: 1,
            user: 7,
            asset: quote,
            amount: Fixed::from_units(1_000),
        })
        .await
        .unwrap()
        .is_ok()
    );

    let engine = build_match_engine_node(
        ENGINE_ID,
        ENGINE_ADDR.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_dir).with_instance_prefix("bff-perp-order-entry"),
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

    let dispatcher_ledger = PerpLedgerClient::connect_lazy_uri(&perp_api.addr.to_string()).unwrap();
    let mut dispatcher = PerpDispatcher::new(
        dispatcher_ledger,
        BTreeMap::from([(
            PERP_TARGET,
            EngineTarget {
                http_addr: ENGINE_ADDR.to_string(),
                engine_id: ENGINE_ID,
            },
        )])
        .into_iter()
        .collect(),
        128,
        Duration::from_millis(10),
    )
    .unwrap();
    let (dispatch_tx, dispatch_rx) = tokio::sync::oneshot::channel::<()>();
    let dispatch_task = tokio::spawn(async move {
        dispatcher
            .run_until(async {
                let _ = dispatch_rx.await;
            })
            .await;
    });

    let targets = vec![TargetSpec {
        id: "btcusdt".to_string(),
        label: "BTC/USDT".to_string(),
        engine: ENGINE_ADDR.to_string(),
        engine_id: ENGINE_ID,
        product: Product::Perpetual,
        phase: String::new(),
        chain_revision: 0,
        group: String::new(),
        engine_members: Vec::new(),
        ledger_addr: None,
        ledger_target: None,
        perp_ledger_addr: Some(perp_api.addr.to_string()),
        perp_instrument: Some(PERP_INSTRUMENT),
        perp_target: Some(PERP_TARGET),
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
    let app = DemoApp::new_with_config(targets, OrderEntryMode::Auto, Duration::ZERO);

    let first = app.place(ticket("perp-1")).await.unwrap();
    let pending = match first {
        PlaceOutcome::Pending(pending) => pending,
        PlaceOutcome::Accepted(_) => panic!("ledger mode must return a durable pending result"),
    };
    let intent_id: u128 = pending.intent_id.parse().unwrap();
    let sequence = wait_for_open(&app, intent_id).await;
    let view = perp.order(intent_id).await.unwrap().unwrap();
    assert_eq!(view.order.state, PerpOrderState::Open);
    assert_eq!(view.order.engine_sequence, Some(sequence));
    assert_eq!(
        perp.account(7, quote).await.unwrap().held,
        Fixed::from_units(10)
    );

    let orders = engine_orders(&engine_client).await;
    assert_eq!(1, orders.len());
    assert_eq!(sequence, orders[0].sequence);
    // Normal placements never write a mark: only a coarse checkpoint or a
    // risk decision is allowed to carry one.
    assert_eq!(
        perp.mark(PERP_INSTRUMENT).await.unwrap(),
        None,
        "a normal perp placement must not write a mark checkpoint"
    );

    // A mismatched target is rejected before the ledger reservation and the
    // engine write.
    let mismatched = vec![TargetSpec {
        id: "btcusdt".to_string(),
        label: "BTC/USDT".to_string(),
        engine: ENGINE_ADDR.to_string(),
        engine_id: ENGINE_ID,
        product: Product::Perpetual,
        phase: String::new(),
        chain_revision: 0,
        group: String::new(),
        engine_members: Vec::new(),
        ledger_addr: None,
        ledger_target: None,
        perp_ledger_addr: Some(perp_api.addr.to_string()),
        perp_instrument: Some(PERP_INSTRUMENT),
        perp_target: Some(PERP_TARGET + 99),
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
    let bad_app = DemoApp::new_with_config(mismatched, OrderEntryMode::Auto, Duration::ZERO);
    let error = match bad_app.place(ticket("perp-bad-target")).await {
        Ok(_) => panic!("a mismatched perp target must be rejected"),
        Err(error) => error,
    };
    assert_eq!(error.kind, "perp_target_mismatch");
    assert_eq!(1, engine_orders(&engine_client).await.len());

    // A retry with the same client key returns the existing perp intent and
    // must not write the engine a second time.
    let retry = app.place(ticket("perp-1")).await.unwrap();
    assert!(matches!(retry, PlaceOutcome::Pending(_)));
    assert_eq!(1, engine_orders(&engine_client).await.len());

    let state = app.state("btcusdt", 10, Some(7), false).await.unwrap();
    let perp_state = state.perp.expect("perp state is present");
    assert_eq!(perp_state.instrument, PERP_INSTRUMENT);
    assert_eq!(perp_state.account.held, Fixed::from_units(10));
    // Binance-shaped discovery carries the BFF target and product metadata the
    // terminal uses to build the market list.
    let info = crate::exchange_api::perp_exchange_info_inner(&app)
        .await
        .unwrap();
    let symbols = info["symbols"].as_array().unwrap();
    assert_eq!(1, symbols.len());
    assert_eq!("btcusdt", symbols[0]["targetId"]);
    assert_eq!("PERPETUAL", symbols[0]["contractType"]);
    assert_eq!("BTC", symbols[0]["baseAsset"]);
    assert_eq!("USDT", symbols[0]["quoteAsset"]);
    assert_eq!("btcusdt", symbols[0]["marketDataSymbol"]);
    let assets = app.assets("btcusdt", 7).await.unwrap();
    assert!(assets.enforced);
    assert_eq!(assets.balances[0].locked, Fixed::from_units(10));

    // The BFF creates a durable bridge transfer; the worker applies it later.
    let transfer = app
        .wallet_transfer(WalletTransferTicket {
            user_id: 7,
            target: "btcusdt".to_string(),
            direction: "deposit".to_string(),
            from: None,
            to: None,
            amount: Fixed::from_units(25),
            client_transfer_id: Some("bff-wallet-test".to_string()),
        })
        .await
        .unwrap();
    assert_eq!(transfer.state, "pending");
    let transfer_id: u128 = transfer.transfer_id.parse().unwrap();
    let stored = perp.bridge_transfer(transfer_id).await.unwrap().unwrap();
    assert_eq!(stored.user, 7);
    assert_eq!(stored.amount, Fixed::from_units(25));
    let transfers = app.wallet_transfers("btcusdt", 7, 16).await.unwrap();
    assert!(
        transfers
            .iter()
            .any(|item| item.transfer_id == transfer_id.to_string())
    );
    tokio::time::sleep(Duration::from_millis(2)).await;
    let newest = app
        .wallet_transfer(WalletTransferTicket {
            user_id: 7,
            target: "btcusdt".to_string(),
            direction: "deposit".to_string(),
            from: None,
            to: None,
            amount: Fixed::from_units(5),
            client_transfer_id: Some("bff-wallet-test-2".to_string()),
        })
        .await
        .unwrap();
    let transfers = app.wallet_transfers("btcusdt", 7, 16).await.unwrap();
    assert_eq!(transfers[0].transfer_id, newest.transfer_id);
    let polled = app
        .state("btcusdt", 10, Some(7), false)
        .await
        .unwrap()
        .perp
        .expect("perp state");
    assert_eq!(polled.transfers[0].transfer_id, newest.transfer_id);
    assert!(
        polled
            .transfers
            .iter()
            .any(|item| item.transfer_id == transfer_id.to_string())
    );

    // Perp volume is base quantity; quote-volume tickets are rejected before
    // the ledger or engine sees them.
    let mut quote_ticket = ticket("perp-quote-volume");
    quote_ticket.volume_unit = VolumeUnit::Quote;
    let error = match app.place(quote_ticket).await {
        Ok(_) => panic!("quote-volume perp order should be rejected"),
        Err(error) => error,
    };
    assert_eq!(error.kind, "bad_request");
    assert!(error.message.contains("base volume"), "{}", error.message);

    let mut stop_ticket = ticket("perp-stop");
    stop_ticket.stop_price = Some(Fixed::from_units(90));
    let error = match app.place(stop_ticket).await {
        Ok(_) => panic!("perp stop order should be rejected"),
        Err(error) => error,
    };
    assert!(error.message.contains("stop orders"), "{}", error.message);

    let mut iceberg_ticket = ticket("perp-iceberg");
    iceberg_ticket.display_volume = Some(Fixed::from_units(1));
    let error = match app.place(iceberg_ticket).await {
        Ok(_) => panic!("perp iceberg order should be rejected"),
        Err(error) => error,
    };
    assert!(error.message.contains("iceberg"), "{}", error.message);

    let cancel = app
        .cancel(CancelTicket {
            user_id: 7,
            target: "btcusdt".to_string(),
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            sequence,
        })
        .await
        .unwrap();
    assert_eq!(cancel.state.as_deref(), Some("pending_cancel"));
    wait_for_terminal(&app, intent_id).await;
    assert!(engine_orders(&engine_client).await.is_empty());
    let view = perp.order(intent_id).await.unwrap().unwrap();
    assert!(view.order.state.is_terminal());
    assert_eq!(perp.account(7, quote).await.unwrap().held, Fixed::ZERO);

    // A mark-price conditional is ledger-only: the BFF reserves its hold,
    // exposes it in the user's conditional list, and writes no engine order
    // until the trigger worker decides.
    let conditional = app
        .place_conditional(ConditionalTicket {
            user_id: 7,
            target: "btcusdt".to_string(),
            side: OrderSide::Buy,
            leverage: Some(10),
            order_type: OrderType::Limit,
            tif: "GTC".to_string(),
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            trigger_price: Fixed::from_units(101),
            trigger_kind: "stop_loss".to_string(),
            reduce_only: false,
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: Fixed::ZERO,
            client_order_id: Some("perp-conditional-1".to_string()),
        })
        .await
        .unwrap();
    assert_eq!(conditional.state, "pending");
    assert!(engine_orders(&engine_client).await.is_empty());
    let conditionals = app.perp_conditionals("btcusdt", 7, 16).await.unwrap();
    assert_eq!(conditionals.len(), 1);
    let polled = app
        .state("btcusdt", 10, Some(7), false)
        .await
        .unwrap()
        .perp
        .expect("perp state");
    assert_eq!(polled.conditionals.len(), 1);
    assert_eq!(polled.conditionals[0].id, conditional.order_id);
    let conditional_id: u128 = conditional.order_id.parse().unwrap();
    assert_eq!(conditionals[0].id, conditional.order_id);
    assert!(!conditionals[0].reduce_only);
    let stored = app
        .perp_conditional("btcusdt", conditional_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.trigger_price, Fixed::from_units(101));
    // The mark trigger worker reads this JSON page with a full-width order id;
    // it must stay JSON-safe (string id) and include the crossed conditional.
    let triggerable = perp
        .triggerable(PERP_INSTRUMENT, Fixed::from_units(102), 16)
        .await
        .unwrap();
    assert_eq!(triggerable.len(), 1);
    assert_eq!(triggerable[0].id, conditional.order_id);
    let cancelled = app
        .cancel_perp_conditional("btcusdt", 7, conditional_id)
        .await
        .unwrap();
    assert_eq!(cancelled.state, "cancelled");
    assert_eq!(perp.account(7, quote).await.unwrap().held, Fixed::ZERO);

    // Amend path: the BFF reserves the delta and returns a durable pending
    // amend; the dispatcher writes the engine amend. Confirmation waits for
    // the replicated Amended event, which is covered by the perp pipeline
    // test with a live ingestor.
    let second = app.place(ticket("perp-2")).await.unwrap();
    let pending = match second {
        PlaceOutcome::Pending(pending) => pending,
        PlaceOutcome::Accepted(_) => panic!("ledger mode must return a durable pending result"),
    };
    let second_id: u128 = pending.intent_id.parse().unwrap();
    let second_sequence = wait_for_open(&app, second_id).await;
    let amend = app
        .amend(AmendTicket {
            user_id: 7,
            target: "btcusdt".to_string(),
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            sequence: second_sequence,
            new_price: Some(Fixed::from_units(98)),
            new_volume: Some(Fixed::from_units(1)),
        })
        .await
        .unwrap();
    assert_eq!(amend.state.as_deref(), Some("pending_amend"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let orders = engine_orders(&engine_client).await;
        if orders
            .iter()
            .any(|order| order.price == Fixed::from_units(98))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "dispatcher did not write the amended price"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let amended_intent = loop {
        let view = perp.order(second_id).await.unwrap().unwrap();
        if view.amend == Some(matchengine_perp_ledger::types::OutboxState::Done) {
            break view;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "dispatcher did not acknowledge the amend: {view:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert!(
        amended_intent.order.pending_amend.is_some(),
        "the dispatcher must not confirm the amend terms; the ingestor owns that"
    );

    let _ = dispatch_tx.send(());
    let _ = dispatch_task.await;
    perp_api.shutdown().await;
    let _ = engine.shutdown().await;
    raft.shutdown().await.unwrap();
}
