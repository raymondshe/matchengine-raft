//! End-to-end acceptance for the options BFF (#49a/#49b).
//!
//! A real options ledger, options dispatcher, options ingestor and match engine
//! back the BFF. The test places native `/options/v1` intents, follows the
//! durable status, checks premium/IM accounting, proves a rejected amend keeps
//! its hold, and drives the signed Binance-compatible `/eapi/v1` order,
//! account, position and exchangeInfo routes.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use actix_web::web;
use hmac::Hmac;
use hmac::Mac;
use matchengine_options_ledger::OptionCommand;
use matchengine_options_ledger::OptionLogStore;
use matchengine_options_ledger::OptionRaft;
use matchengine_options_ledger::OptionStateMachine;
use matchengine_options_ledger::client::OptionLedgerClient;
use matchengine_options_ledger::dispatch::EngineTarget;
use matchengine_options_ledger::dispatch::OptionDispatcher;
use matchengine_options_ledger::ingest::EngineEvents;
use matchengine_options_ledger::ingest::OptionIngestor;
use matchengine_options_ledger::network::NoopNetworkFactory;
use matchengine_options_ledger::types::ExerciseStyle;
use matchengine_options_ledger::types::OptionContractSpec;
use matchengine_options_ledger::types::OptionMark;
use matchengine_options_ledger::types::OptionRight;
use matchengine_options_ledger::types::OptionRiskCheckpoint;
use matchengine_options_ledger::types::OptionRiskPolicy;
use matchengine_options_ledger::types::SettlementStyle;
use matchengine_options_ledger::types::asset_id;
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
use matchengine_raft::order_book::TimeInForce;
use matchengine_raft::order_book::VolumeUnit;
use openraft::async_runtime::WatchReceiver;
use sha2::Sha256;

use crate::eapi::OptionsApiState;
use crate::freeze::Product;
use crate::state::DemoApp;
use crate::state::OrderEntryMode;
use crate::state::TargetSpec;

const ENGINE_ADDR: &str = "127.0.0.1:24997";
const ENGINE_ID: u64 = 1;
const TARGET: u64 = 1;
const CONTRACT: u32 = 1;
const SYMBOL: u32 = 1;
const NOW: u64 = 1_799_998_500_000;

type HmacSha256 = Hmac<Sha256>;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-bff-options-{label}-{}-{nanos}-{counter}",
        std::process::id()
    ))
}

