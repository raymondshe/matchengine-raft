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
use matchengine_raft::store::MatchEngineRequest;
use openraft::async_runtime::WatchReceiver;

use crate::exchange_api::CancelParams;
use crate::exchange_api::PlaceParams;
use crate::exchange_api::QueryOrderParams;
use crate::freeze::FreezeBasis;
use crate::freeze::Product;
use crate::state::AmendTicket;
use crate::state::BatchCancelTicket;
use crate::state::CancelTicket;
use crate::state::ConditionalTicket;
use crate::state::DemoApp;
use crate::state::OrderEntryMode;
use crate::state::PlaceBatchTicket;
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
    let mut inline_targets = targets.clone();
    inline_targets[0].order_entry = Some(OrderEntryMode::Inline);
    let replica_targets = targets.clone();
    let app = DemoApp::new_with_config(targets, OrderEntryMode::Auto, Duration::ZERO);
    let replica = DemoApp::new_with_config(replica_targets, OrderEntryMode::Auto, Duration::ZERO);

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
    assert_eq!(view.client_order_id.as_deref(), Some("perp-1"));
    let by_client = perp
        .order_by_client_key(
            7,
            matchengine_perp_ledger::client::client_key(7, PERP_TARGET, "perp-1"),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(by_client.order.id, intent_id);
    assert_eq!(by_client.client_order_id.as_deref(), Some("perp-1"));
    let mut conflict_ticket = ticket("perp-1");
    conflict_ticket.price = Some(Fixed::from_units(101));
    let conflict = match app.place(conflict_ticket).await {
        Ok(_) => panic!("conflicting perp client order id must be rejected"),
        Err(error) => error,
    };
    assert_eq!(409, conflict.status.as_u16());
    assert_eq!("perp_conflict", conflict.kind);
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
    let bad_app = DemoApp::new_with_config(mismatched, OrderEntryMode::Auto, Duration::ZERO);
    let error = match bad_app.place(ticket("perp-bad-target")).await {
        Ok(_) => panic!("a mismatched perp target must be rejected"),
        Err(error) => error,
    };
    assert_eq!(error.kind, "perp_target_mismatch");
    assert_eq!(1, engine_orders(&engine_client).await.len());

    // A retry with the same client key returns the same bound perp order and
    // must not write the engine a second time.
    let retry = match app.place(ticket("perp-1")).await.unwrap() {
        PlaceOutcome::Accepted(result) => result,
        PlaceOutcome::Pending(_) => panic!("a bound perp retry must return the same order"),
    };
    assert_eq!(Some(sequence), retry.sequence);
    assert_eq!(Some("perp-1"), retry.client_order_id.as_deref());
    assert_eq!(1, engine_orders(&engine_client).await.len());

    let state = app.state("btcusdt", 10, Some(7), false).await.unwrap();
    // #64l: the resting perp order carries the authoritative ledger leverage
    // and freeze/IM economics in the state projection, even when the bind came
    // from the out-of-process dispatcher rather than the BFF placement call.
    let resting = state
        .orders
        .items
        .iter()
        .find(|entry| entry.order.sequence == sequence)
        .expect("resting perp order is projected in /api/v1/state");
    assert_eq!(Some(10), resting.leverage);
    let economics = resting
        .economics
        .as_ref()
        .expect("resting perp order must expose freeze/IM economics");
    assert_eq!(Product::Perpetual, economics.product);
    assert_eq!("USDT", economics.freeze.asset);
    assert_eq!(FreezeBasis::PerpetualMarginPlusFee, economics.freeze.basis);
    assert_eq!("10", economics.freeze.amount.to_string());
    let terms = economics
        .perpetual
        .as_ref()
        .expect("linear perpetual economics terms");
    assert_eq!(10, terms.leverage);
    assert_eq!("100", terms.notional.to_string());
    assert_eq!("10", terms.initial_margin.to_string());
    assert_eq!("0", terms.fee.amount.to_string());
    assert_eq!(1, state.freeze.estimated);
    assert_eq!(0, state.freeze.unestimated);
    assert_eq!(1, state.freeze.orders.len());
    assert_eq!("USDT", state.freeze.orders[0].asset);
    assert_eq!("10", state.freeze.orders[0].amount.to_string());
    let resting_json = serde_json::to_value(resting).unwrap();
    assert_eq!("USDT", resting_json["economics"]["freeze"]["asset"]);
    assert_eq!("10", resting_json["economics"]["freeze"]["amount"]);
    assert_eq!(
        "perpetual_margin_plus_fee",
        resting_json["economics"]["freeze"]["basis"]
    );
    assert_eq!(10, resting_json["economics"]["perpetual"]["leverage"]);
    assert_eq!(10, resting_json["leverage"]);
    let perp_state = state.perp.expect("perp state is present");
    assert_eq!(perp_state.instrument, PERP_INSTRUMENT);
    assert_eq!(perp_state.account.held, Fixed::from_units(10));
    let account_view = app.perp_account("btcusdt", 7).await.unwrap();
    assert_eq!(account_view.instrument, PERP_INSTRUMENT);
    assert_eq!(account_view.account.held, Fixed::from_units(10));
    assert!(
        account_view
            .positions
            .iter()
            .all(|row| row.position.user == 7),
        "perp account read stays user-scoped"
    );
    let (open_rows, version) = crate::exchange_api::open_orders_inner_for(
        &app,
        crate::exchange_api::OpenOrdersParams {
            symbol: Some("BTCUSDT-PERP".to_string()),
            user_id: Some(7),
        },
        true,
    )
    .await
    .unwrap();
    assert!(version.is_some(), "openOrders carries the engine cursor");
    let open_row = open_rows
        .iter()
        .find(|row| row.order_id() == sequence)
        .expect("resting perp order is in user-scoped openOrders");
    let open_json = serde_json::to_value(open_row).unwrap();
    assert_eq!(
        Some(10),
        open_row.desk.as_ref().and_then(|desk| desk.leverage)
    );
    assert_eq!(open_json["desk"]["order"]["sequence"], sequence);
    assert_eq!(open_json["desk"]["order"]["side"], "Buy");
    assert_eq!(open_json["desk"]["order"]["live"], "Limit");
    assert_eq!(open_json["desk"]["parked"], false);
    assert_eq!(open_json["desk"]["economics"]["freeze"]["asset"], "USDT");
    assert_eq!(open_json["desk"]["economics"]["freeze"]["amount"], "10");
    assert_eq!(open_json["clientOrderId"], "perp-1");
    assert!(open_json.get("owner_id").is_none());
    assert!(open_json["desk"]["order"].get("owner_id").is_none());
    assert!(open_json["desk"]["order"].get("symbol_id").is_none());
    let public_backends = app.backends_json_public().await.unwrap();
    let public_backends: serde_json::Value = serde_json::from_slice(&public_backends).unwrap();
    assert_eq!(public_backends["perpetual"]["symbol"], "BTCUSDT");
    assert!(public_backends["perpetual"].get("http_addr").is_none());
    assert!(public_backends["perpetual"].get("perp_target").is_none());
    assert!(public_backends["targets"][0].get("ledger_target").is_none());
    // Binance-shaped discovery carries the BFF target and product metadata the
    // terminal uses to build the market list.
    let info = crate::exchange_api::perp_exchange_info_inner(&app)
        .await
        .unwrap();
    let symbols = info["symbols"].as_array().unwrap();
    assert_eq!(1, symbols.len());
    assert_eq!("BTCUSDT", symbols[0]["symbol"]);
    assert_eq!("btcusdt", symbols[0]["targetId"]);
    assert_eq!("PERPETUAL", symbols[0]["contractType"]);
    assert_eq!("BTC", symbols[0]["baseAsset"]);
    assert_eq!("USDT", symbols[0]["quoteAsset"]);
    assert_eq!("btcusdt", symbols[0]["marketDataSymbol"]);
    assert_eq!("TRADING", symbols[0]["tradingStatus"]);
    assert!(symbols[0]["expiryDate"].is_null());
    assert_eq!("0.0001", symbols[0]["stepSize"]);
    assert_eq!("0.01", symbols[0]["priceTick"]);
    assert_eq!(2, symbols[0]["priceDecimals"]);
    assert_eq!("0.0001", symbols[0]["quantityStep"]);
    assert_eq!(4, symbols[0]["quantityDecimals"]);
    assert_eq!(4, symbols[0]["quoteDecimals"]);
    // #63h: the replicated perp target close-only gate overlays the BFF
    // phase and tradingStatus surfaces; clearing it restores trading.
    assert!(
        perp.submit(&PerpCommand::SetTargetStatus {
            target: PERP_TARGET,
            close_only: true,
            reason: "phase-gate smoke".to_string(),
        })
        .await
        .unwrap()
        .is_ok()
    );
    app.refresh_effective_phases_forced().await;
    let closed = app.backends().perpetual.expect("perp backend");
    assert_eq!("close_only", closed.phase);
    assert_eq!("CLOSE_ONLY", closed.trading_status);
    let closed_info = crate::exchange_api::perp_exchange_info_inner(&app)
        .await
        .unwrap();
    assert_eq!("BREAK", closed_info["symbols"][0]["status"]);
    assert_eq!("CLOSE_ONLY", closed_info["symbols"][0]["tradingStatus"]);
    assert!(
        perp.submit(&PerpCommand::SetTargetStatus {
            target: PERP_TARGET,
            close_only: false,
            reason: "phase-gate smoke open".to_string(),
        })
        .await
        .unwrap()
        .is_ok()
    );
    app.refresh_effective_phases_forced().await;
    assert_eq!("TRADING", app.backends().perpetual.unwrap().trading_status);

    let resolved = app.backends_resolved().await;
    let perp_info = resolved.perpetual.expect("perp backend");
    assert_eq!("BTCUSDT", perp_info.symbol);
    assert_eq!("btcusdt", perp_info.target_id);
    assert_eq!("btcusdt", perp_info.canonical_market_data_symbol);
    assert_eq!(Some(2), perp_info.canonical_price_decimals);
    assert_eq!("0.01", perp_info.canonical_price_tick.as_deref().unwrap());
    assert_eq!(
        "0.0001",
        perp_info.canonical_quantity_step.as_deref().unwrap()
    );
    assert_eq!(
        4,
        state.backend.canonical_quote_decimals.unwrap_or_default()
    );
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

            wait_ms: None,
        })
        .await
        .unwrap();
    assert_eq!(cancel.state.as_deref(), Some("pending_cancel"));
    wait_for_terminal(&app, intent_id).await;
    assert!(engine_orders(&engine_client).await.is_empty());
    let view = perp.order(intent_id).await.unwrap().unwrap();
    assert!(view.order.state.is_terminal());
    assert_eq!(perp.account(7, quote).await.unwrap().held, Fixed::ZERO);

    // Batch perp placement reserves every intent in one ledger SubmitBatch;
    // the dispatcher binds both and batch cancel records both cancels in one
    // ledger entry.
    let batch = app
        .place_batch(PlaceBatchTicket {
            orders: vec![ticket("perp-batch-1"), ticket("perp-batch-2")],
        })
        .await
        .unwrap();
    assert_eq!(2, batch.results.len());
    assert_eq!(Product::Perpetual, batch.product);
    let mut batch_ids = Vec::new();
    for (index, item) in batch.results.iter().enumerate() {
        assert!(item.result.error.is_none(), "{:?}", item.result.error);
        assert_eq!(item.result.state.as_deref(), Some("pending_submit"));
        assert_eq!(
            item.result.client_order_id.as_deref(),
            Some(format!("perp-batch-{}", index + 1).as_str())
        );
        batch_ids.push(item.intent_id.parse::<u128>().unwrap());
    }
    let mut batch_sequences = Vec::new();
    for intent_id in &batch_ids {
        let sequence = wait_for_open(&app, *intent_id).await;
        let view = perp.order(*intent_id).await.unwrap().unwrap();
        assert_eq!(view.order.state, PerpOrderState::Open);
        assert_eq!(view.order.engine_sequence, Some(sequence));
        assert_eq!(view.order.leverage, 10);
        batch_sequences.push(sequence);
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
        assert!(item.result.error.is_none(), "{:?}", item.result.error);
        assert_eq!(item.result.state.as_deref(), Some("pending_cancel"));
        assert_eq!(item.result.status, "PENDING_CANCEL");
    }
    for intent_id in &batch_ids {
        wait_for_terminal(&app, *intent_id).await;
    }
    assert!(engine_orders(&engine_client).await.is_empty());
    assert_eq!(perp.account(7, quote).await.unwrap().held, Fixed::ZERO);

    // Duplicate client ids are rejected before reserving, and a per-command
    // ledger rejection releases the intents already reserved in the batch.
    let duplicate = match app
        .place_batch(PlaceBatchTicket {
            orders: vec![ticket("perp-batch-dup"), ticket("perp-batch-dup")],
        })
        .await
    {
        Ok(_) => panic!("duplicate perp client ids must fail the batch"),
        Err(error) => error,
    };
    assert_eq!(400, duplicate.status.as_u16());
    assert!(duplicate.message.contains("duplicate client_order_id"));
    let mut oversized = ticket("perp-batch-oversized");
    oversized.volume = Fixed::from_units(10_000);
    let rejected = match app
        .place_batch(PlaceBatchTicket {
            orders: vec![ticket("perp-batch-good"), oversized],
        })
        .await
    {
        Ok(_) => panic!("oversized perp batch item must be rejected"),
        Err(error) => error,
    };
    assert!(
        rejected.message.contains("batch item 1"),
        "{}",
        rejected.message
    );
    assert_eq!(perp.account(7, quote).await.unwrap().held, Fixed::ZERO);
    assert!(engine_orders(&engine_client).await.is_empty());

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
    // Warm the per-user state cache with the pending conditional, then cancel
    // it and immediately read /state: the cache must be invalidated so the
    // terminal stops showing the conditional as pending (#64a).
    let warm_conditional_state = app
        .state("btcusdt", 10, Some(7), false)
        .await
        .unwrap()
        .perp
        .expect("perp state");
    assert_eq!(warm_conditional_state.conditionals.len(), 1);
    assert_eq!(warm_conditional_state.conditionals[0].state, "pending");
    let cancelled = app
        .cancel_perp_conditional("btcusdt", 7, conditional_id)
        .await
        .unwrap();
    assert_eq!(cancelled.state, "cancelled");
    let cancelled_state = app
        .state("btcusdt", 10, Some(7), false)
        .await
        .unwrap()
        .perp
        .expect("perp state");
    let cancelled_row = cancelled_state
        .conditionals
        .iter()
        .find(|entry| entry.id == conditional.order_id)
        .expect("cancelled conditional remains visible in history");
    assert_eq!(cancelled_row.state, "cancelled");
    assert!(cancelled_state.seq >= warm_conditional_state.seq);
    assert_eq!(perp.account(7, quote).await.unwrap().held, Fixed::ZERO);

    // Market-at-trigger conditional: the BFF accepts a positive reference
    // price for the hold while the stored engine order is a zero-price Market
    // order, and exposes order_type on the JSON view for the terminal.
    let market_conditional = app
        .place_conditional(ConditionalTicket {
            user_id: 7,
            target: "btcusdt".to_string(),
            side: OrderSide::Buy,
            leverage: Some(10),
            order_type: OrderType::Market,
            tif: "IOC".to_string(),
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            trigger_price: Fixed::from_units(99),
            trigger_kind: "take_profit".to_string(),
            reduce_only: false,
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: Fixed::ZERO,
            client_order_id: Some("perp-conditional-market-1".to_string()),
        })
        .await
        .unwrap();
    assert_eq!(market_conditional.state, "pending");
    let market_id: u128 = market_conditional.order_id.parse().unwrap();
    let stored_market = app
        .perp_conditional("btcusdt", market_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored_market.order_type, "market");
    assert_eq!(stored_market.price, Fixed::from_units(100));
    assert_eq!(
        perp.account(7, quote).await.unwrap().held,
        Fixed::from_units(10)
    );
    let cancel_market = app
        .cancel_perp_conditional("btcusdt", 7, market_id)
        .await
        .unwrap();
    assert_eq!(cancel_market.state, "cancelled");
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
            wait_ms: Some(50),
        })
        .await
        .unwrap();
    assert_eq!(amend.state.as_deref(), Some("pending_amend"));
    assert_eq!("PENDING_AMEND", amend.status);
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

    // #63b: the Binance-shaped futures routes wait within waitMs, expose the
    // explicit lifecycle, resolve cancel by origClientOrderId and return FULL
    // fills metadata.
    let http_order = crate::exchange_api::perp_place_inner(
        &app,
        PlaceParams {
            symbol: "BTCUSDT".to_string(),
            side: "BUY".to_string(),
            order_type: "LIMIT".to_string(),
            time_in_force: Some("GTC".to_string()),
            quantity: Some("1".to_string()),
            quote_order_qty: None,
            price: Some("90".to_string()),
            stop_price: None,
            reduce_only: None,
            iceberg_qty: None,
            new_client_order_id: Some("perp-http-1".to_string()),
            new_order_resp_type: Some("FULL".to_string()),
            wait_ms: Some(2_000),
            good_till_date: None,
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    assert!(!http_order.pending());
    assert_eq!("NEW", http_order.status());
    assert_eq!("perp-http-1", http_order.client_order_id());
    let order_json = serde_json::to_value(&http_order).unwrap();
    assert!(order_json["fills"].is_array());
    // Same-parameter retry after a BFF restart/replica resolves the durable
    // ledger key without writing another engine order.
    let before_retry = engine_orders(&engine_client).await.len();
    let retried_on_replica = crate::exchange_api::perp_place_inner(
        &replica,
        PlaceParams {
            symbol: "BTCUSDT".to_string(),
            side: "BUY".to_string(),
            order_type: "LIMIT".to_string(),
            time_in_force: Some("GTC".to_string()),
            quantity: Some("1".to_string()),
            quote_order_qty: None,
            price: Some("90".to_string()),
            stop_price: None,
            reduce_only: None,
            iceberg_qty: None,
            new_client_order_id: Some("perp-http-1".to_string()),
            new_order_resp_type: Some("FULL".to_string()),
            wait_ms: Some(2_000),
            good_till_date: None,
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    assert_eq!(http_order.order_id(), retried_on_replica.order_id());
    assert_eq!("perp-http-1", retried_on_replica.client_order_id());
    assert_eq!(before_retry, engine_orders(&engine_client).await.len());
    let queried = crate::exchange_api::perp_query_order_inner(
        &app,
        QueryOrderParams {
            symbol: "BTCUSDT".to_string(),
            order_id: None,
            orig_client_order_id: Some("perp-http-1".to_string()),
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    assert_eq!("NEW", queried.status());
    assert_eq!("perp-http-1", queried.client_order_id());

    let cancelled = crate::exchange_api::perp_cancel_inner(
        &app,
        CancelParams {
            symbol: "BTCUSDT".to_string(),
            order_id: None,
            orig_client_order_id: Some("perp-http-1".to_string()),
            new_client_order_id: None,
            wait_ms: Some(2_000),
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    assert_eq!("CANCELED", cancelled.status());
    let queried_after = crate::exchange_api::perp_query_order_inner(
        &app,
        QueryOrderParams {
            symbol: "BTCUSDT".to_string(),
            order_id: Some(http_order.order_id()),
            orig_client_order_id: None,
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    assert_eq!("CANCELED", queried_after.status());

    // #63k: seed two user-7 taker fills (buy 100 then sell 110) against
    // engine-only maker liquidity through the live perp dispatcher, then
    // assert perp order/fill/income history with realized PnL.
    {
        let maker_order = |side: OrderSide, price: i128| {
            let mut order = Order::new(side, Fixed::from_units(price), Fixed::from_units(1), 0);
            order.symbol_id = 1;
            order
        };
        engine_client
            .write(&MatchEngineRequest::Place {
                order: maker_order(OrderSide::Sell, 100),
                client_order_id: None,
            })
            .await
            .unwrap()
            .unwrap();
        let perp_backend = app.backend("btcusdt").unwrap();
        let _ = app.place(ticket("perp-hist-buy")).await.unwrap();
        for _ in 0..200 {
            if perp_backend
                .exchange_summary_by_client_id(7, "perp-hist-buy")
                .await
                .unwrap()
                .is_some_and(|view| view.engine_sequence.is_some())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        engine_client
            .write(&MatchEngineRequest::Place {
                order: maker_order(OrderSide::Buy, 110),
                client_order_id: None,
            })
            .await
            .unwrap()
            .unwrap();
        let _ = app
            .place(PlaceTicket {
                side: OrderSide::Sell,
                price: Some(Fixed::from_units(110)),
                client_order_id: Some("perp-hist-sell".to_string()),
                ..ticket("perp-hist-sell")
            })
            .await
            .unwrap();
        for _ in 0..200 {
            if perp_backend
                .exchange_summary_by_client_id(7, "perp-hist-sell")
                .await
                .unwrap()
                .is_some_and(|view| view.engine_sequence.is_some())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (orders, next) = crate::exchange_api::all_orders_inner(
            &app,
            crate::exchange_api::HistoryOrdersParams {
                symbol: "BTCUSDT".to_string(),
                order_id: None,
                from_id: None,
                start_time: None,
                end_time: None,
                limit: Some(100),
                cursor: None,
                before: None,
                user_id: Some(7),
            },
            true,
        )
        .await
        .unwrap();
        assert!(next.is_none());
        let order_rows: Vec<serde_json::Value> = orders
            .iter()
            .map(|order| serde_json::to_value(order).unwrap())
            .collect();
        let buy_order_time = order_rows
            .iter()
            .find(|order| order["clientOrderId"] == "perp-hist-buy")
            .and_then(|order| order["time"].as_u64())
            .filter(|time| *time > 0)
            .expect("perp buy order timestamp");
        assert!(
            order_rows
                .iter()
                .any(|order| order["clientOrderId"] == "perp-hist-buy"
                    && order["time"].as_u64() == Some(buy_order_time)),
            "{order_rows:?}"
        );
        assert!(
            order_rows
                .iter()
                .any(|order| order["clientOrderId"] == "perp-hist-sell"),
            "{order_rows:?}"
        );
        let (trades, _) = crate::exchange_api::trades_history_inner(
            &app,
            crate::exchange_api::TradeHistoryParams {
                symbol: "BTCUSDT".to_string(),
                order_id: None,
                from_id: None,
                start_time: None,
                end_time: None,
                limit: Some(100),
                cursor: None,
                before: None,
                user_id: Some(7),
            },
            true,
        )
        .await
        .unwrap();
        let buy_fill = trades
            .iter()
            .find(|row| row["clientOrderId"] == "perp-hist-buy")
            .expect("perp buy fill in userTrades");
        assert_eq!("BUY", buy_fill["side"]);
        assert_eq!("100", buy_fill["price"]);
        assert_eq!("0", buy_fill["realizedPnl"]);
        assert_eq!(false, buy_fill["maker"]);
        assert!(buy_fill["tradeId"].as_u64().unwrap() > 0);
        assert_eq!(buy_order_time, buy_fill["time"].as_u64().unwrap());
        assert_eq!("USDT", buy_fill["marginAsset"]);
        let sell_fill = trades
            .iter()
            .find(|row| row["clientOrderId"] == "perp-hist-sell")
            .expect("perp sell fill in userTrades");
        assert_eq!("SELL", sell_fill["side"]);
        assert_eq!("110", sell_fill["price"]);
        assert_eq!("10", sell_fill["realizedPnl"], "{sell_fill}");
        let sell_order_time = order_rows
            .iter()
            .find(|order| order["clientOrderId"] == "perp-hist-sell")
            .and_then(|order| order["time"].as_u64())
            .expect("perp sell order timestamp");
        assert_eq!(sell_order_time, sell_fill["time"].as_u64().unwrap());
        let trade_params =
            |order_id: Option<u64>, from_id: Option<u64>| crate::exchange_api::TradeHistoryParams {
                symbol: "BTCUSDT".to_string(),
                order_id,
                from_id,
                start_time: None,
                end_time: None,
                limit: Some(100),
                cursor: None,
                before: None,
                user_id: Some(7),
            };
        let (filtered, _) = crate::exchange_api::trades_history_inner(
            &app,
            trade_params(Some(sell_fill["orderId"].as_u64().unwrap()), None),
            true,
        )
        .await
        .unwrap();
        assert_eq!(1, filtered.len());
        assert_eq!("perp-hist-sell", filtered[0]["clientOrderId"]);
        let (filtered, _) = crate::exchange_api::trades_history_inner(
            &app,
            trade_params(None, Some(sell_fill["tradeId"].as_u64().unwrap())),
            true,
        )
        .await
        .unwrap();
        assert!(
            filtered
                .iter()
                .all(|row| row["tradeId"].as_u64().unwrap()
                    >= sell_fill["tradeId"].as_u64().unwrap())
        );
        let (income, _) = crate::exchange_api::income_inner(
            &app,
            crate::exchange_api::IncomeParams {
                symbol: Some("BTCUSDT".to_string()),
                income_type: Some("REALIZED_PNL".to_string()),
                start_time: None,
                end_time: None,
                limit: Some(100),
                cursor: None,
                before: None,
                user_id: Some(7),
            },
        )
        .await
        .unwrap();
        assert!(
            income
                .iter()
                .any(|row| { row["incomeType"] == "REALIZED_PNL" && row["income"] == "10" }),
            "{income:?}"
        );
        let (commissions, _) = crate::exchange_api::income_inner(
            &app,
            crate::exchange_api::IncomeParams {
                symbol: Some("BTCUSDT".to_string()),
                income_type: Some("COMMISSION".to_string()),
                start_time: None,
                end_time: None,
                limit: Some(100),
                cursor: None,
                before: None,
                user_id: Some(7),
            },
        )
        .await
        .unwrap();
        assert!(commissions.is_empty(), "{commissions:?}");
    }

    // Perp mass-cancel is scoped to the requested symbol and side and leaves
    // the other resting side untouched.
    let scope_buy = crate::exchange_api::perp_place_inner(
        &app,
        PlaceParams {
            symbol: "BTCUSDT".to_string(),
            side: "BUY".to_string(),
            order_type: "LIMIT".to_string(),
            time_in_force: Some("GTC".to_string()),
            quantity: Some("1".to_string()),
            quote_order_qty: None,
            price: Some("80".to_string()),
            stop_price: None,
            reduce_only: None,
            iceberg_qty: None,
            new_client_order_id: Some("perp-scope-buy".to_string()),
            new_order_resp_type: Some("RESULT".to_string()),
            wait_ms: Some(2_000),
            good_till_date: None,
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    let scope_buy_sequence = scope_buy.order_id();
    let scope_sell = crate::exchange_api::perp_place_inner(
        &app,
        PlaceParams {
            symbol: "BTCUSDT".to_string(),
            side: "SELL".to_string(),
            order_type: "LIMIT".to_string(),
            time_in_force: Some("GTC".to_string()),
            quantity: Some("1".to_string()),
            quote_order_qty: None,
            price: Some("120".to_string()),
            stop_price: None,
            reduce_only: None,
            iceberg_qty: None,
            new_client_order_id: Some("perp-scope-sell".to_string()),
            new_order_resp_type: Some("RESULT".to_string()),
            wait_ms: Some(2_000),
            good_till_date: None,
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    let scope_sell_sequence = scope_sell.order_id();
    let scope_report = crate::exchange_api::perp_cancel_open_orders_inner(
        &app,
        crate::exchange_api::CancelAllOrdersParams {
            symbol: Some("BTCUSDT".to_string()),
            user_id: Some(7),
            side: Some("SELL".to_string()),
        },
    )
    .await
    .unwrap();
    assert!(
        scope_report["cancelled"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["orderId"].as_u64() == Some(scope_sell_sequence)),
        "{scope_report}"
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let orders = engine_orders(&engine_client).await;
        if !orders
            .iter()
            .any(|order| order.sequence == scope_sell_sequence)
        {
            assert!(
                orders
                    .iter()
                    .any(|order| order.sequence == scope_buy_sequence),
                "BUY order was cancelled by a SELL-side mass cancel"
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "perp scoped mass cancel did not reach the engine"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        -1102,
        crate::exchange_api::perp_cancel_open_orders_inner(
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
        crate::exchange_api::perp_cancel_open_orders_inner(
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
    let scope_buy_canceled = crate::exchange_api::perp_cancel_inner(
        &app,
        CancelParams {
            symbol: "BTCUSDT".to_string(),
            order_id: Some(scope_buy_sequence),
            orig_client_order_id: None,
            new_client_order_id: None,
            wait_ms: Some(2_000),
            user_id: Some(7),
        },
    )
    .await
    .unwrap();
    assert_eq!("CANCELED", scope_buy_canceled.status());

    let _ = dispatch_tx.send(());
    let _ = dispatch_task.await;

    // #63b regression: a timeout with the dispatcher stopped returns
    // PENDING_NEW, never REJECTED.
    let timeout_place = crate::exchange_api::perp_place_inner(
        &app,
        PlaceParams {
            symbol: "BTCUSDT".to_string(),
            side: "BUY".to_string(),
            order_type: "LIMIT".to_string(),
            time_in_force: Some("GTC".to_string()),
            quantity: Some("1".to_string()),
            quote_order_qty: None,
            price: Some("89".to_string()),
            stop_price: None,
            reduce_only: None,
            iceberg_qty: None,
            new_client_order_id: Some("perp-http-timeout".to_string()),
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
    assert!(serde_json::to_value(&timeout_place).unwrap()["fills"].is_array());

    // Inline perp batch placement writes one engine Batch and binds every
    // resting sequence through one ledger batch; inline cancel batch then
    // drives each engine cancel inline.
    let preexisting_sequences: std::collections::HashSet<u64> = engine_orders(&engine_client)
        .await
        .iter()
        .map(|order| order.sequence)
        .collect();
    let inline_app =
        DemoApp::new_with_config(inline_targets, OrderEntryMode::Inline, Duration::ZERO);
    let inline_batch = inline_app
        .place_batch(PlaceBatchTicket {
            orders: vec![
                PlaceTicket {
                    price: Some(Fixed::from_units(95)),
                    client_order_id: Some("perp-inline-batch-1".to_string()),
                    ..ticket("")
                },
                PlaceTicket {
                    price: Some(Fixed::from_units(96)),
                    client_order_id: Some("perp-inline-batch-2".to_string()),
                    ..ticket("")
                },
            ],
        })
        .await
        .unwrap();
    assert_eq!(2, inline_batch.results.len());
    let mut inline_ids = Vec::new();
    let mut inline_sequences = Vec::new();
    for item in &inline_batch.results {
        assert!(item.result.error.is_none(), "{:?}", item.result.error);
        assert_eq!(item.result.state.as_deref(), Some("open"));
        let sequence = item.result.sequence.expect("inline batch binds sequence");
        let intent_id: u128 = item.intent_id.parse().unwrap();
        let view = perp.order(intent_id).await.unwrap().unwrap();
        assert_eq!(view.order.state, PerpOrderState::Open);
        assert_eq!(view.order.engine_sequence, Some(sequence));
        inline_ids.push(intent_id);
        inline_sequences.push(sequence);
    }
    let orders = engine_orders(&engine_client).await;
    assert_eq!(preexisting_sequences.len() + 2, orders.len(), "{orders:?}");
    assert!(
        inline_sequences
            .iter()
            .all(|sequence| orders.iter().any(|order| order.sequence == *sequence))
    );
    let inline_cancels = inline_app
        .cancel_batch(BatchCancelTicket {
            orders: inline_sequences
                .iter()
                .enumerate()
                .map(|(index, sequence)| CancelTicket {
                    user_id: 7,
                    target: "btcusdt".to_string(),
                    side: OrderSide::Buy,
                    price: Fixed::from_units(95 + index as i128),
                    sequence: *sequence,
                    wait_ms: Some(500),
                })
                .collect(),
        })
        .await
        .unwrap();
    assert_eq!(2, inline_cancels.results.len());
    for item in &inline_cancels.results {
        assert!(item.result.error.is_none(), "{:?}", item.result.error);
    }
    for intent_id in &inline_ids {
        let view = perp.order(*intent_id).await.unwrap().unwrap();
        assert!(
            view.order.state.is_terminal(),
            "inline cancel left {:?}",
            view.order.state
        );
    }
    let remaining = engine_orders(&engine_client).await;
    assert_eq!(
        preexisting_sequences.len(),
        remaining.len(),
        "{remaining:?}"
    );
    assert!(
        remaining
            .iter()
            .all(|order| preexisting_sequences.contains(&order.sequence))
    );

    // #63k HTTP contract: registered routes parse Binance query parameters,
    // return cursor headers and the shared error envelope.
    let app_data = actix_web::web::Data::new(app);
    let app_http = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(app_data)
            .service(crate::exchange_api::perp_all_orders)
            .service(crate::exchange_api::perp_user_trades)
            .service(crate::exchange_api::perp_income)
            .service(crate::exchange_api::perp_position_risk)
            .service(crate::exchange_api::perp_open_orders)
            .service(crate::api::perp_account),
    )
    .await;
    let response = actix_web::test::call_service(
        &app_http,
        actix_web::test::TestRequest::get()
            .uri("/fapi/v1/allOrders?symbol=BTCUSDT&userId=7&limit=1")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    assert_eq!(
        "true",
        response
            .headers()
            .get("X-Has-More")
            .unwrap()
            .to_str()
            .unwrap()
    );
    let page: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(1, page.as_array().unwrap().len());
    let response = actix_web::test::call_service(
        &app_http,
        actix_web::test::TestRequest::get()
            .uri("/fapi/v1/userTrades?symbol=BTCUSDT&userId=7&limit=10")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let trades: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert!(
        trades
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["clientOrderId"] == "perp-hist-sell" && row["realizedPnl"] == "10")
    );
    let response = actix_web::test::call_service(
        &app_http,
        actix_web::test::TestRequest::get()
            .uri("/fapi/v1/income?symbol=BTCUSDT&userId=7&incomeType=REALIZED_PNL")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let income: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert!(
        income
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["income"] == "10")
    );
    let response = actix_web::test::call_service(
        &app_http,
        actix_web::test::TestRequest::get()
            .uri("/fapi/v1/positionRisk?symbol=BTCUSDT&userId=7")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let position_risk: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert!(position_risk.is_array(), "{position_risk}");
    let response = actix_web::test::call_service(
        &app_http,
        actix_web::test::TestRequest::get()
            .uri("/fapi/v1/openOrders?symbol=BTCUSDT-PERP&userId=7")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    assert!(
        response.headers().get("X-Desk-State-Version").is_some(),
        "openOrders exposes the snapshot cursor header"
    );
    let open_orders: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert!(open_orders.is_array(), "{open_orders}");
    let response = actix_web::test::call_service(
        &app_http,
        actix_web::test::TestRequest::get()
            .uri("/api/v1/perp/account?target=btcusdt&user_id=7")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let account_body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(account_body["instrument"], PERP_INSTRUMENT);
    assert!(account_body.get("node").is_none());
    assert!(account_body.get("book").is_none());
    assert!(account_body.get("backend").is_none());
    let response = actix_web::test::call_service(
        &app_http,
        actix_web::test::TestRequest::get()
            .uri("/fapi/v1/allOrders?symbol=NOPE&userId=7")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::BAD_REQUEST, response.status());
    let error: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(-1121, error["code"]);

    perp_api.shutdown().await;
    let _ = engine.shutdown().await;
    raft.shutdown().await.unwrap();
}

/// #64a regression: perp `/api/v1/state` must reflect an out-of-process
/// dispatcher bind, cancel and amend immediately (within the 1 s cache TTL),
/// and a direct ledger OCO conditional cancel must be visible on the very next
/// read even after the cache was warmed with both legs pending.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn perp_state_cache_follows_out_of_process_dispatcher_and_oco_cancel() {
    const TEST_ENGINE_ADDR: &str = "127.0.0.1:24993";
    let perp_dir = unique_dir("freshness-ledger");
    let engine_dir = unique_dir("freshness-engine");
    std::fs::create_dir_all(&perp_dir).unwrap();
    std::fs::create_dir_all(&engine_dir).unwrap();

    let log =
        PerpLogStore::open_with_segment_size_and_sync(perp_dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = PerpStateMachine::open(perp_dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "bff-perp-state-freshness".to_string(),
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
        TEST_ENGINE_ADDR.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_dir).with_instance_prefix("bff-perp-state-freshness"),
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

    let target = TargetSpec {
        id: "btcusdt".to_string(),
        label: "BTC/USDT".to_string(),
        engine: TEST_ENGINE_ADDR.to_string(),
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
    let app = DemoApp::new_with_config(vec![target], OrderEntryMode::Auto, Duration::ZERO);

    // 1. Place with the dispatcher stopped: the intent is pending and the
    // state cache is warmed with an empty perp book.
    let mut first_ticket = ticket("perp-fresh-1");
    first_ticket.wait_ms = Some(0);
    let pending = match app.place(first_ticket).await.unwrap() {
        PlaceOutcome::Pending(pending) => pending,
        PlaceOutcome::Accepted(_) => panic!("no perp dispatcher is running yet"),
    };
    let first_intent: u128 = pending.intent_id.parse().unwrap();
    let warm_empty = app.state("btcusdt", 10, Some(7), false).await.unwrap();
    assert!(warm_empty.orders.items.is_empty());
    let warm_empty_version = warm_empty.state_version;

    // 2. Start the dispatcher (delayed bind). As soon as the intent binds, a
    // non-fresh state read must reflect the new order inside the TTL.
    let mut dispatcher = PerpDispatcher::new(
        PerpLedgerClient::connect_lazy_uri(&perp_api.addr.to_string()).unwrap(),
        BTreeMap::from([(
            PERP_TARGET,
            EngineTarget {
                http_addr: TEST_ENGINE_ADDR.to_string(),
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
    let first_sequence = wait_for_open(&app, first_intent).await;
    let after_bind = app.state("btcusdt", 10, Some(7), false).await.unwrap();
    let bound_entry = after_bind
        .orders
        .items
        .iter()
        .find(|entry| entry.order.sequence == first_sequence)
        .unwrap_or_else(|| {
            panic!(
                "cached perp state hid the dispatcher-bound order: sequences={:?} version={:?}",
                after_bind
                    .orders
                    .items
                    .iter()
                    .map(|entry| entry.order.sequence)
                    .collect::<Vec<_>>(),
                after_bind.state_version
            )
        });
    assert!(
        bound_entry.economics.is_some(),
        "dispatcher-bound perp order lost its ledger-projected economics"
    );
    assert_ne!(after_bind.state_version, warm_empty_version);
    let after_bind_fresh = app
        .state_with_fresh("btcusdt", 10, Some(7), false, true)
        .await
        .unwrap();
    assert_eq!(after_bind_fresh.orders.items.len(), 1);
    assert_eq!(after_bind_fresh.state_version, after_bind.state_version);

    // 3. Warm the cache again, then cancel through the ledger directly. The
    // next cached-TTL state read must be empty.
    let warm_open = app.state("btcusdt", 10, Some(7), false).await.unwrap();
    assert_eq!(warm_open.orders.items.len(), 1);
    assert!(
        perp.submit(&PerpCommand::CancelPerpIntent {
            order_id: first_intent
        })
        .await
        .unwrap()
        .is_ok()
    );
    let cancel_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let orders = engine_orders(&engine_client).await;
        let view = perp.order(first_intent).await.unwrap().unwrap();
        if orders.is_empty() && view.order.state.is_terminal() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < cancel_deadline,
            "out-of-process perp cancel did not settle: {view:?} orders={orders:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let after_cancel = app.state("btcusdt", 10, Some(7), false).await.unwrap();
    assert!(
        after_cancel.orders.items.is_empty(),
        "cached perp state hid the out-of-process cancel: sequences={:?} version={:?}",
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
    let mut second_ticket = ticket("perp-fresh-2");
    second_ticket.wait_ms = Some(0);
    let second_pending = match app.place(second_ticket).await.unwrap() {
        PlaceOutcome::Pending(pending) => pending,
        PlaceOutcome::Accepted(_) => panic!("ledger-only placement must be pending"),
    };
    let second_intent: u128 = second_pending.intent_id.parse().unwrap();
    let second_sequence = wait_for_open(&app, second_intent).await;
    let warm_second = app.state("btcusdt", 10, Some(7), false).await.unwrap();
    assert!(
        warm_second
            .orders
            .items
            .iter()
            .any(|entry| entry.order.sequence == second_sequence)
    );
    let second_view = perp.order(second_intent).await.unwrap().unwrap();
    assert!(
        perp.submit(&PerpCommand::AmendPerpIntent {
            order_id: second_intent,
            new_price: Fixed::from_units(99),
            new_volume: Fixed::from_units(1),
            new_hold_amount: second_view.order.hold_amount,
        })
        .await
        .unwrap()
        .is_ok()
    );
    let amend_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let amended_sequence = loop {
        let orders = engine_orders(&engine_client).await;
        if let Some(order) = orders
            .iter()
            .find(|order| order.price == Fixed::from_units(99))
        {
            break order.sequence;
        }
        assert!(
            tokio::time::Instant::now() < amend_deadline,
            "out-of-process perp amend did not reach the engine: orders={orders:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    let after_amend = app.state("btcusdt", 10, Some(7), false).await.unwrap();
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
                "cached perp state hid the out-of-process amend: seq={amended_sequence} sequences={sequences:?} version={:?}",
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

    // 5. OCO pair: place both conditional legs, warm the cache, cancel both
    // through the ledger directly, and read immediately. Both legs must be
    // cancelled on the first non-fresh read.
    let mut conditionals = Vec::new();
    for (index, kind, trigger) in [
        (1, "take_profit", Fixed::from_units(105)),
        (2, "stop_loss", Fixed::from_units(95)),
    ] {
        let conditional = app
            .place_conditional(ConditionalTicket {
                user_id: 7,
                target: "btcusdt".to_string(),
                side: OrderSide::Sell,
                leverage: Some(10),
                order_type: OrderType::Limit,
                tif: "GTC".to_string(),
                price: Fixed::from_units(100),
                volume: Fixed::from_units(1),
                trigger_price: trigger,
                trigger_kind: kind.to_string(),
                reduce_only: true,
                maker_fee_rate: Fixed::ZERO,
                taker_fee_rate: Fixed::ZERO,
                client_order_id: Some(format!("perp-oco-{index}")),
            })
            .await
            .unwrap();
        conditionals.push((
            conditional.order_id.clone(),
            conditional.order_id.parse::<u128>().unwrap(),
        ));
    }
    let warm_oco = app
        .state("btcusdt", 10, Some(7), false)
        .await
        .unwrap()
        .perp
        .expect("perp state");
    assert_eq!(
        warm_oco
            .conditionals
            .iter()
            .filter(|entry| entry.state == "pending")
            .count(),
        2
    );
    for (_, order_id) in &conditionals {
        assert!(
            perp.submit(&PerpCommand::CancelPerpConditional {
                order_id: *order_id
            })
            .await
            .unwrap()
            .is_ok()
        );
    }
    let after_oco = app
        .state("btcusdt", 10, Some(7), false)
        .await
        .unwrap()
        .perp
        .expect("perp state");
    for (id, _) in &conditionals {
        let row = after_oco
            .conditionals
            .iter()
            .find(|entry| entry.id == *id)
            .unwrap_or_else(|| panic!("cancelled OCO leg {id} disappeared from state"));
        assert_eq!(row.state, "cancelled", "OCO leg {id} stayed pending");
    }
    assert!(after_oco.seq >= warm_oco.seq);

    let _ = dispatch_tx.send(());
    dispatch_task.await.unwrap();
    engine.shutdown().await.unwrap();
    perp_api.shutdown().await;
    raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(perp_dir);
    let _ = std::fs::remove_dir_all(engine_dir);
}
