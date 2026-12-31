//! Shared error-envelope contract fixtures (#63i).

use std::time::Duration;

use actix_web::http::StatusCode;
use actix_web::web;
use serde_json::Value;
use serde_json::json;

use crate::eapi::OptionsApiState;
use crate::freeze::Product;
use crate::state::DemoApp;
use crate::state::OrderEntryMode;
use crate::state::TargetSpec;

fn target(id: &str, product: Product, engine: &str) -> TargetSpec {
    TargetSpec {
        id: id.to_string(),
        label: id.to_uppercase(),
        engine: engine.to_string(),
        engine_id: 1,
        product,
        phase: "trading".to_string(),
        chain_revision: 0,
        group: String::new(),
        engine_members: Vec::new(),
        ledger_addr: None,
        ledger_target: None,
        order_entry: None,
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

fn app_data() -> web::Data<DemoApp> {
    let mut options = target("qqq-options", Product::Options, "127.0.0.1:1");
    options.options_ledger_addr = Some("http://127.0.0.1:1".to_string());
    options.options_contract = Some(1);
    options.options_target = Some(1);
    options.options_underlying = Some("QQQ".to_string());
    options.options_expiry_ts = Some(1_800_000_000_000);
    options.options_strike = Some("500".to_string());
    options.options_right = Some("call".to_string());
    options.options_multiplier = Some("100".to_string());
    let targets = vec![
        target("btcusdt", Product::Spot, "127.0.0.1:1"),
        target("ethusdt", Product::Perpetual, "127.0.0.1:1"),
        options,
    ];
    web::Data::new(DemoApp::new_with_config(
        targets,
        OrderEntryMode::Inline,
        Duration::from_millis(20),
    ))
}

fn assert_shared_envelope(body: &Value, code: i64, kind: &str, retryable: bool) {
    for key in ["code", "msg", "kind", "retryable", "retryAfterMs", "data"] {
        assert!(body.get(key).is_some(), "missing {key} in {body}");
    }
    assert_eq!(code, body["code"].as_i64().unwrap(), "{body}");
    assert_eq!(kind, body["kind"].as_str().unwrap(), "{body}");
    assert_eq!(retryable, body["retryable"].as_bool().unwrap(), "{body}");
    if retryable {
        assert_eq!(1_000, body["retryAfterMs"].as_u64().unwrap(), "{body}");
    } else {
        assert!(body["retryAfterMs"].is_null(), "{body}");
    }
    assert!(body["data"].is_null(), "{body}");
}

#[actix_web::test]
async fn spot_perp_options_and_bff_errors_share_the_envelope() {
    let state = web::Data::new(
        OptionsApiState::new(&[], true)
            .unwrap()
            .with_max_weight(10_000),
    );
    let app = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(app_data())
            .app_data(state)
            .service(crate::exchange_api::place_order)
            .service(crate::exchange_api::perp_place_order)
            .service(crate::options_api::contract_handler)
            .service(crate::options_api::orders_handler)
            .service(crate::api::book)
            .service(crate::api::place)
            .service(crate::eapi::mark_handler),
    )
    .await;

    // Spot/perp unknown symbol: 400 / -1121 / invalid_symbol, not retryable.
    for uri in ["/api/v3/order", "/fapi/v1/order"] {
        let response = actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::post()
                .uri(uri)
                .set_form(vec![
                    ("symbol", "NOPE"),
                    ("side", "BUY"),
                    ("type", "LIMIT"),
                    ("quantity", "1"),
                    ("price", "100"),
                ])
                .to_request(),
        )
        .await;
        assert_eq!(StatusCode::BAD_REQUEST, response.status(), "{uri}");
        let body: Value = actix_web::test::read_body_json(response).await;
        assert_shared_envelope(&body, -1121, "invalid_symbol", false);
        assert!(body["msg"].as_str().unwrap().contains("Invalid symbol"));
    }

    // Native options validation error keeps the legacy `error` wrapper while
    // exposing the shared envelope at the top level.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/orders?user_id=7&limit=5000")
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::BAD_REQUEST, response.status());
    let body: Value = actix_web::test::read_body_json(response).await;
    assert_shared_envelope(&body, -1100, "bad_request", false);
    assert_eq!("bad_request", body["error"]["kind"]);
    assert_eq!("limit must be 1..=512", body["error"]["message"]);
    assert_eq!(-1100, body["error"]["code"]);
    assert_eq!(false, body["error"]["retryable"]);
    assert!(body["error"]["leader_id"].is_null());
    assert!(body["error"]["leader_addr"].is_null());

    // Native BFF errors: unknown target and missing action header expose
    // error.kind/message plus the shared fields.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/api/v1/book?product=missing")
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::BAD_REQUEST, response.status());
    let body: Value = actix_web::test::read_body_json(response).await;
    assert_shared_envelope(&body, -1100, "bad_request", false);
    assert_eq!("bad_request", body["error"]["kind"]);
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unknown order-system target")
    );
    assert_eq!(-1100, body["error"]["code"]);

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/api/v1/orders")
            .set_json(json!({
                "side": "Buy",
                "user_id": 7,
                "target": "btcusdt",
                "type": "Limit",
                "tif": "GTC",
                "price": "100",
                "volume": "1",
                "client_order_id": "missing-action"
            }))
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::BAD_REQUEST, response.status());
    let body: Value = actix_web::test::read_body_json(response).await;
    assert_shared_envelope(&body, -1100, "bad_request", false);
    assert_eq!("bad_request", body["error"]["kind"]);
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("X-Demo-Action")
    );

    // Options native + eapi dependency failures are 503 / -1001 / unavailable
    // with Retry-After and retryAfterMs.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/options/v1/contract?symbol=QQQ-270115-500-C")
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::SERVICE_UNAVAILABLE, response.status());
    assert_eq!(
        "1",
        response
            .headers()
            .get("Retry-After")
            .unwrap()
            .to_str()
            .unwrap()
    );
    let body: Value = actix_web::test::read_body_json(response).await;
    assert_shared_envelope(&body, -1001, "unavailable", true);
    assert_eq!("unavailable", body["error"]["kind"]);
    assert_eq!(1_000, body["error"]["retryAfterMs"].as_u64().unwrap());

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/eapi/v1/mark?symbol=QQQ-270115-500-C")
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::SERVICE_UNAVAILABLE, response.status());
    assert_eq!(
        "1",
        response
            .headers()
            .get("Retry-After")
            .unwrap()
            .to_str()
            .unwrap()
    );
    let body: Value = actix_web::test::read_body_json(response).await;
    assert_shared_envelope(&body, -1001, "unavailable", true);

    // Spot/perp compatibility routes against an unreachable engine also map
    // to 503/-1001 with Retry-After.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/api/v3/order")
            .set_form(vec![
                ("symbol", "BTCUSDT"),
                ("side", "BUY"),
                ("type", "LIMIT"),
                ("quantity", "1"),
                ("price", "100"),
            ])
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::SERVICE_UNAVAILABLE, response.status());
    assert_eq!(
        "1",
        response
            .headers()
            .get("Retry-After")
            .unwrap()
            .to_str()
            .unwrap()
    );
    let body: Value = actix_web::test::read_body_json(response).await;
    assert_shared_envelope(&body, -1001, "unavailable", true);

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/fapi/v1/order")
            .set_form(vec![
                ("symbol", "ETHUSDT"),
                ("side", "BUY"),
                ("type", "LIMIT"),
                ("quantity", "1"),
                ("price", "100"),
            ])
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::SERVICE_UNAVAILABLE, response.status());
    assert_eq!(
        "1",
        response
            .headers()
            .get("Retry-After")
            .unwrap()
            .to_str()
            .unwrap()
    );
    let body: Value = actix_web::test::read_body_json(response).await;
    assert_shared_envelope(&body, -1001, "unavailable", true);

    // The BFF write path keeps its legacy error object plus Retry-After.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/api/v1/orders")
            .insert_header(("X-Demo-Action", "submit"))
            .set_json(json!({
                "side": "Buy",
                "user_id": 7,
                "target": "btcusdt",
                "type": "Limit",
                "tif": "GTC",
                "price": "100",
                "volume": "1",
                "client_order_id": "dead-engine"
            }))
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::SERVICE_UNAVAILABLE, response.status());
    assert_eq!(
        "1",
        response
            .headers()
            .get("Retry-After")
            .unwrap()
            .to_str()
            .unwrap()
    );
    let body: Value = actix_web::test::read_body_json(response).await;
    assert_shared_envelope(&body, -1001, "unavailable", true);
    assert_eq!("unavailable", body["error"]["kind"]);
    assert_eq!(1_000, body["error"]["retryAfterMs"].as_u64().unwrap());
}

