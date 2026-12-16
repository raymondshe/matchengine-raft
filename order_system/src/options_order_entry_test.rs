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
use matchengine_raft::order_book::SymbolConfig;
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
        price_decimals: None,
        price_tick: None,
        quantity_decimals: None,
        quantity_step: None,
        quote_decimals: None,
        order_entry: Some(OrderEntryMode::Ledger),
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
            .service(crate::options_api::amend_handler)
            .service(crate::options_api::contract_handler)
            .service(crate::options_api::chain_handler)
            .service(crate::options_api::mark_handler)
            .service(crate::options_api::orders_handler)
            .service(crate::options_api::settlement_handler)
            .service(crate::options_api::margin_quote_handler)
            .service(crate::options_api::cancel_all_handler)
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

    // The terminal addresses the contract by its public symbol; the internal
    // target id still works for operator scripts.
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

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/chain?target=qqq-options&limit=10&right=call")
            .to_request(),
    )
    .await;
    assert_eq!(actix_web::http::StatusCode::OK, response.status());
    let chain_body: serde_json::Value = actix_web::test::read_body_json(response).await;
    assert_eq!(chain_body["contracts"].as_array().unwrap().len(), 1);
    assert_eq!(chain_body["contracts"][0]["contract"], CONTRACT);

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

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::delete()
            .uri(&format!("/options/v1/orders/{resting_id}"))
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
    // BFF target extensions consumed by the terminal's exchangeInfo catalog.
    assert_eq!("QQQ-270115-500-C", symbols[0]["targetId"]);
    assert_eq!(1, symbols[0]["contractId"]);
    assert_eq!("qqq-options", symbols[0]["marketDataSymbol"]);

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
    assert_eq!(1, trades.as_array().unwrap().len());
    assert_eq!("100", trades[0]["price"]);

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
    assert_eq!(1, trades.as_array().unwrap().len());
    assert_eq!("1", trades[0]["quantity"]);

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
    assert!(
        state["state"]["transfers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["transfer_id"].as_str() == Some(&transfer_id))
    );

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
    assert_eq!(
        overview["account"]["available"],
        state["state"]["account"]["available"]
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

    let _ = dispatch_tx.send(());
    let _ = ingest_tx.send(());
    let _ = dispatch_task.await;
    let _ = ingest_task.await;
    let _ = engine.shutdown().await;
}
