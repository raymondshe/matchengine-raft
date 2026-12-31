//! REST market-data contract fixtures for the Binance-shaped BFF routes (#63j).

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use actix_web::HttpRequest;
use actix_web::HttpResponse;
use actix_web::http::StatusCode;
use actix_web::web;
use matchengine_perp_ledger::mark::MarkView;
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
use serde_json::Value;
use serde_json::json;

use matchengine_raft::network::api::EventsRequest;

use crate::eapi::OptionsApiState;
use crate::freeze::Product;
use crate::state::DemoApp;
use crate::state::OrderEntryMode;
use crate::state::TargetSpec;

const ENGINE_ADDR: &str = "127.0.0.1:24998";
const ENGINE_ID: u64 = 1;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-bff-market-data-{label}-{}-{nanos}-{counter}",
        std::process::id()
    ))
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

fn target(id: &str, product: Product) -> TargetSpec {
    TargetSpec {
        id: id.to_string(),
        label: id.to_uppercase(),
        engine: ENGINE_ADDR.to_string(),
        engine_id: ENGINE_ID,
        product,
        phase: "trading".to_string(),
        chain_revision: 0,
        group: String::new(),
        engine_members: Vec::new(),
        ledger_addr: None,
        ledger_target: None,
        order_entry: Some(OrderEntryMode::Inline),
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
        ledger_shards: Vec::new(),
        perp_ledger_shards: Vec::new(),
        projection_stream: None,
        perp_projection_stream: None,
        market_hours: None,
    }
}

#[derive(Default)]
struct MockMarketData {
    seen: Mutex<Vec<String>>,
}

async fn mock_klines(state: web::Data<MockMarketData>, request: HttpRequest) -> HttpResponse {
    state
        .seen
        .lock()
        .unwrap()
        .push(request.query_string().to_string());
    HttpResponse::Ok().json(json!([[
        1_700_000_000_000u64,
        "100.00",
        "101.00",
        "99.00",
        "100.50",
        "5.00",
        1_700_000_059_999u64,
        "500.00",
        5,
        "2.50",
        "250.00",
        "0"
    ]]))
}

async fn mock_premium(state: web::Data<MockMarketData>, request: HttpRequest) -> HttpResponse {
    state
        .seen
        .lock()
        .unwrap()
        .push(request.query_string().to_string());
    HttpResponse::Ok().json(json!({
        "symbol": "btcusdt-perp",
        "markPrice": "106",
        "indexPrice": "105",
        "estimatedSettlePrice": "105",
        "lastFundingRate": "0.0002",
        "nextFundingTime": 1_800_000_100_000u64,
        "time": 1_799_999_100_000u64,
        "openInterest": "15",
        "insuranceBalance": "36",
        "fundingEpoch": 4,
        "epoch": 8,
        "healthy": true,
        "reason": "",
        "sources": ["mock"]
    }))
}

fn mark_view() -> MarkView {
    MarkView {
        instrument: 1,
        epoch: 7,
        mark: Fixed::from_units(105),
        index: Fixed::from_units(104),
        price_1: Fixed::from_units(105),
        price_2: Fixed::from_units(105),
        price_3: Fixed::from_units(105),
        basis_ema: Fixed::from_units(1),
        funding_rate: Fixed::from_units(1) / Fixed::from_units(10_000),
        next_funding_ms: 1_800_000_000_000,
        open_interest: Fixed::from_units(12),
        insurance_balance: Fixed::from_units(34),
        funding_epoch: 3,
        timestamp_ms: 1_799_999_000_000,
        healthy: true,
        reason: String::new(),
        sources: vec!["binance".to_string(), "okx".to_string()],
    }
}

async fn mock_mark() -> HttpResponse {
    HttpResponse::Ok().json(mark_view())
}

fn order(side: OrderSide, price: i128, volume: i128) -> Order {
    let mut order = Order::new(side, Fixed::from_units(price), Fixed::from_units(volume), 0);
    order.symbol_id = 1;
    order
}