#[actix_web::test]
async fn rate_limit_and_timeout_envelopes_keep_retry_metadata() {
    let state = web::Data::new(OptionsApiState::new(&[], true).unwrap().with_max_weight(1));
    let app = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(app_data())
            .app_data(state)
            .service(crate::eapi::ping),
    )
    .await;
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/eapi/v1/ping")
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::OK, response.status());
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/eapi/v1/ping")
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::TOO_MANY_REQUESTS, response.status());
    assert_eq!(
        "1",
        response
            .headers()
            .get("Retry-After")
            .unwrap()
            .to_str()
            .unwrap()
    );
    assert!(response.headers().get("x-mbx-used-weight-1m").is_some());
    let body: Value = actix_web::test::read_body_json(response).await;
    assert_shared_envelope(&body, -1003, "admission", true);

    // An ambiguous timeout is retryable and never projected as REJECTED.
    let response = crate::api::api_error(crate::state::ApiError::new(
        StatusCode::GATEWAY_TIMEOUT,
        "timeout",
        "engine read timed out; execution status unknown",
    ));
    assert_eq!(StatusCode::GATEWAY_TIMEOUT, response.status());
    let bytes = actix_web::body::to_bytes(response.into_body())
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_shared_envelope(&body, -1007, "timeout", true);
    assert_eq!("timeout", body["error"]["kind"]);
    assert!(!body.to_string().to_uppercase().contains("REJECTED"));
}