async fn wait_options_leader(raft: &OptionRaft) {
    for _ in 0..200 {
        if raft.metrics().borrow_watched().current_leader == Some(1) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("options ledger did not elect itself");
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

fn contract(quote: u32) -> OptionContractSpec {
    OptionContractSpec {
        contract_id: CONTRACT,
        target: TARGET,
        symbol_id: SYMBOL,
        underlying_id: asset_id("QQQ"),
        contract_multiplier: Fixed::from_units(100),
        quote_asset: quote,
        settlement_asset: quote,
        premium_asset: quote,
        expiry_ts: 1_800_000_000_000,
        last_trade_ts: 1_799_999_000_000,
        settlement_ts: 1_800_000_100_000,
        strike: Fixed::from_units(500),
        right: OptionRight::Call,
        exercise_style: ExerciseStyle::European,
        settlement_style: SettlementStyle::Cash,
        price_tick: Fixed::from_units(1) / Fixed::from_units(100),
        qty_step: Fixed::from_units(1),
        min_order: Fixed::from_units(1),
        max_order: Fixed::from_units(1_000),
        max_position: Fixed::from_units(1_000),
        max_exercise: Fixed::from_units(1_000),
        status: matchengine_options_ledger::types::ContractStatus::Trading,
        auto_exercise: true,
        price_band_bps: 500,
        max_leverage: 5,
        margin_tiers: Vec::new(),
        maker_fee_rate: Fixed::ZERO,
        taker_fee_rate: Fixed::ZERO,
        exercise_fee_rate: Fixed::ZERO,
        settlement_fee_rate: Fixed::ZERO,
        insurance_pool: 1,
    }
}

fn policy() -> OptionRiskPolicy {
    OptionRiskPolicy {
        underlying_id: asset_id("QQQ"),
        max_leverage_standard: 5,
        max_leverage_market_maker: 8,
        im_floor_rate: Fixed::from_units(5) / Fixed::from_units(100),
        mm_floor_rate: Fixed::from_units(3) / Fixed::from_units(100),
        im_buffer: Fixed::from_units(1),
        mm_buffer: Fixed::from_units(1),
        max_short_notional_per_account: Fixed::ZERO,
        max_short_contracts_per_contract: Fixed::ZERO,
        max_open_interest_per_contract: Fixed::ZERO,
        close_only_health: Fixed::from_units(5) / Fixed::from_units(10),
        liquidation_health: Fixed::from_units(2) / Fixed::from_units(10),
        liquidation_penalty: Fixed::ZERO,
        max_risk_age_ms: 5_000,
    }
}

fn checkpoint() -> OptionRiskCheckpoint {
    OptionRiskCheckpoint {
        underlying_id: asset_id("QQQ"),
        underlying_price: Fixed::from_units(500),
        epoch: 1,
        ts_ms: match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(duration) => duration.as_millis() as u64,
            Err(_) => NOW,
        },
        marks: vec![OptionMark {
            contract: CONTRACT,
            mark: Fixed::from_units(100),
            iv: Fixed::from_units(2) / Fixed::from_units(10),
            stress_im_per_contract: Fixed::from_units(5_000),
            stress_mm_per_contract: Fixed::from_units(3_000),
        }],
    }
}

fn target(ledger_addr: String) -> TargetSpec {
    TargetSpec {
        id: "qqq-options".to_string(),
        label: "QQQ Options".to_string(),
        engine: ENGINE_ADDR.to_string(),
        engine_id: ENGINE_ID,
        product: Product::Options,
        phase: String::new(),
        chain_revision: 0,
        group: String::new(),
        engine_members: Vec::new(),
        ledger_addr: None,
        ledger_target: None,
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
        options_ledger_addr: Some(ledger_addr),
        options_contract: Some(CONTRACT),
        options_target: Some(TARGET),
        options_pricer_addr: None,
        market_data_addr: None,
        market_data_symbol: None,
        options_underlying: Some("QQQ".to_string()),
        options_expiry_ts: Some(1_800_000_000_000),
        options_strike: Some("500".to_string()),
        options_right: Some("call".to_string()),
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
    }
}

async fn wait_for<F, Fut>(label: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if check().await {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {label}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn sign(secret: &str, query: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(query.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

fn signed(secret: &str, params: &str) -> String {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let query = format!("timestamp={timestamp}&recvWindow=5000&{params}");
    let signature = sign(secret, &query);
    format!("{query}&signature={signature}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn options_bff_native_and_binance_surfaces_round_trip() {
    let options_dir = unique_dir("ledger");
    let engine_dir = unique_dir("engine");
    std::fs::create_dir_all(&options_dir).unwrap();
    std::fs::create_dir_all(&engine_dir).unwrap();

    let log =
        OptionLogStore::open_with_segment_size_and_sync(options_dir.join("log"), 1 << 20, true)
            .unwrap();
    let state_machine = OptionStateMachine::open(options_dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "bff-options".to_string(),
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
    raft.initialize(BTreeMap::from([(1, openraft::BasicNode::new("options-1"))]))
        .await
        .unwrap();
    wait_options_leader(&raft).await;
    let options_api = matchengine_options_ledger::api::spawn(raft.clone(), state_machine.clone())
        .await
        .unwrap();
    let option = OptionLedgerClient::connect_lazy_uri(&options_api.addr.to_string()).unwrap();

    let symbol = SymbolConfig::new(SYMBOL, 2, 0)
        .unwrap()
        .with_fee_asset_policy(FeeAssetPolicy::Quote);
    let quote = asset_id(&symbol.quote_asset.code);
    assert!(
        option
            .submit(&OptionCommand::ConfigureContract {
                spec: contract(quote)
            })
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        option
            .submit(&OptionCommand::SetRiskPolicy { policy: policy() })
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        option
            .submit(&OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            })
            .await
            .unwrap()
            .is_ok()
    );
    for (user, transfer) in [(7, 1), (8, 2)] {
        assert!(
            option
                .submit(&OptionCommand::CreditCollateral {
                    transfer_id: transfer,
                    user,
                    asset: quote,
                    amount: Fixed::from_units(100_000),
                })
                .await
                .unwrap()
                .is_ok()
        );
    }

    let engine = build_match_engine_node(
        ENGINE_ID,
        ENGINE_ADDR.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_dir).with_instance_prefix("bff-options"),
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

    let events = EngineEvents::connect(ENGINE_ADDR).unwrap();
    let mut ingestor = OptionIngestor::new(
        OptionLedgerClient::connect_lazy_uri(&options_api.addr.to_string()).unwrap(),
        events,
        TARGET,
        ENGINE_ID,
        500,
        Duration::from_millis(25),
    );
    ingestor.start(true).await.unwrap();
    let (ingest_tx, ingest_rx) = tokio::sync::oneshot::channel::<()>();
    let ingest_task = tokio::spawn(async move {
        ingestor
            .run_until(async {
                let _ = ingest_rx.await;
            })
            .await;
    });
    let dispatcher_ledger =
        OptionLedgerClient::connect_lazy_uri(&options_api.addr.to_string()).unwrap();
    let mut dispatcher = OptionDispatcher::new(
        dispatcher_ledger,
        HashMap::from([(
            TARGET,
            EngineTarget {
                http_addr: ENGINE_ADDR.to_string(),
                engine_id: ENGINE_ID,
            },
        )]),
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

    let demo = DemoApp::new_with_config(
        vec![target(options_api.addr.to_string())],
        OrderEntryMode::Ledger,
        Duration::ZERO,
    );
    let api_state = OptionsApiState::new(
        &["7=bff-secret".to_string(), "8=bff-mm-secret:mm".to_string()],
        false,
    )
    .unwrap();
    let app = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(web::Data::new(demo))
            .app_data(web::Data::new(api_state))
            .service(crate::options_api::place_handler)
            .service(crate::options_api::order_handler)
            .service(crate::options_api::state_handler)
            .service(crate::options_api::overview_handler)
            .service(crate::options_api::positions_handler)
            .service(crate::options_api::margin_handler)
            .service(crate::options_api::account_handler)
            .service(crate::options_api::cancel_handler)
            .service(crate::options_api::cancel_batch_handler)
            .service(crate::options_api::amend_handler)
            .service(crate::options_api::contract_handler)
            .service(crate::options_api::contracts_handler)
            .service(crate::options_api::chain_handler)
            .service(crate::options_api::mark_handler)
            .service(crate::options_api::orders_handler)
            .service(crate::options_api::settlement_handler)
            .service(crate::options_api::margin_quote_handler)
            .service(crate::options_api::cancel_all_handler)
            .service(crate::options_api::delete_orders_handler)
            .service(crate::api::backends)
            .service(crate::api::public_backends)
            .service(crate::api::state)
            .service(crate::api::wallet_transfer)
            .service(crate::eapi::exchange_info_handler)
            .service(crate::eapi::place_order)
            .service(crate::eapi::query_order)
            .service(crate::eapi::cancel_order)
            .service(crate::eapi::open_orders)
            .service(crate::eapi::history_orders)
            .service(crate::eapi::batch_orders)
            .service(crate::eapi::batch_cancel)
            .service(crate::eapi::all_open_orders)
            .service(crate::eapi::all_open_orders_by_underlying)
            .service(crate::eapi::open_interest)
            .service(crate::eapi::margin_account)
            .service(crate::eapi::position_handler)
            .service(crate::eapi::user_trades)
            .service(crate::eapi::commission)
            .service(crate::eapi::bill_handler)
            .service(crate::eapi::exercise_record)
            .service(crate::eapi::depth_handler)
            .service(crate::eapi::trades_handler)
            .service(crate::eapi::historical_trades_handler)
            .service(crate::eapi::ticker_handler)
            .service(crate::eapi::mark_handler)
            .service(crate::eapi::klines_handler)
            .service(crate::eapi::index_handler)
            .service(crate::eapi::time)
            .service(crate::eapi::create_listen_key)
            .service(crate::eapi::keepalive_listen_key)
            .service(crate::eapi::close_listen_key)
            .service(crate::eapi::ping),
    )
    .await;
    let contract_symbol = crate::options_flow::option_symbol_parts(
        "QQQ",
        1_800_000_000_000,
        Fixed::from_units(500),
        OptionRight::Call,
    );

    // -- Native BFF placement ------------------------------------------------
    let sell = serde_json::json!({
        "user_id": 8,
        "side": "sell",
        "price": "100",
        "volume": "1",
        "client_order_id": "bff-sell-1"
    });
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/options/v1/orders")
            .set_json(sell)
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::ACCEPTED, response.status());
    let body: serde_json::Value = actix_web::test::read_body_json(response).await;
    let sell_id: u128 = body["order_id"].as_str().unwrap().parse().unwrap();
    assert_eq!("pending_submit", body["state"]);

    wait_for("sell bind", || async {
        option
            .order(sell_id)
            .await
            .unwrap()
            .is_some_and(|view| view.order.engine_sequence.is_some())
    })
    .await;

    let buy = serde_json::json!({
        "user_id": 7,
        "side": "buy",
        "price": "100",
        "volume": "1",
        "client_order_id": "bff-buy-1"
    });
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/options/v1/orders")
            .set_json(buy)
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::ACCEPTED, response.status());
    let body: serde_json::Value = actix_web::test::read_body_json(response).await;
    let buy_id: u128 = body["order_id"].as_str().unwrap().parse().unwrap();
    wait_for("buy bind and fill", || async {
        option
            .order(buy_id)
            .await
            .unwrap()
            .is_some_and(|view| view.order.filled_volume == Fixed::from_units(1))
    })
    .await;

    wait_for("positions", || async {
        let long = option.position(7, CONTRACT).await.unwrap();
        let short = option.position(8, CONTRACT).await.unwrap();
        long.is_some_and(|view| view.position.size == Fixed::from_units(1))
            && short.is_some_and(|view| view.position.size == Fixed::from_units(-1))
    })
    .await;

    // Premium is paid in full; the writer posts stress IM.
    assert_eq!(
        Fixed::from_units(90_000),
        option.account(7, quote).await.unwrap().available
    );
    assert_eq!(
        Fixed::from_units(100_000),
        option.account(8, quote).await.unwrap().available
    );
    assert_eq!(
        Fixed::from_units(10_000),
        option.account(8, quote).await.unwrap().held
    );

    // BFF state/positions read the same ledger view.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/positions?user_id=7")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let positions: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(1, positions.as_array().unwrap().len());
    assert_eq!("1", positions[0]["position"]["size"]);

    // -- Native terminal-facing reads ---------------------------------------
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/contract?target=qqq-options")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let contract_body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(contract_body["contractId"], CONTRACT);
    // #63g canonical identity/precision/terms metadata alongside the aliases.
    assert_eq!(contract_body["symbol"], contract_symbol);
    assert_eq!(contract_body["targetId"], "qqq-options");
    assert_eq!(contract_body["marketDataSymbol"], "qqq-options");
    assert_eq!(contract_body["priceTick"], "0.01");
    assert_eq!(contract_body["priceDecimals"], 2);
    assert_eq!(contract_body["quantityStep"], "1");
    assert_eq!(contract_body["quantityDecimals"], 0);
    assert_eq!(contract_body["quoteDecimals"], 2);
    assert_eq!(contract_body["stepSize"], "1");
    assert_eq!(contract_body["underlying"], "QQQUSD");
    assert_eq!(contract_body["underlyingCode"], "QQQ");
    assert_eq!(contract_body["expiryDate"], 1_800_000_000_000u64);
    assert_eq!(contract_body["strikePrice"], "500");
    assert_eq!(contract_body["side"], "CALL");
    assert_eq!(contract_body["multiplier"], "100");
    // #63h explicit trading status, expiry/cutoff timestamps and step alias.
    assert_eq!(contract_body["tradingStatus"], "TRADING");
    assert_eq!(contract_body["lastTradeTs"], 1_799_999_000_000u64);
    assert_eq!(contract_body["settlementTs"], 1_800_000_100_000u64);
    assert_eq!(contract_body["cutoffTime"], 1_799_999_000_000u64);

    // The terminal addresses the contract by its public symbol; the internal
    // target id still works for operator scripts.
    // Retained contract metadata is addressable by underlying for historical
    // labels, including contracts without a current target.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/contracts?underlying=QQQ")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let contracts: serde_json::Value = actix_web::test::read_body_json(response).await;
    let contract_rows = contracts.as_array().unwrap();
    assert_eq!(contract_rows.len(), 1);
    assert_eq!(contract_rows[0]["contractId"], CONTRACT);
    assert_eq!(contract_rows[0]["symbol"], contract_symbol);
    assert_eq!(contract_rows[0]["strike"], "500");
    assert_eq!(contract_rows[0]["right"], "call");
    assert_eq!(contract_rows[0]["status"], "trading");

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/options/v1/contract?symbol={contract_symbol}"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let symbol_contract: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(symbol_contract["symbol"], contract_symbol);
    assert_eq!(symbol_contract["contractId"], CONTRACT);
    assert_eq!(symbol_contract["targetId"], "qqq-options");
    assert_eq!(symbol_contract["marketDataSymbol"], "qqq-options");

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/chain?target=qqq-options&limit=10&right=call")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let etag = response
        .headers()
        .get("ETag")
        .expect("chain ETag")
        .to_str()
        .unwrap()
        .to_string();
    assert!(etag.starts_with('"') && etag.ends_with('"'));
    let chain_body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(chain_body["contracts"].as_array().unwrap().len(), 1);
    assert_eq!(chain_body["contracts"][0]["contract"], CONTRACT);
    assert_eq!(chain_body["underlying"], "QQQUSD");
    assert_eq!(chain_body["revision"], 0);
    assert!(chain_body["updatedSince"].as_u64().is_some());
    assert_eq!(chain_body["contracts"][0]["contractId"], CONTRACT);
    assert_eq!(chain_body["contracts"][0]["symbol"], contract_symbol);
    assert_eq!(chain_body["contracts"][0]["targetId"], "qqq-options");
    assert_eq!(
        chain_body["contracts"][0]["marketDataSymbol"],
        "qqq-options"
    );
    // #63h chain rows carry status, expiry/cutoff and precision metadata.
    let row = &chain_body["contracts"][0];
    assert_eq!(row["tradingStatus"], "TRADING");
    assert_eq!(row["expiryDate"], 1_800_000_000_000u64);
    assert_eq!(row["lastTradeTs"], 1_799_999_000_000u64);
    assert_eq!(row["settlementTs"], 1_800_000_100_000u64);
    assert_eq!(row["cutoffTime"], 1_799_999_000_000u64);
    assert_eq!(row["priceTick"], "0.01");
    assert_eq!(row["stepSize"], "1");
    assert_eq!(row["quantityStep"], "1");
    assert_eq!(row["priceDecimals"], 2);
    assert_eq!(row["quantityDecimals"], 0);
    assert_eq!(row["multiplier"], "100");

    // Conditional chain GET returns 304 for the same ETag (#63h).
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/chain?target=qqq-options&limit=10&right=call")
            .insert_header(("If-None-Match", etag.clone()))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::NOT_MODIFIED, response.status());
    assert_eq!(
        response.headers().get("ETag").unwrap().to_str().unwrap(),
        etag
    );

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/mark?target=qqq-options")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let mark_body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(mark_body["markPrice"], "100");
    assert_eq!(mark_body["targetId"], "qqq-options");
    assert_eq!(mark_body["contractId"], CONTRACT);
    assert_eq!(mark_body["marketDataSymbol"], "qqq-options");
    assert_eq!(mark_body["priceTick"], "0.01");
    assert_eq!(mark_body["quantityStep"], "1");
    assert_eq!(mark_body["tradingStatus"], "TRADING");
    assert_eq!(mark_body["cutoffTime"], 1_799_999_000_000u64);

    // #63g: /demo/api/backends and /demo/api/state publish the same canonical
    // symbol/feed identity, terms and camelCase precision metadata (with the
    // legacy snake_case fields kept as aliases).
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/demo/api/backends")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let backends: serde_json::Value = actix_web::test::read_body_json(response).await;
    let options_backend = &backends["options"];
    assert_eq!(options_backend["id"], contract_symbol);
    assert_eq!(options_backend["symbol"], contract_symbol);
    assert_eq!(options_backend["targetId"], "qqq-options");
    assert_eq!(options_backend["label"], contract_symbol);
    assert_eq!(options_backend["contractId"], CONTRACT);
    assert_eq!(options_backend["marketDataSymbol"], "qqq-options");
    assert_eq!(options_backend["market_data_symbol"], "qqq-options");
    assert_eq!(options_backend["priceTick"], "0.01");
    assert_eq!(options_backend["price_tick"], "0.01");
    assert_eq!(options_backend["priceDecimals"], 2);
    assert_eq!(options_backend["quantityStep"], "1");
    assert_eq!(options_backend["quantityDecimals"], 0);
    assert_eq!(options_backend["quoteDecimals"], 2);
    assert_eq!(options_backend["underlying"], "QQQUSD");
    assert_eq!(options_backend["underlyingCode"], "QQQ");
    assert_eq!(options_backend["options_underlying"], "QQQ");
    assert_eq!(options_backend["expiryDate"], 1_800_000_000_000u64);
    assert_eq!(options_backend["strikePrice"], "500");
    assert_eq!(options_backend["side"], "CALL");
    assert_eq!(options_backend["multiplier"], "100");
    // #63h explicit status/expiry/cutoff/stepSize metadata.
    assert_eq!(options_backend["tradingStatus"], "TRADING");
    assert_eq!(options_backend["lastTradeTs"], 1_799_999_000_000u64);
    assert_eq!(options_backend["settlementTs"], 1_800_000_100_000u64);
    assert_eq!(options_backend["cutoffTime"], 1_799_999_000_000u64);
    assert_eq!(options_backend["stepSize"], "1");
    assert_eq!(backends["targets"][0]["symbol"], contract_symbol);
    assert_eq!(backends["targets"][0]["targetId"], "qqq-options");

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!(
                "/demo/api/state?target={contract_symbol}&user_id=7&include_backends=false"
            ))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let demo_state: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(demo_state["target"], contract_symbol);
    assert_eq!(demo_state["targetId"], "qqq-options");
    assert_eq!(demo_state["backend"]["symbol"], contract_symbol);
    assert_eq!(demo_state["backend"]["targetId"], "qqq-options");
    assert_eq!(demo_state["backend"]["contractId"], CONTRACT);
    assert_eq!(demo_state["backend"]["marketDataSymbol"], "qqq-options");
    assert_eq!(demo_state["backend"]["priceTick"], "0.01");
    assert!(demo_state.get("backends").is_none());

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!(
                "/demo/api/state?target={contract_symbol}&user_id=7"
            ))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let demo_state: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(demo_state["backends"]["options"]["symbol"], contract_symbol);
    assert_eq!(
        demo_state["backends"]["options"]["marketDataSymbol"],
        "qqq-options"
    );

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/account?target=qqq-options&user_id=7&asset=USD")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let account_body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(account_body["account"]["available"], "90000");

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/margin/quote?target=qqq-options&user_id=8&side=sell&price=100&volume=1&reduce_only=false&margin_mode=standard&leverage=5")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let margin_quote: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(margin_quote["required_hold"], "10000");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/margin/quote?target=qqq-options&user_id=8&side=sell&price=100.001&volume=1&reduce_only=false&margin_mode=standard&leverage=5")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::BAD_REQUEST, response.status());

    // TERM-002/#60b: a quote stays valid across >2 s of 1 Hz checkpoint
    // epochs (the old exact-epoch rule rejected any human-paced click).
    let old_epoch = margin_quote["risk_epoch"]
        .as_u64()
        .expect("quote risk epoch");
    let old_max_im = margin_quote["required_hold"]
        .as_str()
        .expect("quote required hold")
        .to_string();
    let updater = OptionLedgerClient::connect_lazy_uri(&options_api.addr.to_string()).unwrap();
    for lag in [1u64, 2u64] {
        tokio::time::sleep(Duration::from_millis(1_000)).await;
        let mut advanced = checkpoint();
        advanced.epoch = old_epoch + lag;
        advanced.ts_ms = crate::options_flow::now_ms();
        assert!(
            updater
                .submit(&OptionCommand::SetRiskCheckpoint {
                    checkpoint: advanced
                })
                .await
                .unwrap()
                .is_ok()
        );
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let quote_after_wait = serde_json::json!({
        "user_id": 8,
        "side": "sell",
        "price": "100",
        "volume": "1",
        "leverage": 5,
        "expected_risk_epoch": old_epoch,
        "max_initial_margin": old_max_im,
        "client_order_id": "bff-quote-window"
    });
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/options/v1/orders")
            .set_json(quote_after_wait)
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::ACCEPTED, response.status());
    let quote_window_body: serde_json::Value = actix_web::test::read_body_json(response).await;
    let window_id: u128 = quote_window_body["order_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    wait_for("quote-window bind", || async {
        option
            .order(window_id)
            .await
            .unwrap()
            .is_some_and(|view| view.order.engine_sequence.is_some())
    })
    .await;
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::delete()
            .uri(&format!("/options/v1/orders/{window_id}"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::ACCEPTED, response.status());
    wait_for("quote-window cancel", || async {
        option.order(window_id).await.unwrap().is_some_and(|view| {
            view.order.state == matchengine_options_ledger::types::OrderState::Cancelled
        })
    })
    .await;

    // A genuinely stale/future quote still fails with the typed error the
    // terminal retries/refreshes on.
    let future_quote = serde_json::json!({
        "user_id": 8,
        "side": "sell",
        "price": "100",
        "volume": "1",
        "leverage": 5,
        "expected_risk_epoch": old_epoch + 10,
        "max_initial_margin": "10000",
        "client_order_id": "bff-quote-future"
    });
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/options/v1/orders")
            .set_json(future_quote)
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::BAD_REQUEST, response.status());
    let rejected: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(rejected["error"]["kind"], "options_stale_risk");
    assert!(
        rejected["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("stale_risk"))
    );

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/orders?target=qqq-options&user_id=7&open=false&limit=20")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let orders_body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert!(!orders_body.as_array().unwrap().is_empty());

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/options/v1/orders/{buy_id}?target=qqq-options"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let order_body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!("QQQ-270115-500-C", order_body["symbol"]);
    assert_eq!("QQQ-270115-500-C", order_body["order"]["symbol"]);
    assert_eq!(1_800_000_000_000u64, order_body["expiryTs"]);
    assert_eq!("trading", order_body["contractStatus"]);

    // A stale/removed symbol on the query must not hide an order that exists
    // on the shared options ledger; the response carries its own historical
    // symbol/expiry metadata.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!(
                "/options/v1/orders/{buy_id}?symbol=QQQ-261216-680-P"
            ))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let stale_symbol_body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!("QQQ-270115-500-C", stale_symbol_body["symbol"]);
    assert_eq!("QQQ-270115-500-C", stale_symbol_body["order"]["symbol"]);

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/orders?target=qqq-options&user_id=7&open=false&limit=20")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let list_body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!("QQQ-270115-500-C", list_body[0]["symbol"]);
    assert_eq!(1_800_000_000_000u64, list_body[0]["expiryTs"]);

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/settlement?target=qqq-options&user_id=7")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let settlement_body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert!(settlement_body.get("settlement").is_some());

    // -- Rejected amend keeps its hold --------------------------------------
    let resting = serde_json::json!({
        "user_id": 7,
        "side": "buy",
        "price": "50",
        "volume": "1",
        "client_order_id": "bff-resting-1"
    });
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/options/v1/orders")
            .set_json(resting)
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::ACCEPTED, response.status());
    let body: serde_json::Value = actix_web::test::read_body_json(response).await;
    let resting_id: u128 = body["order_id"].as_str().unwrap().parse().unwrap();
    wait_for("resting bind", || async {
        option
            .order(resting_id)
            .await
            .unwrap()
            .is_some_and(|view| view.order.engine_sequence.is_some())
    })
    .await;
    let held_before = option.account(7, quote).await.unwrap().held;
    assert_eq!(Fixed::from_units(5_000), held_before);

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri(&format!("/options/v1/orders/{resting_id}/amend"))
            .set_json(serde_json::json!({"price": "1000", "volume": "1"}))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::BAD_REQUEST, response.status());
    assert_eq!(held_before, option.account(7, quote).await.unwrap().held);
    assert_eq!(
        option.order(resting_id).await.unwrap().unwrap().order.price,
        Fixed::from_units(50)
    );

    // #63b: an amend with wait_ms resolves synchronously to the new terms and
    // explicit NEW lifecycle instead of staying pending.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri(&format!(
                "/options/v1/orders/{resting_id}/amend?wait_ms=2000"
            ))
            .set_json(serde_json::json!({"price": "51", "volume": "1"}))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let amended_body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!("NEW", amended_body["status"]);
    assert_eq!("51", amended_body["order"]["price"]);
    assert_eq!(
        Fixed::from_units(51),
        option.order(resting_id).await.unwrap().unwrap().order.price
    );

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::delete()
            .uri(&format!(
                "/options/v1/orders/{resting_id}?symbol=QQQ-261216-680-P"
            ))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::ACCEPTED, response.status());
    wait_for("resting cancel", || async {
        option.order(resting_id).await.unwrap().is_some_and(|view| {
            view.order.state == matchengine_options_ledger::types::OrderState::Cancelled
        })
    })
    .await;
    assert_eq!(Fixed::ZERO, option.account(7, quote).await.unwrap().held);

    // -- Binance-compatible surface -----------------------------------------
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/eapi/v1/exchangeInfo")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let info: serde_json::Value = actix_web::test::read_body_json(response).await;
    let symbols = info["optionSymbols"].as_array().unwrap();
    assert_eq!(1, symbols.len());
    assert_eq!("QQQ-270115-500-C", symbols[0]["symbol"]);
    assert_eq!(100, symbols[0]["unit"]);
    assert_eq!(2, symbols[0]["priceScale"]);
    // Canonical metadata matches native/demo surfaces; targetId is the
    // internal BFF target id, never the public symbol (#63g).
    assert_eq!("qqq-options", symbols[0]["targetId"]);
    assert_eq!(1, symbols[0]["contractId"]);
    assert_eq!("qqq-options", symbols[0]["marketDataSymbol"]);
    assert_eq!("0.01", symbols[0]["priceTick"]);
    assert_eq!(2, symbols[0]["priceDecimals"]);
    assert_eq!("1", symbols[0]["quantityStep"]);
    assert_eq!(0, symbols[0]["quantityDecimals"]);
    assert_eq!(2, symbols[0]["quoteDecimals"]);
    assert_eq!("100", symbols[0]["multiplier"]);
    assert_eq!("QQQ", symbols[0]["underlyingCode"]);
    assert_eq!("TRADING", symbols[0]["tradingStatus"]);
    assert_eq!(1_799_999_000_000u64, symbols[0]["lastTradeTs"]);
    assert_eq!(1_800_000_100_000u64, symbols[0]["settlementTs"]);
    assert_eq!(1_799_999_000_000u64, symbols[0]["cutoffTime"]);
    assert_eq!("1", symbols[0]["stepSize"]);

    let query = signed(
        "bff-secret",
        "symbol=QQQ-270115-500-C&side=BUY&type=LIMIT&timeInForce=GTC&quantity=1&price=10&newClientOrderId=eapi-buy-1",
    );
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri(&format!("/eapi/v1/order?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let order: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!("QQQ-270115-500-C", order["symbol"]);
    assert_eq!("BUY", order["side"]);
    assert_eq!("10", order["price"]);
    assert_eq!("1", order["quantity"]);
    let eapi_order_id = order["orderId"].as_u64().unwrap();
    let eapi_intent: u128 = order["intentId"].as_str().unwrap().parse().unwrap();
    wait_for("eapi bind", || async {
        option
            .order(eapi_intent)
            .await
            .unwrap()
            .is_some_and(|view| view.order.engine_sequence.is_some())
    })
    .await;
    // The original clientOrderId is persisted in the ledger, not only in the
    // BFF process map, so another replica/restart can resolve and echo it.
    assert_eq!(
        option
            .order(eapi_intent)
            .await
            .unwrap()
            .unwrap()
            .client_order_id
            .as_deref(),
        Some("eapi-buy-1")
    );

    // Same-parameter retry returns the existing intent; conflicting parameters
    // with the same clientOrderId return a conflict (409), never a second order.
    let retry_params = "symbol=QQQ-270115-500-C&side=BUY&type=LIMIT&timeInForce=GTC&quantity=1&price=10&newClientOrderId=eapi-buy-1";
    let query = signed("bff-secret", retry_params);
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri(&format!("/eapi/v1/order?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let retry: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(eapi_order_id, retry["orderId"].as_u64().unwrap());
    assert_eq!("eapi-buy-1", retry["clientOrderId"]);

    let conflict_params = "symbol=QQQ-270115-500-C&side=BUY&type=LIMIT&timeInForce=GTC&quantity=1&price=11&newClientOrderId=eapi-buy-1";
    let query = signed("bff-secret", conflict_params);
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri(&format!("/eapi/v1/order?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::CONFLICT, response.status());
    let conflict: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(-2010, conflict["code"].as_i64().unwrap());

    let query = signed("bff-secret", "symbol=QQQ-270115-500-C");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/openOrders?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let open: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert!(
        open.as_array()
            .unwrap()
            .iter()
            .any(|row| row["orderId"].as_u64() == Some(eapi_order_id))
    );

    let query = signed("bff-secret", "");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/marginAccount?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let account: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!("USD", account["asset"][0]["asset"]);
    assert!(account["asset"][0]["marginBalance"].as_str().is_some());

    let query = signed("bff-secret", "symbol=QQQ-270115-500-C");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/position?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let positions: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(1, positions.as_array().unwrap().len());
    assert_eq!("LONG", positions[0]["side"]);

    let query = signed(
        "bff-secret",
        "symbol=QQQ-270115-500-C&origClientOrderId=eapi-buy-1",
    );
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/order?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let by_client: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(eapi_order_id, by_client["orderId"].as_u64().unwrap());
    assert_eq!("eapi-buy-1", by_client["clientOrderId"]);

    // Querying by orderId also returns the durable clientOrderId from a fresh
    // BFF instance that has never seen the placement (cross-pod/restart
    // parity; the projection reads the ledger's durable OrderView).
    let fresh_state = OptionsApiState::new(&["7=bff-secret".to_string()], false).unwrap();
    let fresh_app = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(web::Data::new(DemoApp::new_with_config(
                vec![target(options_api.addr.to_string())],
                OrderEntryMode::Ledger,
                Duration::ZERO,
            )))
            .app_data(web::Data::new(fresh_state))
            .service(crate::eapi::query_order)
            .service(crate::eapi::place_order),
    )
    .await;
    let query = signed(
        "bff-secret",
        &format!("symbol=QQQ-270115-500-C&orderId={eapi_intent}"),
    );
    let response = actix_web::test::call_service(
        &fresh_app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/order?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let from_fresh: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(eapi_order_id, from_fresh["orderId"].as_u64().unwrap());
    assert_eq!("eapi-buy-1", from_fresh["clientOrderId"]);
    // The same-parameter retry after a BFF restart/replica returns the same
    // durable intent and never places a second order.
    let query = signed(
        "bff-secret",
        "symbol=QQQ-270115-500-C&side=BUY&type=LIMIT&timeInForce=GTC&quantity=1&price=10&newClientOrderId=eapi-buy-1",
    );
    let response = actix_web::test::call_service(
        &fresh_app,
        actix_web::test::TestRequest::post()
            .uri(&format!("/eapi/v1/order?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let retried_fresh: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(eapi_order_id, retried_fresh["orderId"].as_u64().unwrap());
    assert_eq!("eapi-buy-1", retried_fresh["clientOrderId"]);

    // #63b: FULL returns real fill rows for the immediate crossing trade.
    let full_buy_started = crate::options_flow::now_ms();
    let resting_params = "symbol=QQQ-270115-500-C&side=BUY&type=LIMIT&timeInForce=GTC&quantity=1&price=100&newClientOrderId=eapi-full-buy&newOrderRespType=ACK";
    let query = signed("bff-secret", resting_params);
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri(&format!("/eapi/v1/order?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let full_buy_body: serde_json::Value = actix_web::test::read_body_json(response).await;
    let full_buy_order_id = full_buy_body["orderId"].as_u64().unwrap();
    let full_params = "symbol=QQQ-270115-500-C&side=SELL&type=LIMIT&timeInForce=GTC&quantity=1&price=100&newClientOrderId=eapi-full-sell&newOrderRespType=FULL&waitMs=2000";
    let query = signed("bff-mm-secret", full_params);
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri(&format!("/eapi/v1/order?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-mm-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let full_body: serde_json::Value = actix_web::test::read_body_json(response).await;
    let eapi_fills = full_body["fills"].as_array().expect("FULL fills");
    assert_eq!(1, eapi_fills.len(), "{full_body}");
    assert!(eapi_fills[0]["tradeId"].as_i64().is_some(), "{full_body}");
    assert_eq!("100", eapi_fills[0]["price"]);
    assert_eq!("1", eapi_fills[0]["qty"]);
    assert_eq!("USD", eapi_fills[0]["commissionAsset"]);
    assert_ne!("REJECTED", full_body["status"]);

    let query = signed(
        "bff-secret",
        &format!("symbol=QQQ-270115-500-C&orderId={eapi_intent}"),
    );
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::delete()
            .uri(&format!("/eapi/v1/order?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    wait_for("eapi cancel", || async {
        option
            .order(eapi_intent)
            .await
            .unwrap()
            .is_some_and(|view| {
                matches!(
                    view.order.state,
                    matchengine_options_ledger::types::OrderState::Cancelled
                )
            })
    })
    .await;

    // Public market data and the small read endpoints.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/eapi/v1/depth?symbol=QQQ-270115-500-C&limit=10")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let depth: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert!(depth["bids"].is_array() && depth["asks"].is_array());

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/eapi/v1/trades?symbol=QQQ-270115-500-C&limit=10")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let trades: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(2, trades.as_array().unwrap().len());
    assert_eq!("100", trades[0]["price"]);

    // #63j: options historicalTrades exposes the retained fill window with
    // fromId/limit filtering and oldest-first ordering.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/eapi/v1/historicalTrades?symbol=QQQ-270115-500-C&limit=10")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let historical: serde_json::Value = actix_web::test::read_body_json(response).await;
    let historical_rows = historical.as_array().unwrap();
    assert_eq!(2, historical_rows.len());
    assert!(
        historical_rows[0]["id"].as_u64().unwrap() < historical_rows[1]["id"].as_u64().unwrap()
    );
    assert_eq!("QQQ-270115-500-C", historical_rows[0]["symbol"]);
    assert_eq!("100", historical_rows[0]["price"]);
    let first_id = historical_rows[0]["id"].as_u64().unwrap();
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!(
                "/eapi/v1/historicalTrades?symbol=QQQ-270115-500-C&fromId={first_id}&limit=1"
            ))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let filtered: serde_json::Value = actix_web::test::read_body_json(response).await;
    let filtered = filtered.as_array().unwrap();
    assert_eq!(1, filtered.len());
    assert_eq!(first_id, filtered[0]["id"].as_u64().unwrap());

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/eapi/v1/ticker?symbol=QQQ-270115-500-C")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let ticker: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!("100", ticker[0]["lastPrice"]);
    assert_eq!("0", ticker[0]["bidPrice"]);

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/eapi/v1/mark?symbol=QQQ-270115-500-C")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let marks: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!("100", marks[0]["markPrice"]);
    // Additive terminal fields: the ledger-only test backend has no pricer,
    // so the replicated risk checkpoint supplies the underlying index and its
    // freshness for the chart/header fallback.
    assert_eq!("500", marks[0]["underlyingPrice"]);
    assert_eq!(true, marks[0]["healthy"]);
    assert!(
        marks[0]
            .get("underlyingTsMs")
            .is_some_and(serde_json::Value::is_number)
    );

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/eapi/v1/klines?symbol=QQQ-270115-500-C&interval=1m")
            .to_request(),
    )
    .await;
    assert_eq!(
        actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
        response.status()
    );

    let query = signed("bff-secret", "underlying=QQQUSD");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/index?{query}"))
            .to_request(),
    )
    .await;
    assert_eq!(
        actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
        response.status()
    );

    let query = signed("bff-secret", "");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/commission?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let commission: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(1, commission["commissions"].as_array().unwrap().len());

    let query = signed("bff-secret", "symbol=QQQ-270115-500-C");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/userTrades?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let trades: serde_json::Value = actix_web::test::read_body_json(response).await;
    let trade_rows = trades.as_array().unwrap();
    assert_eq!(2, trade_rows.len());
    assert_eq!("1", trade_rows[0]["quantity"]);
    // Real replicated fill rows: newest first, distinct tradeId/orderId,
    // per-side liquidity, persisted clientOrderId and fee/asset fields.
    assert_eq!("eapi-full-buy", trade_rows[0]["clientOrderId"]);
    assert_eq!("BUY", trade_rows[0]["side"]);
    assert_eq!("MAKER", trade_rows[0]["liquidity"]);
    assert_eq!("USD", trade_rows[0]["feeAsset"]);
    assert_eq!("0", trade_rows[0]["fee"]);
    assert_eq!("0", trade_rows[0]["realizedProfit"]);
    assert_eq!("100", trade_rows[0]["price"]);
    let fill_time = trade_rows[0]["time"].as_u64().expect("fill timestamp");
    assert!(
        fill_time >= full_buy_started && fill_time <= crate::options_flow::now_ms(),
        "fill time {fill_time} must be the real replicated taker timestamp"
    );
    let newest_trade_id = trade_rows[0]["tradeId"].as_u64().unwrap();
    let older_trade_id = trade_rows[1]["tradeId"].as_u64().unwrap();
    assert!(newest_trade_id > older_trade_id);
    assert_ne!(trade_rows[0]["orderId"], trade_rows[0]["tradeId"]);
    assert_eq!("bff-buy-1", trade_rows[1]["clientOrderId"]);
    assert_eq!("TAKER", trade_rows[1]["liquidity"]);
    assert!(trade_rows[0]["intentId"].as_str().is_some());

    // orderId, fromId and limit filters.
    let query = signed(
        "bff-secret",
        &format!("symbol=QQQ-270115-500-C&orderId={full_buy_order_id}"),
    );
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/userTrades?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let filtered: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(1, filtered.as_array().unwrap().len());
    assert_eq!("eapi-full-buy", filtered[0]["clientOrderId"]);

    let query = signed(
        "bff-secret",
        &format!("symbol=QQQ-270115-500-C&fromId={newest_trade_id}"),
    );
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/userTrades?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let filtered: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(1, filtered.as_array().unwrap().len());
    assert_eq!(newest_trade_id, filtered[0]["tradeId"].as_u64().unwrap());

    let query = signed("bff-secret", "symbol=QQQ-270115-500-C&limit=1");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/userTrades?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let filtered: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(1, filtered.as_array().unwrap().len());

    let future = crate::options_flow::now_ms() + 86_400_000;
    let query = signed(
        "bff-secret",
        &format!("symbol=QQQ-270115-500-C&startTime={future}"),
    );
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/userTrades?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let filtered: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert!(filtered.as_array().unwrap().is_empty());

    let batch = serde_json::json!([{
        "symbol": "QQQ-270115-500-C",
        "side": "BUY",
        "type": "LIMIT",
        "timeInForce": "GTC",
        "quantity": "1",
        "price": "10",
        "newClientOrderId": "eapi-batch-1"
    }]);
    let orders = serde_urlencoded::to_string([("orders", batch.to_string().as_str())]).unwrap();
    let query = signed("bff-secret", &orders);
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri(&format!("/eapi/v1/batchOrders?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let batch_rows: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(1, batch_rows.as_array().unwrap().len());

    // DELETE /eapi/v1/batchOrders cancels an explicit id list.
    let batch_order_id = batch_rows[0]["orderId"].as_u64().unwrap();
    let params = format!("symbol=QQQ-270115-500-C&orderIds={batch_order_id}");
    let query = signed("bff-secret", &params);
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::delete()
            .uri(&format!("/eapi/v1/batchOrders?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    let status = response.status();
    let body = actix_web::test::read_body(response).await;
    assert_eq!(
        actix_web::http::StatusCode::OK,
        status,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let cancelled: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(1, cancelled.as_array().unwrap().len());
    assert_eq!(batch_order_id, cancelled[0]["orderId"].as_u64().unwrap());

    let query = signed("bff-secret", "symbol=QQQ-270115-500-C");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::delete()
            .uri(&format!("/eapi/v1/allOpenOrders?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());

    let query = signed("bff-secret", "underlying=QQQUSD");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::delete()
            .uri(&format!("/eapi/v1/allOpenOrdersByUnderlying?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    // The bulk cancels above only queue durable cancel intents; wait for the
    // background dispatcher/ingestor to settle them and release order holds
    // before comparing account snapshots below.
    wait_for("eapi open orders cancelled", || async {
        option.account(7, quote).await.unwrap().held == Fixed::ZERO
    })
    .await;

    let query = signed("bff-secret", "");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/openInterest?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let interest: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert!(!interest.as_array().unwrap().is_empty());

    let query = signed("bff-secret", "");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/exerciseRecord?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());

    let query = signed("bff-secret", "");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/bill?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());

    let query = signed("bff-secret", "");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri(&format!("/eapi/v1/listenKey?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let listen: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert!(
        listen["listenKey"]
            .as_str()
            .is_some_and(|key| !key.is_empty())
    );
    let query = signed("bff-secret", "");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::put()
            .uri(&format!("/eapi/v1/listenKey?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let query = signed("bff-secret", "");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::delete()
            .uri(&format!("/eapi/v1/listenKey?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());

    let query = signed("bff-secret", "symbol=QQQ-270115-500-C");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/historyOrders?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let history: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert!(
        history
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["intentId"].as_str() == Some(&eapi_intent.to_string()))
    );
    let query = signed(
        "bff-secret",
        &format!("symbol=QQQ-270115-500-C&orderId={eapi_order_id}"),
    );
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/historyOrders?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let filtered_history: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(1, filtered_history.as_array().unwrap().len());
    assert_eq!(
        eapi_order_id,
        filtered_history[0]["orderId"].as_u64().unwrap()
    );
    let query = signed(
        "bff-secret",
        &format!("symbol=QQQ-270115-500-C&startTime={future}"),
    );
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/historyOrders?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let empty_history: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert!(empty_history.as_array().unwrap().is_empty());

    // -- Options collateral transfer ----------------------------------------
    // The transfer record lives in the options ledger; the standalone bridge
    // worker owns the spot legs, so the BFF response is the durable pending
    // record that the Transactions tab polls through user_state.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/demo/api/wallet/transfer")
            .insert_header(("X-Demo-Action", "submit"))
            .set_json(serde_json::json!({
                "user_id": 7,
                "target": contract_symbol,
                "direction": "deposit",
                "amount": "250",
                "client_transfer_id": "collateral-test-1"
            }))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::ACCEPTED, response.status());
    let transfer: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!("pending", transfer["state"]);
    assert_eq!("deposit", transfer["direction"]);
    assert_eq!(contract_symbol, transfer["target"]);
    assert_eq!(quote, transfer["asset"].as_u64().unwrap() as u32);
    let transfer_id = transfer["transfer_id"].as_str().unwrap().to_string();

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!(
                "/options/v1/state?symbol={contract_symbol}&user_id=7"
            ))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let state: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(state["target"], contract_symbol);
    assert_eq!(state["symbol"], contract_symbol);
    assert_eq!(state["targetId"], "qqq-options");
    assert_eq!(state["contractId"], CONTRACT);
    assert_eq!(state["marketDataSymbol"], "qqq-options");
    assert_eq!(state["priceTick"], "0.01");
    assert_eq!(state["quantityStep"], "1");
    assert_eq!(state["tradingStatus"], "TRADING");
    assert_eq!(state["lastTradeTs"], 1_799_999_000_000u64);
    assert_eq!(state["settlementTs"], 1_800_000_100_000u64);
    assert_eq!(state["cutoffTime"], 1_799_999_000_000u64);
    assert!(
        state["state"]["transfers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["transfer_id"].as_str() == Some(&transfer_id))
    );

    // #63k: bill projects ledger-wide collateral transfers once (not one copy
    // per contract target) with real timestamps, transfer ids and filters.
    let query = signed("bff-secret", "currency=USD&limit=10");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/bill?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let bills: serde_json::Value = actix_web::test::read_body_json(response).await;
    let bill_rows = bills.as_array().unwrap();
    assert_eq!(1, bill_rows.len(), "{bill_rows:?}");
    assert_eq!(transfer_id, bill_rows[0]["id"]);
    assert_eq!("USD", bill_rows[0]["asset"]);
    assert_eq!("250", bill_rows[0]["amount"]);
    assert_eq!("DEPOSIT", bill_rows[0]["type"]);
    assert!(bill_rows[0]["createDate"].as_u64().is_some());
    let query = signed(
        "bff-secret",
        &format!("recordId={transfer_id}&currency=USD"),
    );
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/bill?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let filtered_bill: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(1, filtered_bill.as_array().unwrap().len());
    let query = signed("bff-secret", "currency=USDT");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/bill?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let empty_bill: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert!(empty_bill.as_array().unwrap().is_empty());

    // One ledger-wide overview replaces the per-target state fan-out.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/overview?user_id=7")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let overview: serde_json::Value = actix_web::test::read_body_json(response).await;
    let overview = &overview["overview"];
    assert_eq!(overview["user"], 7);
    // Background order events can settle between the earlier state read and
    // the overview read; compare against a fresh state snapshot.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!(
                "/options/v1/state?symbol={contract_symbol}&user_id=7"
            ))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let fresh_state: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(
        overview["account"]["available"],
        fresh_state["state"]["account"]["available"]
    );
    assert!(
        overview["positions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["position"]["contract"] == CONTRACT)
    );
    assert!(
        overview["transfers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["transfer_id"].as_str() == Some(&transfer_id))
    );
    assert!(overview["settlements"].is_array());

    // #63h: a close-only contract surfaces CLOSE_ONLY and rejects new risk
    // with contract-not-trading (eapi -2010, native options_contract_not_trading),
    // while cancel/reduce-only paths remain governed by the ledger gate.
    assert!(
        option
            .submit(&OptionCommand::SetContractStatus {
                contract: CONTRACT,
                status: matchengine_options_ledger::types::ContractStatus::CloseOnly,
            })
            .await
            .unwrap()
            .is_ok()
    );
    // The serialized overview response cache must invalidate when the
    // options ledger applied sequence advances through a direct ledger write.
    let closed_overview: serde_json::Value = actix_web::test::read_body_json(
        actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::get()
                .uri("/options/v1/overview?user_id=7")
                .to_request(),
        )
        .await,
    )
    .await;
    let closed_position = closed_overview["overview"]["positions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["position"]["contract"] == CONTRACT)
        .expect("overview position carries its contract spec");
    assert_eq!(closed_position["contract"]["status"], "CloseOnly");
    let sym_contract: serde_json::Value = actix_web::test::read_body_json(
        actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::get()
                .uri(&format!("/options/v1/contract?symbol={contract_symbol}"))
                .to_request(),
        )
        .await,
    )
    .await;
    assert_eq!(sym_contract["tradingStatus"], "CLOSE_ONLY");
    let chain_closed: serde_json::Value = actix_web::test::read_body_json(
        actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::get()
                .uri("/options/v1/chain?target=qqq-options&limit=10")
                .to_request(),
        )
        .await,
    )
    .await;
    assert_eq!(chain_closed["contracts"][0]["tradingStatus"], "CLOSE_ONLY");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/eapi/v1/exchangeInfo")
            .to_request(),
    )
    .await;
    let closed_info: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(
        "CLOSE_ONLY",
        closed_info["optionSymbols"][0]["tradingStatus"]
    );
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/api/v1/backends")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let closed_backends: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!("CLOSE_ONLY", closed_backends["options"]["tradingStatus"]);
    // #64b: non-trading contracts reject margin quotes before producing a
    // quote or reserving an intent.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/margin/quote?target=qqq-options&user_id=8&side=sell&price=100&volume=1&reduce_only=false&margin_mode=standard&leverage=5")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::BAD_REQUEST, response.status());
    let closed_quote: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(
        "options_contract_not_trading",
        closed_quote["error"]["kind"]
    );
    let rejected_place = serde_json::json!({
        "user_id": 7,
        "side": "buy",
        "price": "5",
        "volume": "1",
        "client_order_id": "options-closed-reject",
    });
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/options/v1/orders")
            .set_json(rejected_place)
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::BAD_REQUEST, response.status());
    let closed_native: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(
        "options_contract_not_trading",
        closed_native["error"]["kind"]
    );
    let query = signed(
        "bff-secret",
        "symbol=QQQ-270115-500-C&side=BUY&type=LIMIT&timeInForce=GTC&quantity=1&price=5&newClientOrderId=eapi-closed-reject",
    );
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri(&format!("/eapi/v1/order?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::BAD_REQUEST, response.status());
    let closed_eapi: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(-2010, closed_eapi["code"].as_i64().unwrap());
    assert_eq!("contract_not_trading", closed_eapi["reason"]);

    // Close-only blocks new risk, but a reduce-only placement and a cancel
    // still succeed through the same Binance-shaped endpoints.
    let reduce_query = signed(
        "bff-secret",
        "symbol=QQQ-270115-500-C&side=SELL&type=LIMIT&timeInForce=GTC&quantity=1&price=5&reduceOnly=true&newClientOrderId=eapi-closed-reduce&waitMs=2000",
    );
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri(&format!("/eapi/v1/order?{reduce_query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(
        actix_web::http::StatusCode::OK,
        response.status(),
        "reduce-only placement must remain allowed in close-only"
    );
    let reduce_body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!("NEW", reduce_body["status"], "{reduce_body}");
    assert_ne!("REJECTED", reduce_body["status"]);
    let reduce_query = signed(
        "bff-secret",
        "symbol=QQQ-270115-500-C&origClientOrderId=eapi-closed-reduce&waitMs=2000",
    );
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::delete()
            .uri(&format!("/eapi/v1/order?{reduce_query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(
        actix_web::http::StatusCode::OK,
        response.status(),
        "cancel must remain allowed in close-only"
    );
    let cancel_body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert!(
        matches!(
            cancel_body["status"].as_str(),
            Some("CANCELED" | "PENDING_CANCEL")
        ),
        "{cancel_body}"
    );
    wait_for("close-only reduce-only cancel", || async {
        let query = signed(
            "bff-secret",
            "symbol=QQQ-270115-500-C&origClientOrderId=eapi-closed-reduce",
        );
        let response = actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::get()
                .uri(&format!("/eapi/v1/order?{query}"))
                .insert_header(("X-MBX-APIKEY", "bff-secret"))
                .to_request(),
        )
        .await;
        if response.status() != actix_web::http::StatusCode::OK {
            return false;
        }
        let body: serde_json::Value = actix_web::test::read_body_json(response).await;
        body["status"] == "CANCELED"
    })
    .await;
    // Restore Trading for any later cleanup in this shared fixture.
    assert!(
        option
            .submit(&OptionCommand::SetContractStatus {
                contract: CONTRACT,
                status: matchengine_options_ledger::types::ContractStatus::Trading,
            })
            .await
            .unwrap()
            .is_ok()
    );

    // #64b: a listed (pre-open) contract is HALTED consistently across every
    // discovery/contract/chain/backends surface, rejects margin quotes, and
    // creates no intent for either new-risk or reduce-only placements.
    assert!(
        option
            .submit(&OptionCommand::SetContractStatus {
                contract: CONTRACT,
                status: matchengine_options_ledger::types::ContractStatus::Listed,
            })
            .await
            .unwrap()
            .is_ok()
    );
    let listed_contract: serde_json::Value = actix_web::test::read_body_json(
        actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::get()
                .uri(&format!("/options/v1/contract?symbol={contract_symbol}"))
                .to_request(),
        )
        .await,
    )
    .await;
    assert_eq!(listed_contract["status"], "listed");
    assert_eq!(listed_contract["tradingStatus"], "HALTED");
    let listed_chain: serde_json::Value = actix_web::test::read_body_json(
        actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::get()
                .uri("/options/v1/chain?target=qqq-options&limit=10")
                .to_request(),
        )
        .await,
    )
    .await;
    assert_eq!(listed_chain["contracts"][0]["status"], "listed");
    assert_eq!(listed_chain["contracts"][0]["tradingStatus"], "HALTED");
    let listed_info: serde_json::Value = actix_web::test::read_body_json(
        actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::get()
                .uri("/eapi/v1/exchangeInfo")
                .to_request(),
        )
        .await,
    )
    .await;
    assert_eq!(listed_info["optionSymbols"][0]["status"], "PENDING");
    assert_eq!(listed_info["optionSymbols"][0]["tradingStatus"], "HALTED");
    assert_eq!(listed_info["optionSymbols"][0]["nakedSell"], false);
    let listed_backends: serde_json::Value = actix_web::test::read_body_json(
        actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::get()
                .uri("/api/v1/backends")
                .to_request(),
        )
        .await,
    )
    .await;
    assert_eq!("HALTED", listed_backends["options"]["tradingStatus"]);
    for reduce_only in [false, true] {
        let response = actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::get()
                .uri(&format!("/options/v1/margin/quote?target=qqq-options&user_id=8&side=sell&price=100&volume=1&reduce_only={reduce_only}&margin_mode=standard&leverage=5"))
                .to_request(),
        )
        .await;
        assert_eq!(
            actix_web::http::StatusCode::BAD_REQUEST,
            response.status(),
            "listed quote reduce_only={reduce_only}"
        );
        let quote: serde_json::Value = actix_web::test::read_body_json(response).await;
        assert_eq!("options_contract_not_trading", quote["error"]["kind"]);
    }
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!(
                "/options/v1/orders?symbol={contract_symbol}&user_id=7&open=false&limit=512"
            ))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let listed_orders_before: serde_json::Value = actix_web::test::read_body_json(response).await;
    let listed_order_count = listed_orders_before.as_array().map_or(0, Vec::len);
    for reduce_only in [false, true] {
        let rejected_listed = serde_json::json!({
            "user_id": 7,
            "side": "buy",
            "price": "5",
            "volume": "1",
            "reduce_only": reduce_only,
            "client_order_id": format!("options-listed-reject-{reduce_only}"),
        });
        let response = actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::post()
                .uri("/options/v1/orders")
                .set_json(rejected_listed)
                .to_request(),
        )
        .await;
        assert_eq!(
            actix_web::http::StatusCode::BAD_REQUEST,
            response.status(),
            "listed place reduce_only={reduce_only}"
        );
        let body: serde_json::Value = actix_web::test::read_body_json(response).await;
        assert_eq!("options_contract_not_trading", body["error"]["kind"]);
    }
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!(
                "/options/v1/orders?symbol={contract_symbol}&user_id=7&open=false&limit=512"
            ))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let listed_orders_after: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(
        listed_order_count,
        listed_orders_after.as_array().map_or(0, Vec::len),
        "listed rejection must not create an intent"
    );
    let listed_query = signed(
        "bff-secret",
        "symbol=QQQ-270115-500-C&side=BUY&type=LIMIT&timeInForce=GTC&quantity=1&price=5&newClientOrderId=eapi-listed-reject",
    );
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri(&format!("/eapi/v1/order?{listed_query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::BAD_REQUEST, response.status());
    let listed_eapi: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(-2010, listed_eapi["code"].as_i64().unwrap());
    assert_eq!("contract_not_trading", listed_eapi["reason"]);
    assert!(
        option
            .submit(&OptionCommand::SetContractStatus {
                contract: CONTRACT,
                status: matchengine_options_ledger::types::ContractStatus::Trading,
            })
            .await
            .unwrap()
            .is_ok()
    );

    // #64d: overview position rows embed the full replicated contract spec so
    // the terminal can label and classify historical/rotated contracts.
    assert!(
        option
            .submit(&OptionCommand::SetContractStatus {
                contract: CONTRACT,
                status: matchengine_options_ledger::types::ContractStatus::ExpiryHalt,
            })
            .await
            .unwrap()
            .is_ok()
    );
    let halted_overview: serde_json::Value = actix_web::test::read_body_json(
        actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::get()
                .uri("/options/v1/overview?user_id=7")
                .to_request(),
        )
        .await,
    )
    .await;
    let halted_position = halted_overview["overview"]["positions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["position"]["contract"] == CONTRACT)
        .expect("overview position carries its contract spec");
    assert_eq!(halted_position["contract"]["contract_id"], CONTRACT);
    assert_eq!(
        halted_position["contract"]["expiry_ts"],
        1_800_000_000_000u64
    );
    assert_eq!(halted_position["contract"]["strike"], "500");
    assert_eq!(halted_position["contract"]["right"], "Call");
    assert_eq!(halted_position["contract"]["status"], "ExpiryHalt");
    let halted_contract: serde_json::Value = actix_web::test::read_body_json(
        actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::get()
                .uri(&format!("/options/v1/contract?symbol={contract_symbol}"))
                .to_request(),
        )
        .await,
    )
    .await;
    assert_eq!(halted_contract["status"], "expiry_halt");
    assert_eq!(halted_contract["tradingStatus"], "HALTED");
    assert!(
        option
            .submit(&OptionCommand::SetContractStatus {
                contract: CONTRACT,
                status: matchengine_options_ledger::types::ContractStatus::Trading,
            })
            .await
            .unwrap()
            .is_ok()
    );

    // #67g: one server-side batch cancel settles explicit orders through one
    // ledger SubmitBatch/WaitOrders and the dispatcher's batched engine path,
    // while cancel remains allowed in close-only and reports per-item errors.
    let held_before_batch_orders = option.account(7, quote).await.unwrap().held;
    let mut batch_cancel_ids = Vec::new();
    for index in 0..2 {
        let response = actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::post()
                .uri("/options/v1/orders")
                .set_json(serde_json::json!({
                    "user_id": 7,
                    "side": "buy",
                    "price": "5",
                    "volume": "1",
                    "client_order_id": format!("batch-cancel-{index}"),
                    "wait_ms": 0,
                }))
                .to_request(),
        )
        .await;
        assert_eq!(actix_web::http::StatusCode::ACCEPTED, response.status());
        let body: serde_json::Value = actix_web::test::read_body_json(response).await;
        let order_id: u128 = body["order_id"].as_str().unwrap().parse().unwrap();
        wait_for("batch-cancel order bind", || async {
            option.order(order_id).await.unwrap().is_some_and(|view| {
                view.order.engine_sequence.is_some() || view.order.state.is_terminal()
            })
        })
        .await;
        batch_cancel_ids.push(order_id);
    }
    let held_before_close_only = option.account(7, quote).await.unwrap().held;
    assert!(held_before_close_only > held_before_batch_orders);
    assert!(
        option
            .submit(&OptionCommand::SetContractStatus {
                contract: CONTRACT,
                status: matchengine_options_ledger::types::ContractStatus::CloseOnly,
            })
            .await
            .unwrap()
            .is_ok()
    );
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/options/v1/orders/cancel/batch")
            .set_json(serde_json::json!({
                "user_id": 7,
                "wait_ms": 2000,
                "orders": [
                    {"order_id": batch_cancel_ids[0].to_string(), "symbol": contract_symbol},
                    {"order_id": batch_cancel_ids[1], "symbol": contract_symbol},
                    {"order_id": "999999999999", "symbol": contract_symbol},
                ],
            }))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(body["product"], "options");
    assert_eq!(body["target"], contract_symbol);
    let results = body["results"].as_array().unwrap();
    assert_eq!(results.len(), 3);
    assert_eq!("CANCELED", results[0]["status"]);
    assert_eq!("CANCELED", results[1]["status"]);
    assert!(results[0]["error"].is_null());
    assert!(results[1]["error"].is_null());
    assert!(results[0]["sequence"].is_u64());
    assert_eq!("REJECTED", results[2]["status"]);
    assert_eq!("999999999999", results[2]["intent_id"]);
    assert!(
        results[2]["error"]
            .as_str()
            .is_some_and(|message| message.contains("unknown options order"))
    );
    for order_id in &batch_cancel_ids {
        assert_eq!(
            option.order(*order_id).await.unwrap().unwrap().order.state,
            matchengine_options_ledger::types::OrderState::Cancelled
        );
    }
    assert_eq!(
        held_before_batch_orders,
        option.account(7, quote).await.unwrap().held
    );
    // Repeating the terminal orders is idempotent; another user sees unknown.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/options/v1/orders/cancel/batch")
            .set_json(serde_json::json!({
                "user_id": 7,
                "orders": [{"order_id": batch_cancel_ids[0].to_string()}],
            }))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!("CANCELED", body["results"][0]["status"]);
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/options/v1/orders/cancel/batch")
            .set_json(serde_json::json!({
                "user_id": 8,
                "orders": [{"order_id": batch_cancel_ids[0].to_string()}],
            }))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!("REJECTED", body["results"][0]["status"]);
    assert!(
        body["results"][0]["error"]
            .as_str()
            .is_some_and(|message| message.starts_with("unknown options order"))
    );
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/options/v1/orders/cancel/batch")
            .set_json(serde_json::json!({
                "user_id": 7,
                "orders": [
                    {"order_id": batch_cancel_ids[0].to_string()},
                    {"order_id": batch_cancel_ids[0].to_string()},
                ],
            }))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::BAD_REQUEST, response.status());
    assert!(
        option
            .submit(&OptionCommand::SetContractStatus {
                contract: CONTRACT,
                status: matchengine_options_ledger::types::ContractStatus::Trading,
            })
            .await
            .unwrap()
            .is_ok()
    );

    // #63b regression: with the dispatcher stopped, a bounded wait returns
    // explicit PENDING_NEW / PENDING_CANCEL, never REJECTED.
    let _ = dispatch_tx.send(());
    let _ = dispatch_task.await;
    let pending_place = serde_json::json!({
        "user_id": 7,
        "side": "buy",
        "price": "5",
        "volume": "1",
        "client_order_id": "options-timeout-place",
        "wait_ms": 50
    });
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/options/v1/orders")
            .set_json(pending_place)
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::ACCEPTED, response.status());
    let pending_body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!("PENDING_NEW", pending_body["status"]);
    let pending_id = pending_body["intent_id"].as_str().unwrap().to_string();

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::delete()
            .uri(&format!("/options/v1/orders/{pending_id}?wait_ms=50"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::ACCEPTED, response.status());
    let cancel_body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!("PENDING_CANCEL", cancel_body["status"]);

    let _ = ingest_tx.send(());
    let _ = ingest_task.await;
    let _ = engine.shutdown().await;
}

#[allow(clippy::too_many_arguments)]
fn multi_contract(
    contract_id: u32,
    target_id: u64,
    symbol_id: u32,
    underlying: &str,
    expiry_ts: u64,
    strike: i128,
    right: OptionRight,
    quote: u32,
) -> OptionContractSpec {
    let mut spec = contract(quote);
    spec.contract_id = contract_id;
    spec.target = target_id;
    spec.symbol_id = symbol_id;
    spec.underlying_id = asset_id(underlying);
    spec.expiry_ts = expiry_ts;
    spec.last_trade_ts = expiry_ts - 1_000;
    spec.settlement_ts = expiry_ts + 1_000;
    spec.strike = Fixed::from_units(strike);
    spec.right = right;
    spec.status = matchengine_options_ledger::types::ContractStatus::Trading;
    spec
}

fn policy_for(underlying: &str) -> OptionRiskPolicy {
    let mut policy = policy();
    policy.underlying_id = asset_id(underlying);
    policy
}

fn checkpoint_for(
    underlying: &str,
    contracts: &[(u32, i128)],
    now_ms: u64,
) -> OptionRiskCheckpoint {
    let mut checkpoint = checkpoint();
    checkpoint.underlying_id = asset_id(underlying);
    checkpoint.ts_ms = now_ms;
    checkpoint.marks = contracts
        .iter()
        .map(|(contract, mark)| OptionMark {
            contract: *contract,
            mark: Fixed::from_units(*mark),
            iv: Fixed::from_units(2) / Fixed::from_units(10),
            stress_im_per_contract: Fixed::from_units(5_000),
            stress_mm_per_contract: Fixed::from_units(3_000),
        })
        .collect();
    checkpoint
}

#[allow(clippy::too_many_arguments)]
fn place_option_command(
    spec: &OptionContractSpec,
    user: u64,
    client_id: &str,
    order_id: u128,
    hold_id: u128,
    side: matchengine_options_ledger::types::OrderSide,
    price: Fixed,
    volume: Fixed,
    now_ms: u64,
) -> OptionCommand {
    let engine_side = match side {
        matchengine_options_ledger::types::OrderSide::Buy => OrderSide::Buy,
        matchengine_options_ledger::types::OrderSide::Sell => OrderSide::Sell,
    };
    let mut engine_order = Order::new(engine_side, price, volume, 0);
    engine_order.symbol_id = spec.symbol_id;
    engine_order.owner_id = Some(user);
    engine_order.live = OrderType::Limit;
    engine_order.tif = TimeInForce::Gtc;
    engine_order.volume_unit = VolumeUnit::Base;
    engine_order.timestamp = now_ms;
    OptionCommand::PlaceOptionIntent {
        order_id,
        client_key: matchengine_options_ledger::client::client_key(user, spec.target, client_id),
        user,
        contract: spec.contract_id,
        side,
        price,
        volume,
        margin_mode: matchengine_options_ledger::types::MarginMode::Standard,
        requested_leverage: 1,
        expected_risk_epoch: 0,
        max_initial_margin: Fixed::ZERO,
        reduce_only: false,
        hold_id,
        now_ms,
        engine_order,
    }
}

async fn submit_commands(option: &OptionLedgerClient, commands: Vec<OptionCommand>) {
    for chunk in commands.chunks(100) {
        let responses = option.submit_batch(chunk).await.unwrap();
        assert_eq!(responses.len(), chunk.len());
        for response in responses {
            assert!(
                response.is_ok(),
                "options command rejected: {:?}",
                response.outcome
            );
        }
    }
}

async fn cancel_pending(option: &OptionLedgerClient, order_id: u128) -> bool {
    option
        .order(order_id)
        .await
        .unwrap()
        .unwrap()
        .order
        .cancel_pending
}

#[allow(clippy::too_many_arguments)]
fn target_for_contract(
    ledger_addr: &str,
    id: &str,
    contract: u32,
    target_id: u64,
    underlying: &str,
    expiry_ts: u64,
    strike: &str,
    right: &str,
    group: &str,
) -> TargetSpec {
    let mut spec = target(ledger_addr.to_string());
    spec.id = id.to_string();
    spec.label = id.to_ascii_uppercase();
    spec.options_contract = Some(contract);
    spec.options_target = Some(target_id);
    spec.options_underlying = Some(underlying.to_string());
    spec.options_expiry_ts = Some(expiry_ts);
    spec.options_strike = Some(strike.to_string());
    spec.options_right = Some(right.to_string());
    spec.group = group.to_string();
    spec
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn options_mass_cancel_is_scoped_and_paginates_past_128() {
    let options_dir = unique_dir("mass-cancel");
    std::fs::create_dir_all(&options_dir).unwrap();
    let log =
        OptionLogStore::open_with_segment_size_and_sync(options_dir.join("log"), 1 << 20, true)
            .unwrap();
    let state_machine = OptionStateMachine::open(options_dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "bff-options-cancel-all".to_string(),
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
    raft.initialize(BTreeMap::from([(1, openraft::BasicNode::new("options-1"))]))
        .await
        .unwrap();
    wait_options_leader(&raft).await;
    let options_api = matchengine_options_ledger::api::spawn(raft.clone(), state_machine.clone())
        .await
        .unwrap();
    let option = OptionLedgerClient::connect_lazy_uri(&options_api.addr.to_string()).unwrap();
    let quote = asset_id("USD");
    let e1 = 1_800_000_000_000u64;
    let e2 = 1_800_086_400_000u64;
    let specs = vec![
        multi_contract(1, 1, 1, "QQQ", e1, 500, OptionRight::Call, quote),
        multi_contract(2, 2, 2, "QQQ", e1, 510, OptionRight::Call, quote),
        multi_contract(3, 3, 3, "QQQ", e2, 500, OptionRight::Call, quote),
        multi_contract(4, 4, 4, "SPY", e1, 500, OptionRight::Call, quote),
    ];
    for spec in &specs {
        assert!(
            option
                .submit(&OptionCommand::ConfigureContract { spec: spec.clone() })
                .await
                .unwrap()
                .is_ok()
        );
    }
    for underlying in ["QQQ", "SPY"] {
        assert!(
            option
                .submit(&OptionCommand::SetRiskPolicy {
                    policy: policy_for(underlying)
                })
                .await
                .unwrap()
                .is_ok()
        );
    }
    let now = crate::options_flow::now_ms();
    assert!(
        option
            .submit(&OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint_for("QQQ", &[(1, 100), (2, 90), (3, 100)], now)
            })
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        option
            .submit(&OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint_for("SPY", &[(4, 100)], now)
            })
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        option
            .submit(&OptionCommand::CreditCollateral {
                transfer_id: 1,
                user: 7,
                asset: quote,
                amount: Fixed::from_units(5_000_000),
            })
            .await
            .unwrap()
            .is_ok()
    );

    let price = Fixed::from_units(1);
    let volume = Fixed::from_units(1);
    let mut commands = Vec::new();
    let mut a_ids = Vec::new();
    for index in 0..150u128 {
        let order_id = 10_000 + index;
        a_ids.push(order_id);
        commands.push(place_option_command(
            &specs[0],
            7,
            &format!("a-{index}"),
            order_id,
            20_000 + index,
            matchengine_options_ledger::types::OrderSide::Buy,
            price,
            volume,
            now,
        ));
    }
    let b_buy = 11_000u128;
    let b_sell = 11_001u128;
    commands.push(place_option_command(
        &specs[1],
        7,
        "b-buy",
        b_buy,
        21_000,
        matchengine_options_ledger::types::OrderSide::Buy,
        price,
        volume,
        now,
    ));
    commands.push(place_option_command(
        &specs[1],
        7,
        "b-sell",
        b_sell,
        21_001,
        matchengine_options_ledger::types::OrderSide::Sell,
        price,
        volume,
        now,
    ));
    let c_buy = 12_000u128;
    let c_sell = 12_001u128;
    commands.push(place_option_command(
        &specs[2],
        7,
        "c-buy",
        c_buy,
        22_000,
        matchengine_options_ledger::types::OrderSide::Buy,
        price,
        volume,
        now,
    ));
    commands.push(place_option_command(
        &specs[2],
        7,
        "c-sell",
        c_sell,
        22_001,
        matchengine_options_ledger::types::OrderSide::Sell,
        price,
        volume,
        now,
    ));
    let d_buy = 13_000u128;
    let d_sell = 13_001u128;
    commands.push(place_option_command(
        &specs[3],
        7,
        "d-buy",
        d_buy,
        23_000,
        matchengine_options_ledger::types::OrderSide::Buy,
        price,
        volume,
        now,
    ));
    commands.push(place_option_command(
        &specs[3],
        7,
        "d-sell",
        d_sell,
        23_001,
        matchengine_options_ledger::types::OrderSide::Sell,
        price,
        volume,
        now,
    ));
    submit_commands(&option, commands).await;

    let targets = vec![
        target_for_contract(
            &options_api.addr.to_string(),
            "qqq-500c",
            1,
            1,
            "QQQ",
            e1,
            "500",
            "call",
            "QQQ-270115",
        ),
        target_for_contract(
            &options_api.addr.to_string(),
            "qqq-510c",
            2,
            2,
            "QQQ",
            e1,
            "510",
            "call",
            "QQQ-270115",
        ),
        target_for_contract(
            &options_api.addr.to_string(),
            "qqq-e2-500c",
            3,
            3,
            "QQQ",
            e2,
            "500",
            "call",
            "QQQ-270116",
        ),
        target_for_contract(
            &options_api.addr.to_string(),
            "spy-500c",
            4,
            4,
            "SPY",
            e1,
            "500",
            "call",
            "SPY-270115",
        ),
    ];
    let demo = DemoApp::new_with_config(targets, OrderEntryMode::Ledger, Duration::ZERO);
    let api_state = OptionsApiState::new(&["7=bff-secret".to_string()], false).unwrap();
    let app = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(web::Data::new(demo))
            .app_data(web::Data::new(api_state))
            .service(crate::options_api::cancel_all_handler)
            .service(crate::options_api::cancel_batch_handler)
            .service(crate::options_api::delete_orders_handler)
            .service(crate::options_api::orders_handler)
            .service(crate::options_api::contracts_handler)
            .service(crate::options_api::positions_handler)
            .service(crate::options_api::account_handler)
            .service(crate::options_api::place_batch_handler)
            .service(crate::eapi::all_open_orders)
            .service(crate::eapi::all_open_orders_by_underlying)
            .service(crate::eapi::open_orders)
            .service(crate::eapi::batch_orders),
    )
    .await;

    // #63d/#64e: retained contract metadata is underlying-scoped and keeps
    // every configured contract on that underlying (QQQ 1..=3, never SPY 4).
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/contracts?underlying=QQQ")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let contracts: serde_json::Value = actix_web::test::read_body_json(response).await;
    let contract_rows = contracts.as_array().unwrap();
    assert_eq!(contract_rows.len(), 3);
    let contract_ids: std::collections::HashSet<u32> = contract_rows
        .iter()
        .map(|row| row["contractId"].as_u64().unwrap() as u32)
        .collect();
    assert_eq!(contract_ids, std::collections::HashSet::from([1u32, 2, 3]));
    assert!(
        contract_rows
            .iter()
            .any(|row| row["symbol"] == "QQQ-270116-500-C")
    );

    // #63d: order list filtering scopes by symbol/underlying/side/group/expiry
    // and cursor-pages past 128 without leaking another contract.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/orders?user_id=7&symbol=QQQ-270115-500-C&limit=200")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    assert_eq!(
        response.headers().get("x-options-has-more").unwrap(),
        "false"
    );
    let body: serde_json::Value = actix_web::test::read_body_json(response).await;
    let rows = body.as_array().unwrap();
    assert_eq!(150, rows.len());
    let returned_ids: std::collections::HashSet<u128> = rows
        .iter()
        .map(|row| row["order"]["id"].as_str().unwrap().parse().unwrap())
        .collect();
    assert_eq!(returned_ids, a_ids.iter().copied().collect());

    // Cursor pagination across 150 orders in pages of 50.
    let mut paged_ids = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..5 {
        let uri = match &cursor {
            Some(before) => format!(
                "/options/v1/orders?user_id=7&symbol=QQQ-270115-500-C&limit=50&before={before}"
            ),
            None => "/options/v1/orders?user_id=7&symbol=QQQ-270115-500-C&limit=50".to_string(),
        };
        let response = actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::get().uri(&uri).to_request(),
        )
        .await;
        assert_eq!(actix_web::http::StatusCode::OK, response.status());
        let next = response
            .headers()
            .get("x-options-next-before")
            .map(|value| value.to_str().unwrap().to_string());
        let body: serde_json::Value = actix_web::test::read_body_json(response).await;
        let page = body.as_array().unwrap();
        if page.is_empty() {
            break;
        }
        for row in page {
            paged_ids.push(
                row["order"]["id"]
                    .as_str()
                    .unwrap()
                    .parse::<u128>()
                    .unwrap(),
            );
        }
        cursor = next;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(150, paged_ids.len());
    assert_eq!(
        paged_ids
            .iter()
            .copied()
            .collect::<std::collections::HashSet<_>>(),
        a_ids.iter().copied().collect()
    );

    // Underlying + side, group and expiry scopes intersect and stay isolated.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/orders?user_id=7&underlying=QQQ&side=SELL&limit=200")
            .to_request(),
    )
    .await;
    let body: serde_json::Value = actix_web::test::read_body_json(response).await;
    let ids: std::collections::HashSet<u128> = body
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["order"]["id"].as_str().unwrap().parse().unwrap())
        .collect();
    assert_eq!(ids, std::collections::HashSet::from([b_sell, c_sell]));
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/orders?user_id=7&group=SPY-270115&limit=200")
            .to_request(),
    )
    .await;
    let body: serde_json::Value = actix_web::test::read_body_json(response).await;
    let ids: std::collections::HashSet<u128> = body
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["order"]["id"].as_str().unwrap().parse().unwrap())
        .collect();
    assert_eq!(ids, std::collections::HashSet::from([d_buy, d_sell]));
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!(
                "/options/v1/orders?user_id=7&expiry_ts={e2}&limit=200"
            ))
            .to_request(),
    )
    .await;
    let body: serde_json::Value = actix_web::test::read_body_json(response).await;
    let ids: std::collections::HashSet<u128> = body
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["order"]["id"].as_str().unwrap().parse().unwrap())
        .collect();
    assert_eq!(ids, std::collections::HashSet::from([c_buy, c_sell]));
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/orders?user_id=7&limit=1000")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::BAD_REQUEST, response.status());

    // eapi openOrders returns every open order on a contract (>128), with no
    // duplicate rows from per-target iteration.
    let query = signed("bff-secret", "symbol=QQQ-270115-500-C");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/openOrders?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let open: serde_json::Value = actix_web::test::read_body_json(response).await;
    let open_rows = open.as_array().unwrap();
    assert_eq!(150, open_rows.len());
    let open_ids: std::collections::HashSet<u64> = open_rows
        .iter()
        .map(|row| row["orderId"].as_u64().unwrap())
        .collect();
    assert_eq!(150, open_ids.len());

    // Symbol scope cancels all 150 orders on that contract (paged past 128),
    // never the other strikes, expiry or SPY underlying.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/options/v1/orders/cancel-all?symbol=QQQ-270115-500-C&user_id=7")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::ACCEPTED, response.status());
    let body: serde_json::Value = actix_web::test::read_body_json(response).await;
    let cancelled = body["cancelled"].as_array().unwrap();
    assert_eq!(cancelled.len(), 150);
    assert!(cancelled.iter().all(|entry| entry["code"] == 0
        && entry.get("orderId").is_some()
        && entry.get("clientOrderId").is_some()
        && entry["status"] == "PENDING_CANCEL"));
    let cancelled_ids: std::collections::HashSet<u128> = cancelled
        .iter()
        .map(|entry| entry["intentId"].as_str().unwrap().parse().unwrap())
        .collect();
    assert_eq!(cancelled_ids, a_ids.iter().copied().collect());
    assert!(body["errors"].as_array().unwrap().is_empty());
    for id in &a_ids {
        assert!(cancel_pending(&option, *id).await);
    }
    for id in [b_buy, b_sell, c_buy, c_sell, d_buy, d_sell] {
        assert!(!cancel_pending(&option, id).await, "order {id} leaked");
    }

    // A repeat sees the same orders as already pending, not as new cancels.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/options/v1/orders/cancel-all?symbol=QQQ-270115-500-C&user_id=7")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::ACCEPTED, response.status());
    let body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert!(body["cancelled"].as_array().unwrap().is_empty());
    assert_eq!(body["pending"].as_array().unwrap().len(), 150);

    // Underlying + side scope cancels only SELL orders on QQQ, leaving SPY and
    // QQQ BUY orders untouched.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::delete()
            .uri("/options/v1/orders?underlying=QQQ&side=SELL&user_id=7")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let body: serde_json::Value = actix_web::test::read_body_json(response).await;
    let cancelled_ids: std::collections::HashSet<u128> = body["cancelled"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["intentId"].as_str().unwrap().parse().unwrap())
        .collect();
    assert_eq!(
        cancelled_ids,
        std::collections::HashSet::from([b_sell, c_sell])
    );
    assert!(body["errors"].as_array().unwrap().is_empty());
    assert!(cancel_pending(&option, b_sell).await);
    assert!(cancel_pending(&option, c_sell).await);
    assert!(!cancel_pending(&option, b_buy).await);
    assert!(!cancel_pending(&option, c_buy).await);
    assert!(!cancel_pending(&option, d_buy).await);
    assert!(!cancel_pending(&option, d_sell).await);

    // eapi allOpenOrders is scoped to the requested symbol as well.
    let query = signed("bff-secret", "symbol=QQQ-270116-500-C");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::delete()
            .uri(&format!("/eapi/v1/allOpenOrders?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let body: serde_json::Value = actix_web::test::read_body_json(response).await;
    let cancelled_ids: Vec<u128> = body["cancelled"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["intentId"].as_str().unwrap().parse().unwrap())
        .collect();
    assert_eq!(cancelled_ids, vec![c_buy]);
    assert_eq!(body["pending"].as_array().unwrap().len(), 1);
    assert!(cancel_pending(&option, c_buy).await);
    assert!(!cancel_pending(&option, b_buy).await);
    assert!(!cancel_pending(&option, d_buy).await);
    assert!(!cancel_pending(&option, d_sell).await);

    // allOpenOrdersByUnderlying walks every QQQ contract and reports pending
    // orders separately; SPY stays untouched.
    let query = signed("bff-secret", "underlying=QQQ");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::delete()
            .uri(&format!("/eapi/v1/allOpenOrdersByUnderlying?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let body: serde_json::Value = actix_web::test::read_body_json(response).await;
    let cancelled_ids: Vec<u128> = body["cancelled"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["intentId"].as_str().unwrap().parse().unwrap())
        .collect();
    assert_eq!(cancelled_ids, vec![b_buy]);
    assert_eq!(body["pending"].as_array().unwrap().len(), 153);
    assert!(body["errors"].as_array().unwrap().is_empty());
    assert!(cancel_pending(&option, b_buy).await);
    assert!(!cancel_pending(&option, d_buy).await);
    assert!(!cancel_pending(&option, d_sell).await);

    // Group and expiry filters resolve only the matching contracts.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::delete()
            .uri("/options/v1/orders?group=SPY-270115&user_id=7")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(body["cancelled"].as_array().unwrap().len(), 2);
    assert!(cancel_pending(&option, d_buy).await);
    assert!(cancel_pending(&option, d_sell).await);

    let mut fresh = Vec::new();
    let b_fresh = 14_000u128;
    let c_fresh = 14_001u128;
    fresh.push(place_option_command(
        &specs[1],
        7,
        "b-fresh",
        b_fresh,
        24_000,
        matchengine_options_ledger::types::OrderSide::Buy,
        price,
        volume,
        now,
    ));
    fresh.push(place_option_command(
        &specs[2],
        7,
        "c-fresh",
        c_fresh,
        24_001,
        matchengine_options_ledger::types::OrderSide::Buy,
        price,
        volume,
        now,
    ));
    submit_commands(&option, fresh).await;
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::delete()
            .uri(&format!("/options/v1/orders?expiry_ts={e2}&user_id=7"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let body: serde_json::Value = actix_web::test::read_body_json(response).await;
    let cancelled_ids: Vec<u128> = body["cancelled"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["intentId"].as_str().unwrap().parse().unwrap())
        .collect();
    assert_eq!(cancelled_ids, vec![c_fresh]);
    assert!(cancel_pending(&option, c_fresh).await);
    assert!(!cancel_pending(&option, b_fresh).await);

    // The shared per-order scope guard also rejects an empty filter.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/options/v1/orders/cancel-all?user_id=7")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::BAD_REQUEST, response.status());

    // EAPI batch cap is raised above the old 10-order limit.
    let batch: Vec<serde_json::Value> = (0..11)
        .map(|index| {
            serde_json::json!({
                "symbol": "QQQ-270115-510-C",
                "side": "BUY",
                "type": "LIMIT",
                "timeInForce": "GTC",
                "quantity": "1",
                "price": "1",
                "newClientOrderId": format!("batch-cap-{index}")
            })
        })
        .collect();
    let orders = serde_urlencoded::to_string([(
        "orders",
        serde_json::Value::Array(batch).to_string().as_str(),
    )])
    .unwrap();
    let query = signed("bff-secret", &orders);
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri(&format!("/eapi/v1/batchOrders?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let rows: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(rows.as_array().unwrap().len(), 11);
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .all(|row| row["orderId"].is_u64() && row.get("code").is_none())
    );

    // #63d: underlying-wide positions/account/margin across two QQQ expiries
    // while a SPY position stays outside the scope.
    let pos_buy = 15_000u128;
    let pos_sell = 15_001u128;
    let pos_spy = 15_002u128;
    submit_commands(
        &option,
        vec![
            place_option_command(
                &specs[1],
                7,
                "pos-qqq-e1",
                pos_buy,
                30_000,
                matchengine_options_ledger::types::OrderSide::Buy,
                price,
                volume,
                now,
            ),
            place_option_command(
                &specs[2],
                7,
                "pos-qqq-e2",
                pos_sell,
                30_001,
                matchengine_options_ledger::types::OrderSide::Sell,
                price,
                volume,
                now,
            ),
            place_option_command(
                &specs[3],
                7,
                "pos-spy",
                pos_spy,
                30_002,
                matchengine_options_ledger::types::OrderSide::Buy,
                price,
                volume,
                now,
            ),
        ],
    )
    .await;
    submit_commands(
        &option,
        vec![
            OptionCommand::BindOptionOrder {
                order_id: pos_buy,
                engine_id: 1,
                engine_sequence: 9_001,
            },
            OptionCommand::BindOptionOrder {
                order_id: pos_sell,
                engine_id: 1,
                engine_sequence: 9_002,
            },
            OptionCommand::BindOptionOrder {
                order_id: pos_spy,
                engine_id: 1,
                engine_sequence: 9_003,
            },
        ],
    )
    .await;
    let fill_event = |log_index: u64,
                      sequence: u64,
                      side: matchengine_options_ledger::types::OrderSide|
     -> matchengine_options_ledger::types::OptionEvent {
        matchengine_options_ledger::types::OptionEvent {
            event_id: matchengine_raft::match_result::EventId {
                log_index,
                ordinal: 0,
            },
            kind: matchengine_options_ledger::types::OptionEventKind::Fill,
            order_sequence: sequence,
            counterparty_sequence: None,
            previous_sequence: None,
            side,
            price,
            volume,
            notional: Fixed::from_units(100),
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
        }
    };
    for (target_id, log_index, sequence, side) in [
        (
            2u64,
            901u64,
            9_001u64,
            matchengine_options_ledger::types::OrderSide::Buy,
        ),
        (
            3,
            902,
            9_002,
            matchengine_options_ledger::types::OrderSide::Sell,
        ),
        (
            4,
            903,
            9_003,
            matchengine_options_ledger::types::OrderSide::Buy,
        ),
    ] {
        submit_commands(
            &option,
            vec![OptionCommand::ApplyOptionEvents {
                target: target_id,
                engine_id: 1,
                events: Arc::new(vec![fill_event(log_index, sequence, side)]),
            }],
        )
        .await;
    }

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/positions?user_id=7&underlying=QQQ")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let positions: serde_json::Value = actix_web::test::read_body_json(response).await;
    let position_rows = positions.as_array().unwrap();
    assert_eq!(2, position_rows.len());
    let position_contracts: std::collections::HashSet<u32> = position_rows
        .iter()
        .map(|row| row["position"]["contract"].as_u64().unwrap() as u32)
        .collect();
    assert_eq!(
        position_contracts,
        std::collections::HashSet::from([2u32, 3u32])
    );

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/account?user_id=7&underlying=QQQ")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let account: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!("QQQUSD", account["underlying"]);
    assert_eq!(quote, account["asset"].as_u64().unwrap() as u32);
    assert_eq!(2, account["positions"].as_array().unwrap().len());
    assert_eq!(
        asset_id("QQQ"),
        account["margin"]["underlying_id"].as_u64().unwrap() as u32
    );
    let initial_margin: Fixed = account["margin"]["initial_margin"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(initial_margin > Fixed::ZERO);
    assert!(account["account"]["available"].is_string());
    assert!(account["seq"].as_u64().is_some());

    // Native options batch placement crosses contract targets on one ledger:
    // each valid ticket reserves one intent through the shared SubmitBatch
    // path and preserves request order in the response rows.
    let symbol_500 = crate::options_flow::option_symbol_parts(
        "QQQ",
        e1,
        Fixed::from_units(500),
        OptionRight::Call,
    );
    let symbol_510 = crate::options_flow::option_symbol_parts(
        "QQQ",
        e1,
        Fixed::from_units(510),
        OptionRight::Call,
    );
    let native_batch = serde_json::json!({
        "orders": [
            {
                "symbol": symbol_500,
                "user_id": 7,
                "side": "buy",
                "price": "1",
                "volume": "1",
                "client_order_id": "native-batch-1"
            },
            {
                "symbol": symbol_510,
                "user_id": 7,
                "side": "buy",
                "price": "1",
                "volume": "1",
                "client_order_id": "native-batch-2"
            }
        ]
    });
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/options/v1/orders/batch")
            .set_json(native_batch)
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let batch_body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(batch_body["schema_version"], 3);
    assert_eq!(batch_body["product"], "options");
    assert_eq!(batch_body["target"], "");
    assert!(batch_body["bind_error"].is_string());
    let batch_rows = batch_body["results"].as_array().unwrap();
    assert_eq!(batch_rows.len(), 2);
    for (index, row) in batch_rows.iter().enumerate() {
        assert!(row["error"].is_null(), "{row}");
        assert_eq!(row["state"], "pending_submit");
        assert_eq!(row["status"], "PENDING_NEW");
        assert_eq!(row["product"], "options");
        assert_eq!(
            row["client_order_id"],
            format!("native-batch-{}", index + 1)
        );
        assert_eq!(
            row["target"],
            if index == 0 {
                symbol_500.clone()
            } else {
                symbol_510.clone()
            }
        );
        let order_id: u128 = row["intent_id"].as_str().unwrap().parse().unwrap();
        let view = option.order(order_id).await.unwrap().unwrap();
        assert_eq!(view.order.user, 7);
        assert_eq!(view.order.contract, u32::try_from(index + 1).unwrap());
        assert_eq!(
            view.client_order_id.as_deref(),
            Some(format!("native-batch-{}", index + 1).as_str())
        );
    }

    // Duplicate client ids fail the whole native batch before any reserve;
    // malformed row input stays item-local while valid peers proceed.
    let duplicate = serde_json::json!({
        "orders": [
            {
                "symbol": symbol_500,
                "user_id": 7,
                "side": "buy",
                "price": "1",
                "volume": "1",
                "client_order_id": "native-dup"
            },
            {
                "symbol": symbol_500,
                "user_id": 7,
                "side": "buy",
                "price": "1",
                "volume": "1",
                "client_order_id": "native-dup"
            }
        ]
    });
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/options/v1/orders/batch")
            .set_json(duplicate)
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::BAD_REQUEST, response.status());
    let mixed = serde_json::json!({
        "orders": [
            {
                "symbol": "QQQ-000000-500-C",
                "user_id": 7,
                "side": "buy",
                "price": "1",
                "volume": "1",
                "client_order_id": "native-bad-symbol"
            },
            {
                "symbol": symbol_510,
                "user_id": 7,
                "side": "buy",
                "price": "1",
                "volume": "1",
                "client_order_id": "native-good-after-bad"
            }
        ]
    });
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/options/v1/orders/batch")
            .set_json(mixed)
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let mixed_body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(mixed_body["target"], symbol_510);
    assert!(
        mixed_body["results"][0]["error"]
            .as_str()
            .unwrap()
            .contains("batch item 0")
    );
    assert!(mixed_body["results"][1]["error"].is_null());

    // #67g: explicit batch cancel groups orders across contracts on one
    // ledger, preserves request order and reports unknown/mismatched rows
    // item-locally. Without a dispatcher `wait_ms=0` reports PENDING_CANCEL.
    let bc_a = 16_000u128;
    let bc_b = 16_001u128;
    let bc_c = 16_002u128;
    submit_commands(
        &option,
        vec![
            place_option_command(
                &specs[0],
                7,
                "bc-a",
                bc_a,
                41_000,
                matchengine_options_ledger::types::OrderSide::Buy,
                price,
                volume,
                now,
            ),
            place_option_command(
                &specs[1],
                7,
                "bc-b",
                bc_b,
                41_001,
                matchengine_options_ledger::types::OrderSide::Buy,
                price,
                volume,
                now,
            ),
            place_option_command(
                &specs[1],
                7,
                "bc-c",
                bc_c,
                41_002,
                matchengine_options_ledger::types::OrderSide::Buy,
                price,
                volume,
                now,
            ),
        ],
    )
    .await;
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/options/v1/orders/cancel/batch")
            .set_json(serde_json::json!({
                "user_id": 7,
                "orders": [
                    {"order_id": bc_a.to_string(), "symbol": symbol_500},
                    {"order_id": bc_b, "symbol": symbol_510},
                    {"order_id": bc_c.to_string(), "symbol": symbol_500},
                    {"order_id": "16999", "symbol": symbol_500},
                ],
            }))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(body["product"], "options");
    assert_eq!("", body["target"]);
    let rows = body["results"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["intent_id"], bc_a.to_string());
    assert_eq!(rows[0]["status"], "PENDING_CANCEL");
    assert_eq!(rows[1]["status"], "PENDING_CANCEL");
    assert_eq!(rows[2]["status"], "REJECTED");
    assert!(
        rows[2]["error"]
            .as_str()
            .unwrap()
            .contains("does not belong")
    );
    assert_eq!(rows[3]["status"], "REJECTED");
    assert!(
        rows[3]["error"]
            .as_str()
            .unwrap()
            .contains("unknown options order")
    );
    assert!(cancel_pending(&option, bc_a).await);
    assert!(cancel_pending(&option, bc_b).await);
    assert!(!cancel_pending(&option, bc_c).await);
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/options/v1/orders/cancel/batch")
            .set_json(serde_json::json!({
                "user_id": 8,
                "symbol": symbol_500,
                "orders": [{"order_id": bc_a.to_string()}],
            }))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(body["results"][0]["status"], "REJECTED");
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/options/v1/orders/cancel/batch")
            .set_json(serde_json::json!({
                "user_id": 7,
                "orders": [],
            }))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::BAD_REQUEST, response.status());

    // EAPI batchOrders shares the same grouped SubmitBatch path across
    // contracts and keeps one result row per requested order.
    let eapi_batch = serde_json::json!([
        {
            "symbol": symbol_500,
            "side": "BUY",
            "type": "LIMIT",
            "timeInForce": "GTC",
            "quantity": "1",
            "price": "1",
            "newClientOrderId": "eapi-cross-1"
        },
        {
            "symbol": symbol_510,
            "side": "BUY",
            "type": "LIMIT",
            "timeInForce": "GTC",
            "quantity": "1",
            "price": "1",
            "newClientOrderId": "eapi-cross-2"
        }
    ]);
    let orders =
        serde_urlencoded::to_string([("orders", eapi_batch.to_string().as_str())]).unwrap();
    let query = signed("bff-secret", &orders);
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri(&format!("/eapi/v1/batchOrders?{query}"))
            .insert_header(("X-MBX-APIKEY", "bff-secret"))
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let cross_rows: serde_json::Value = actix_web::test::read_body_json(response).await;
    let cross_rows = cross_rows.as_array().unwrap();
    assert_eq!(cross_rows.len(), 2);
    assert!(
        cross_rows
            .iter()
            .all(|row| row["orderId"].is_u64() && row.get("code").is_none()),
        "{cross_rows:?}"
    );
    assert_eq!(cross_rows[0]["symbol"], symbol_500);
    assert_eq!(cross_rows[1]["symbol"], symbol_510);
}