#[actix_web::test]
async fn spot_and_perp_market_data_rest_endpoints_match_contracts() {
    let engine_dir = unique_dir("engine");
    std::fs::create_dir_all(&engine_dir).unwrap();
    let engine = build_match_engine_node(
        ENGINE_ID,
        ENGINE_ADDR.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_dir).with_instance_prefix("bff-market-data"),
    )
    .await
    .unwrap();
    let engine_client =
        MatchEngineClient::<MatchEngineTypeConfig>::new(ENGINE_ID, ENGINE_ADDR.to_string());
    engine_client.init().await.unwrap().unwrap();
    wait_engine_leader(&engine_client).await;
    engine_client
        .provision_symbol(SymbolConfig::new(1, 2, 4).unwrap())
        .await
        .unwrap()
        .unwrap();

    // One resting maker, one taker fill, then a two-sided book for depth and
    // ticker projections.
    engine_client
        .write(&MatchEngineRequest::Place {
            order: order(OrderSide::Buy, 100, 1),
            client_order_id: None,
        })
        .await
        .unwrap()
        .unwrap();
    engine_client
        .write(&MatchEngineRequest::Place {
            order: order(OrderSide::Sell, 100, 1),
            client_order_id: None,
        })
        .await
        .unwrap()
        .unwrap();
    engine_client
        .write(&MatchEngineRequest::Place {
            order: order(OrderSide::Buy, 99, 2),
            client_order_id: None,
        })
        .await
        .unwrap()
        .unwrap();
    engine_client
        .write(&MatchEngineRequest::Place {
            order: order(OrderSide::Sell, 101, 2),
            client_order_id: None,
        })
        .await
        .unwrap()
        .unwrap();

    // Wait for the fill event to be visible on the event feed.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let page = engine_client
            .events(&EventsRequest {
                after: None,
                limit: Some(100),
                wait_ms: Some(0),
            })
            .await
            .unwrap()
            .unwrap();
        if page
            .events
            .iter()
            .any(|event| event.kind == matchengine_raft::match_result::MatchEventKind::Fill)
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "fill event was not committed"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let md_state = web::Data::new(MockMarketData::default());
    let kline_state = md_state.clone();
    let md_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let md_addr = md_listener.local_addr().unwrap();
    let md_server = actix_web::HttpServer::new(move || {
        actix_web::App::new()
            .app_data(kline_state.clone())
            .service(web::resource("/klines").route(web::get().to(mock_klines)))
            .service(web::resource("/fapi/v1/premiumIndex").route(web::get().to(mock_premium)))
    })
    .workers(1)
    .listen(md_listener)
    .unwrap()
    .run();
    let md_handle = tokio::spawn(md_server);
    let mark_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mark_addr = mark_listener.local_addr().unwrap();
    let mark_server = actix_web::HttpServer::new(move || {
        actix_web::App::new().service(web::resource("/v1/mark/1").route(web::get().to(mock_mark)))
    })
    .workers(1)
    .listen(mark_listener)
    .unwrap()
    .run();
    let mark_handle = tokio::spawn(mark_server);

    let mut spot = target("btcusdt", Product::Spot);
    spot.market_data_addr = Some(format!("http://{md_addr}"));
    spot.market_data_symbol = Some("btcusdt".to_string());
    let mut perp = target("btcusdt-perp", Product::Perpetual);
    perp.perp_ledger_addr = Some("http://127.0.0.1:1".to_string());
    perp.perp_instrument = Some(1);
    perp.perp_target = Some(1);
    perp.perp_mark_addr = Some(format!("http://{mark_addr}"));
    perp.market_data_addr = Some(format!("http://{md_addr}"));
    perp.market_data_symbol = Some("btcusdt-perp".to_string());

    let demo = DemoApp::new_with_config(vec![spot, perp], OrderEntryMode::Inline, Duration::ZERO);
    let state = web::Data::new(OptionsApiState::new(&[], true).unwrap());
    let app = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(web::Data::new(demo))
            .app_data(state)
            .service(crate::market_data_api::spot_depth)
            .service(crate::market_data_api::spot_trades)
            .service(crate::market_data_api::spot_historical_trades)
            .service(crate::market_data_api::spot_agg_trades)
            .service(crate::market_data_api::spot_klines)
            .service(crate::market_data_api::spot_ticker_24hr)
            .service(crate::market_data_api::spot_ticker_book)
            .service(crate::market_data_api::perp_depth)
            .service(crate::market_data_api::perp_trades)
            .service(crate::market_data_api::perp_historical_trades)
            .service(crate::market_data_api::perp_agg_trades)
            .service(crate::market_data_api::perp_klines)
            .service(crate::market_data_api::perp_ticker_24hr)
            .service(crate::market_data_api::perp_ticker_book)
            .service(crate::market_data_api::perp_premium_index)
            .service(crate::market_data_api::perp_funding_rate)
            .service(crate::market_data_api::perp_open_interest),
    )
    .await;

    // Depth: both sides from the replicated book with lastUpdateId.
    for uri in [
        "/api/v3/depth?symbol=BTCUSDT&limit=10",
        "/fapi/v1/depth?symbol=BTCUSDT&limit=10",
    ] {
        let response = actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::get().uri(uri).to_request(),
        )
        .await;
        assert_eq!(StatusCode::OK, response.status(), "{uri}");
        let body: Value = actix_web::test::read_body_json(response).await;
        assert_eq!("99", body["bids"][0][0], "{uri}: {body}");
        assert_eq!("2", body["bids"][0][1], "{uri}: {body}");
        assert_eq!("101", body["asks"][0][0], "{uri}: {body}");
        assert_eq!("2", body["asks"][0][1], "{uri}: {body}");
        assert!(
            body["lastUpdateId"].as_u64().is_some_and(|value| value > 0),
            "{uri}: {body}"
        );
    }
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/api/v3/depth?symbol=NOPE")
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::BAD_REQUEST, response.status());
    let body: Value = actix_web::test::read_body_json(response).await;
    assert_eq!(-1121, body["code"]);
    assert_eq!("invalid_symbol", body["kind"]);
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/fapi/v1/depth")
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::BAD_REQUEST, response.status());
    let body: Value = actix_web::test::read_body_json(response).await;
    assert_eq!(-1102, body["code"]);
    assert_eq!("missing_parameter", body["kind"]);

    // Trades and aggregate trades (oldest-first, real fill fields).
    for uri in [
        "/api/v3/trades?symbol=BTCUSDT&limit=10",
        "/fapi/v1/trades?symbol=BTCUSDT&limit=10",
    ] {
        let response = actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::get().uri(uri).to_request(),
        )
        .await;
        assert_eq!(StatusCode::OK, response.status(), "{uri}");
        let rows: Value = actix_web::test::read_body_json(response).await;
        let rows = rows.as_array().unwrap();
        assert_eq!(1, rows.len(), "{uri}: {rows:?}");
        assert_eq!("100", rows[0]["price"], "{uri}");
        assert_eq!("1", rows[0]["qty"], "{uri}");
        assert_eq!("100", rows[0]["quoteQty"], "{uri}");
        assert_eq!(true, rows[0]["isBuyerMaker"], "{uri}");
        assert!(rows[0]["id"].as_u64().unwrap() > 0, "{uri}");
        assert!(rows[0]["time"].as_u64().unwrap() > 0, "{uri}");
    }
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/api/v3/trades?symbol=BTCUSDT&limit=10")
            .to_request(),
    )
    .await;
    let rows: Value = actix_web::test::read_body_json(response).await;
    let trade_id = rows[0]["id"].as_u64().unwrap();
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!(
                "/api/v3/historicalTrades?symbol=BTCUSDT&fromId={trade_id}&limit=10"
            ))
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::OK, response.status());
    let rows: Value = actix_web::test::read_body_json(response).await;
    assert_eq!(1, rows.as_array().unwrap().len());
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!(
                "/fapi/v1/historicalTrades?symbol=BTCUSDT&fromId={}&limit=10",
                trade_id + 1
            ))
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::OK, response.status());
    let rows: Value = actix_web::test::read_body_json(response).await;
    assert!(rows.as_array().unwrap().is_empty());

    for uri in [
        "/api/v3/aggTrades?symbol=BTCUSDT&limit=10",
        "/fapi/v1/aggTrades?symbol=BTCUSDT&limit=10",
    ] {
        let response = actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::get().uri(uri).to_request(),
        )
        .await;
        assert_eq!(StatusCode::OK, response.status(), "{uri}");
        let rows: Value = actix_web::test::read_body_json(response).await;
        let rows = rows.as_array().unwrap();
        assert_eq!(1, rows.len(), "{uri}: {rows:?}");
        assert_eq!("100", rows[0]["p"], "{uri}");
        assert_eq!("1", rows[0]["q"], "{uri}");
        assert_eq!(trade_id, rows[0]["f"].as_u64().unwrap(), "{uri}");
        assert_eq!(trade_id, rows[0]["l"].as_u64().unwrap(), "{uri}");
        assert_eq!(true, rows[0]["m"], "{uri}");
        assert!(rows[0]["a"].as_u64().unwrap() > 0, "{uri}");
    }

    // Ticker and book ticker snapshots.
    for (ticker_uri, book_uri) in [
        (
            "/api/v3/ticker/24hr?symbol=BTCUSDT",
            "/api/v3/ticker/bookTicker?symbol=BTCUSDT",
        ),
        (
            "/fapi/v1/ticker/24hr?symbol=BTCUSDT",
            "/fapi/v1/ticker/bookTicker?symbol=BTCUSDT",
        ),
    ] {
        let response = actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::get()
                .uri(ticker_uri)
                .to_request(),
        )
        .await;
        assert_eq!(StatusCode::OK, response.status(), "{ticker_uri}");
        let ticker: Value = actix_web::test::read_body_json(response).await;
        let expected_symbol = if ticker_uri.starts_with("/fapi/") {
            "BTCUSDT-PERP"
        } else {
            "BTCUSDT"
        };
        assert_eq!(expected_symbol, ticker["symbol"], "{ticker}");
        assert_eq!("100", ticker["lastPrice"], "{ticker}");
        assert_eq!("100", ticker["openPrice"], "{ticker}");
        assert_eq!("100", ticker["highPrice"], "{ticker}");
        assert_eq!("100", ticker["lowPrice"], "{ticker}");
        assert_eq!("99", ticker["bidPrice"], "{ticker}");
        assert_eq!("2", ticker["bidQty"], "{ticker}");
        assert_eq!("101", ticker["askPrice"], "{ticker}");
        assert_eq!("2", ticker["askQty"], "{ticker}");
        assert_eq!("1", ticker["volume"], "{ticker}");
        assert_eq!("100", ticker["quoteVolume"], "{ticker}");
        assert_eq!(1, ticker["count"].as_u64().unwrap(), "{ticker}");

        let response = actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::get()
                .uri(book_uri)
                .to_request(),
        )
        .await;
        assert_eq!(StatusCode::OK, response.status(), "{book_uri}");
        let book: Value = actix_web::test::read_body_json(response).await;
        let expected_symbol = if book_uri.starts_with("/fapi/") {
            "BTCUSDT-PERP"
        } else {
            "BTCUSDT"
        };
        assert_eq!(expected_symbol, book["symbol"], "{book}");
        assert_eq!("99", book["bidPrice"], "{book}");
        assert_eq!("2", book["bidQty"], "{book}");
        assert_eq!("101", book["askPrice"], "{book}");
        assert_eq!("2", book["askQty"], "{book}");
        assert!(book["lastUpdateId"].as_u64().unwrap() > 0, "{book}");
    }
    for uri in ["/api/v3/ticker/24hr", "/fapi/v1/ticker/24hr"] {
        let response = actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::get().uri(uri).to_request(),
        )
        .await;
        assert_eq!(StatusCode::OK, response.status(), "{uri}");
        let rows: Value = actix_web::test::read_body_json(response).await;
        assert_eq!(1, rows.as_array().unwrap().len(), "{uri}: {rows}");
    }

    // Kline proxy rewrites the public symbol to each target's feed symbol and
    // preserves the response.
    for (uri, feed_symbol) in [
        (
            "/api/v3/klines?symbol=BTCUSDT&interval=1m&limit=5",
            "btcusdt",
        ),
        (
            "/fapi/v1/klines?symbol=BTCUSDT&interval=1m&limit=5",
            "btcusdt-perp",
        ),
    ] {
        let response = actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::get().uri(uri).to_request(),
        )
        .await;
        assert_eq!(StatusCode::OK, response.status(), "{uri}");
        let rows: Value = actix_web::test::read_body_json(response).await;
        assert_eq!("100.50", rows[0][4], "{uri}: {rows}");
        let seen = md_state.seen.lock().unwrap();
        let last = seen
            .iter()
            .rev()
            .find(|query| query.contains("interval=1m"))
            .expect("market-data /klines query");
        let pairs: BTreeMap<String, String> = serde_urlencoded::from_str(last).unwrap();
        assert_eq!(
            Some(&feed_symbol.to_string()),
            pairs.get("symbol"),
            "{last}"
        );
        assert_eq!(Some(&"1m".to_string()), pairs.get("interval"), "{last}");
        assert_eq!(Some(&"5".to_string()), pairs.get("limit"), "{last}");
    }
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/api/v3/klines?symbol=BTCUSDT&interval=1m&limit=0")
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::BAD_REQUEST, response.status());
    let body: Value = actix_web::test::read_body_json(response).await;
    assert_eq!(-1130, body["code"]);
    assert_eq!("invalid_parameter", body["kind"]);

    // Perp mark/funding/open-interest projections from the configured mark
    // service, plus the market-data fallback.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/fapi/v1/premiumIndex?symbol=BTCUSDT")
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::OK, response.status());
    let premium: Value = actix_web::test::read_body_json(response).await;
    assert_eq!("BTCUSDT-PERP", premium["symbol"], "{premium}");
    assert_eq!("105", premium["markPrice"], "{premium}");
    assert_eq!("104", premium["indexPrice"], "{premium}");
    assert_eq!("0.0001", premium["lastFundingRate"], "{premium}");
    assert_eq!(
        1_800_000_000_000u64,
        premium["nextFundingTime"].as_u64().unwrap()
    );
    assert_eq!("12", premium["openInterest"], "{premium}");
    assert_eq!("34", premium["insuranceBalance"], "{premium}");
    assert_eq!(3, premium["fundingEpoch"].as_u64().unwrap());
    assert_eq!(7, premium["epoch"].as_u64().unwrap());
    assert!(premium["healthy"].as_bool().unwrap());
    assert_eq!(1_799_999_000_000u64, premium["time"].as_u64().unwrap());

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/fapi/v1/premiumIndex")
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::OK, response.status());
    let rows: Value = actix_web::test::read_body_json(response).await;
    assert_eq!(1, rows.as_array().unwrap().len());

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/fapi/v1/fundingRate?symbol=BTCUSDT")
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::OK, response.status());
    let rows: Value = actix_web::test::read_body_json(response).await;
    let rows = rows.as_array().unwrap();
    assert_eq!(1, rows.len());
    assert_eq!("BTCUSDT-PERP", rows[0]["symbol"]);
    assert_eq!(
        1_800_000_000_000u64,
        rows[0]["fundingTime"].as_u64().unwrap()
    );
    assert_eq!("0.0001", rows[0]["fundingRate"]);
    assert_eq!("105", rows[0]["markPrice"]);
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/fapi/v1/fundingRate?symbol=BTCUSDT&startTime=1900000000000")
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::OK, response.status());
    let rows: Value = actix_web::test::read_body_json(response).await;
    assert!(rows.as_array().unwrap().is_empty());

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/fapi/v1/openInterest?symbol=BTCUSDT")
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::OK, response.status());
    let open: Value = actix_web::test::read_body_json(response).await;
    assert_eq!("BTCUSDT-PERP", open["symbol"], "{open}");
    assert_eq!("12", open["openInterest"], "{open}");
    assert_eq!(1_799_999_000_000u64, open["time"].as_u64().unwrap());

    // Market-data fallback when no mark service is attached to the target.
    let mut fallback_perp = target("btcusdt-perp", Product::Perpetual);
    fallback_perp.market_data_addr = Some(format!("http://{md_addr}"));
    fallback_perp.market_data_symbol = Some("btcusdt-perp".to_string());
    let fallback =
        DemoApp::new_with_config(vec![fallback_perp], OrderEntryMode::Inline, Duration::ZERO);
    let fallback_app = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(web::Data::new(fallback))
            .app_data(web::Data::new(OptionsApiState::new(&[], true).unwrap()))
            .service(crate::market_data_api::perp_premium_index)
            .service(crate::market_data_api::perp_open_interest),
    )
    .await;
    let response = actix_web::test::call_service(
        &fallback_app,
        actix_web::test::TestRequest::get()
            .uri("/fapi/v1/premiumIndex?symbol=BTCUSDT")
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::OK, response.status());
    let premium: Value = actix_web::test::read_body_json(response).await;
    assert_eq!("106", premium["markPrice"], "{premium}");
    assert_eq!("BTCUSDT-PERP", premium["symbol"], "{premium}");
    assert_eq!("15", premium["openInterest"], "{premium}");
    let response = actix_web::test::call_service(
        &fallback_app,
        actix_web::test::TestRequest::get()
            .uri("/fapi/v1/openInterest?symbol=BTCUSDT")
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::OK, response.status());
    let open: Value = actix_web::test::read_body_json(response).await;
    assert_eq!("15", open["openInterest"], "{open}");
    assert_eq!("BTCUSDT-PERP", open["symbol"]);

    engine.shutdown().await.unwrap();
    md_handle.abort();
    mark_handle.abort();
    let _ = std::fs::remove_dir_all(&engine_dir);
}