#[actix_web::test]
async fn unified_rate_headers_order_counts_and_rate_limit_visibility() {
    let user = 900_107_u64;
    let other = 900_108_u64;
    let state = web::Data::new(OptionsApiState::new(&[], true).unwrap());
    let app = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(app_data())
            .app_data(state)
            .service(crate::eapi::ping)
            .service(crate::eapi::place_order)
            .service(crate::exchange_api::spot_rate_limit_order)
            .service(crate::exchange_api::perp_rate_limit_order),
    )
    .await;

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/eapi/v1/ping?userId={user}"))
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::OK, response.status());
    let weight_before = response
        .headers()
        .get("x-mbx-used-weight-1m")
        .unwrap()
        .to_str()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!(weight_before >= 1);
    assert_eq!(
        "0",
        response
            .headers()
            .get("x-mbx-order-count-10s")
            .unwrap()
            .to_str()
            .unwrap()
    );

    // An order mutation for the same user increments the shared order count
    // even when the request is rejected before reaching the ledger.
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri(&format!("/eapi/v1/order?userId={user}"))
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::BAD_REQUEST, response.status());
    assert_eq!(
        "1",
        response
            .headers()
            .get("x-mbx-order-count-10s")
            .unwrap()
            .to_str()
            .unwrap()
    );
    let body: Value = actix_web::test::read_body_json(response).await;
    assert_shared_envelope(&body, -1102, "missing_parameter", false);

    for (path, expected_limit) in [
        ("/api/v3/rateLimit/order", 300_u64),
        ("/fapi/v1/rateLimit/order", 300_u64),
    ] {
        let response = actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::get()
                .uri(&format!("{path}?userId={user}"))
                .to_request(),
        )
        .await;
        assert_eq!(StatusCode::OK, response.status(), "{path}");
        assert!(response.headers().get("x-mbx-used-weight-1m").is_some());
        let body: Value = actix_web::test::read_body_json(response).await;
        let rows = body.as_array().unwrap();
        assert_eq!(2, rows.len(), "{path}: {body}");
        assert_eq!("ORDERS", rows[0]["rateLimitType"]);
        assert_eq!("SECOND", rows[0]["interval"]);
        assert_eq!(10, rows[0]["intervalNum"].as_u64().unwrap());
        assert_eq!(expected_limit, rows[0]["limit"].as_u64().unwrap());
        assert_eq!(1, rows[0]["count"].as_u64().unwrap());
        assert_eq!("MINUTE", rows[1]["interval"]);
        assert_eq!(1, rows[1]["count"].as_u64().unwrap());
    }

    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri(&format!("/api/v3/rateLimit/order?userId={other}"))
            .to_request(),
    )
    .await;
    let body: Value = actix_web::test::read_body_json(response).await;
    assert_eq!(0, body[0]["count"].as_u64().unwrap());
    assert_eq!(0, body[1]["count"].as_u64().unwrap());
}

#[actix_web::test]
async fn health_and_ready_routes_are_cheap_and_report_targets() {
    let app = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(app_data())
            .service(crate::api::health)
            .service(crate::api::ready),
    )
    .await;
    let started = std::time::Instant::now();
    for _ in 0..50 {
        let response = actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::get()
                .uri("/ready")
                .to_request(),
        )
        .await;
        assert_eq!(StatusCode::OK, response.status());
        let body: Value = actix_web::test::read_body_json(response).await;
        assert_eq!(true, body["ready"]);
        assert_eq!(3, body["targets"]);
    }
    assert!(
        started.elapsed() < std::time::Duration::from_millis(500),
        "50 readiness probes took {:?}",
        started.elapsed()
    );
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/health")
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::OK, response.status());
    let body: Value = actix_web::test::read_body_json(response).await;
    assert_eq!("ok", body["status"]);
}

#[tokio::test]
async fn metrics_reports_targets_and_request_shedding_counters() {
    use crate::event_hub::EventHub;
    use crate::load_shed::LoadShed;
    use crate::private_assets::AssetHub;
    use crate::private_limits::PrivateSocketLimiter;

    let data = app_data();
    let assets = AssetHub::new(data.clone());
    let events = EventHub::new(data.clone(), Some(assets.clone()));
    let grids = crate::grid_stream::GridStreamHub::new(data.clone());
    let limiter = PrivateSocketLimiter::new(8, 2);
    let shed = LoadShed::new(1);
    let keys = std::sync::Arc::new(crate::options_private::ListenKeyStore::new());
    let user_data = crate::user_data::UserDataState::new(keys);
    let app = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(data)
            .app_data(web::Data::from(assets))
            .app_data(web::Data::from(events))
            .app_data(web::Data::from(grids))
            .app_data(web::Data::from(limiter))
            .app_data(web::Data::from(shed))
            .app_data(web::Data::new(user_data))
            .service(crate::metrics::metrics),
    )
    .await;
    let response = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/metrics")
            .to_request(),
    )
    .await;
    assert_eq!(StatusCode::OK, response.status());
    let body = actix_web::test::read_body(response).await;
    let text = String::from_utf8(body.to_vec()).unwrap();
    assert!(text.contains("order_targets 3"), "{text}");
    assert!(text.contains("order_health_ready 1"), "{text}");
    assert!(
        text.contains("order_http_max_inflight_requests 1"),
        "{text}"
    );
    assert!(text.contains("order_http_shed_requests_total 0"), "{text}");
    assert!(text.contains("order_private_grid_accounts 0"), "{text}");
    assert!(text.contains("order_private_grid_subscribers 0"), "{text}");
    assert!(text.contains("order_private_grid_polls_total 0"), "{text}");
    assert!(text.contains("order_private_grid_frames_total 0"), "{text}");
    assert!(
        text.contains("order_private_socket_max_connections 8"),
        "{text}"
    );
    assert!(text.contains("order_draining 0"), "{text}");
    assert!(
        text.contains("order_listen_key_backend{backend=\"local\"} 1"),
        "{text}"
    );
    assert!(
        text.contains("order_listen_key_backend{backend=\"nats\"} 0"),
        "{text}"
    );
    assert!(text.contains("order_listen_key_errors_total 0"), "{text}");
    assert!(
        text.contains("order_private_socket_shared_cap_backend{backend=\"local\"} 1"),
        "{text}"
    );
    assert!(
        text.contains("order_private_socket_shared_cap_backend{backend=\"nats\"} 0"),
        "{text}"
    );
    assert!(
        text.contains("order_private_socket_shared_cap_degraded_total 0"),
        "{text}"
    );
    assert!(
        text.contains("order_rate_limit_backend{backend=\"local\"} 1"),
        "{text}"
    );
    assert!(
        text.contains("order_rate_limit_backend{backend=\"nats\"} 0"),
        "{text}"
    );
    assert!(text.contains("order_rate_limit_degraded_total 0"), "{text}");
}
