// API-CON-02: precision, filter and parameter validation with no-mutation rejects.

use rust_decimal::Decimal;
use serde_json::{json, Map, Value};

use crate::assertions::{
    ensure, expect_legacy_error, expect_shared_error, poll_until_state, require_json_object,
    TestResult,
};
use crate::flows::{
    cancel_native, expect_no_state_change, place_native, snapshot_user_state, value_decimal,
    value_str,
};
use crate::oracle::{decimal_text, floor_multiple, parse_decimal_str};
use crate::stack::TestContext;

pub const CASE_ID: &str = "API-CON-02";
pub const CASE_NAME: &str = "Precision, filter and parameter validation";
pub const SUITE: &str = "foundation";
pub const DESCRIPTION: &str =
    "Tick/lot/min-notional boundaries, malformed/negative/zero decimals, unsupported combinations, wrong target/product, oversized bodies/IDs, unknown parameters and zero holds/orders/positions created on rejection.";

pub fn with_fields(base: &Value, overrides: &[(&str, Value)]) -> Value {
    let mut object: Map<String, Value> = base.as_object().cloned().unwrap_or_default();
    for (key, value) in overrides {
        object.insert((*key).to_string(), value.clone());
    }
    Value::Object(object)
}

pub fn spot_ticket(user: u64, client_order_id: &str) -> Value {
    json!({
        "target": "gbpusd",
        "user_id": user,
        "side": "Buy",
        "type": "Limit",
        "tif": "GTC",
        "price": "1.2",
        "volume": "0.01",
        "volume_unit": "base",
        "maker_fee_rate": "0",
        "taker_fee_rate": "0",
        "client_order_id": client_order_id,
        "wait_ms": 0,
    })
}

pub fn perp_ticket(ctx: &TestContext, user: u64, client_order_id: &str, price: &str) -> Value {
    json!({
        "target": ctx.profile.symbols.perp.target,
        "user_id": user,
        "side": "Buy",
        "type": "Limit",
        "tif": "GTC",
        "price": price,
        "volume": "0.0001",
        "volume_unit": "base",
        "leverage": ctx.profile.symbols.perp.default_test_leverage,
        "maker_fee_rate": "0",
        "taker_fee_rate": "0",
        "client_order_id": client_order_id,
        "wait_ms": 0,
    })
}

pub fn options_ticket(ctx: &TestContext, user: u64, client_order_id: &str) -> Value {
    json!({
        "symbol": ctx.profile.symbols.options.symbol,
        "user_id": user,
        "side": "BUY",
        "price": "40",
        "volume": "1",
        "tif": "GTC",
        "client_order_id": client_order_id,
        "wait_ms": 0,
    })
}

type RejectionCase = (
    &'static str,
    Vec<(&'static str, Value)>,
    u16,
    i64,
    &'static str,
    Option<&'static str>,
);
type PerpCase<'a> = (&'a str, Vec<(&'a str, Value)>, Option<&'a str>);

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let spot = ctx.profile.symbols.spot.clone();
    let perp = ctx.profile.symbols.perp.clone();
    let options = ctx.profile.symbols.options.clone();
    let closed = spot.closed_symbol.clone();
    let validation = ctx.user("validation")?;
    let reserve = ctx.user("reserve_0")?;
    let before = snapshot_user_state(ctx, validation)?;

    // ------------------------------------------------------------ native spot validation
    let spot_cases: Vec<RejectionCase> = vec![
        ("tick", vec![("price", json!("1.200001"))], 400, -1100, "bad_request", Some("price tick")),
        ("lot", vec![("volume", json!("0.011"))], 400, -1100, "bad_request", Some("quantity step")),
        ("zero-price", vec![("price", json!("0"))], 400, -1100, "bad_request", None),
        ("negative-price", vec![("price", json!("-1.2"))], 400, -1100, "bad_request", None),
        ("zero-volume", vec![("volume", json!("0"))], 400, -1100, "bad_request", None),
        ("negative-volume", vec![("volume", json!("-0.01"))], 400, -1100, "bad_request", None),
        ("bad-tif", vec![("tif", json!("ZZZ"))], 400, -1100, "bad_request", Some("time in force")),
        ("gtd-without-expiry", vec![("tif", json!("GTD"))], 400, -1100, "bad_request", None),
        ("bad-maker-fee", vec![("maker_fee_rate", json!("2"))], 400, -1100, "bad_request", Some("maker_fee_rate")),
        ("unknown-target", vec![("target", json!("nope"))], 400, -1100, "bad_request", Some("unknown order-system target")),
        ("closed-market", vec![("target", json!(closed.target)), ("price", json!("100")), ("volume", json!("1"))], 400, -2010, "target_closed", Some("closed")),
    ];
    for (label, overrides, status, code, kind, message) in spot_cases {
        let ticket = with_fields(&spot_ticket(validation, &ctx.client_id(&format!("con02-spot-{label}"))), &overrides);
        let response = place_native(&mut ctx.client, &ticket)?;
        expect_legacy_error(&response, status, code, kind, message)?;
    }
    let bad_type_id = ctx.client_id("con02-bad-type");
    let bad_type = place_native(
        &mut ctx.client,
        &with_fields(&spot_ticket(validation, &bad_type_id), &[("type", json!("Ioc"))]),
    )?;
    ensure(
        bad_type.status == 400 && !bad_type.is_json() && bad_type.content_type.contains("text/plain"),
        format!("spot order-type extractor gap changed: {}", bad_type.summary()),
    )?;

    // ------------------------------------------------------------ native perp validation
    let premium_response = ctx
        .client
        .get("/fapi/v1/premiumIndex", &[("symbol", perp.symbol.clone())])?;
    let premium = require_json_object(&premium_response, Some(200))?.clone();
    let premium_value = Value::Object(premium);
    let mark = value_decimal(&premium_value, "markPrice")?;
    let tick = parse_decimal_str(&perp.price_tick, "perp.price_tick")?;
    let ref_price = floor_multiple(mark, tick)?;
    let ref_text = decimal_text(ref_price);
    let bad_tick_price = decimal_text(ref_price + tick / Decimal::from(10));
    let perp_cases: Vec<PerpCase> = vec![
        ("stop-price", vec![("stop_price", json!("1"))], None),
        ("iceberg", vec![("display_volume", json!("0.0001"))], None),
        ("quote-volume", vec![("volume_unit", json!("quote"))], None),
        ("bad-tick", vec![("price", json!(bad_tick_price))], Some("price tick")),
        ("below-lot", vec![("volume", json!("0.00001"))], Some("minimum quantity step")),
        ("zero-volume", vec![("volume", json!("0"))], Some("positive")),
    ];
    for (label, overrides, message) in perp_cases {
        let base = perp_ticket(ctx, validation, &ctx.client_id(&format!("con02-perp-{label}")), &ref_text);
        let response = place_native(&mut ctx.client, &with_fields(&base, &overrides))?;
        expect_legacy_error(&response, 400, -1100, "bad_request", message)?;
    }
    for (label, leverage) in [("leverage-zero", 0u32), ("leverage-high", perp.max_leverage + 1)] {
        let base = perp_ticket(ctx, validation, &ctx.client_id(&format!("con02-perp-{label}")), &ref_text);
        let response = place_native(
            &mut ctx.client,
            &with_fields(&base, &[("leverage", json!(leverage))]),
        )?;
        expect_legacy_error(&response, 400, -1100, "bad_request", None)?;
    }

    // ------------------------------------------------------------ options native validation
    let options_cases: Vec<RejectionCase> = vec![
        ("tick", vec![("price", json!("40.001"))], 400, -1013, "options_invalid_order", Some("invalid_order")),
        ("lot", vec![("volume", json!("1.5"))], 400, -1013, "options_invalid_order", Some("invalid_order")),
        ("zero-price", vec![("price", json!("0"))], 400, -1100, "bad_request", Some("positive")),
        ("negative-price", vec![("price", json!("-1"))], 400, -1100, "bad_request", Some("positive")),
        ("bad-tif", vec![("tif", json!("DAY"))], 400, -1100, "bad_request", Some("timeInForce")),
        ("leverage-cap", vec![("leverage", json!(options.max_leverage + 1))], 400, -2010, "options_leverage_above_cap", None),
        ("bad-margin-mode", vec![("margin_mode", json!("BOGUS"))], 400, -1100, "bad_request", Some("marginMode")),
        ("reduce-only-flat", vec![("reduce_only", json!(true))], 400, -1013, "options_invalid_order", Some("invalid_order")),
        ("unknown-symbol", vec![("symbol", json!("NOPE"))], 404, -1121, "unknown_target", Some("NOPE")),
    ];
    for (label, overrides, status, code, kind, message) in options_cases {
        let base = options_ticket(ctx, validation, &ctx.client_id(&format!("con02-opt-{label}")));
        let ticket = with_fields(&base, &overrides);
        let response = ctx.client.post_json("/options/v1/orders", &ticket, false)?;
        expect_legacy_error(&response, status, code, kind, message)?;
    }
    for (_label, query_price, query_volume) in [
        ("price", "40.001", "1"),
        ("volume", "40", "0"),
    ] {
        let response = ctx.client.get(
            "/options/v1/margin/quote",
            &[
                ("user_id", validation.to_string()),
                ("symbol", options.symbol.clone()),
                ("side", "BUY".to_string()),
                ("price", query_price.to_string()),
                ("volume", query_volume.to_string()),
            ],
        )?;
        expect_legacy_error(&response, 400, -1013, "options_invalid_order", None)?;
    }

    // ------------------------------------------------------------ compatibility validation
    let take_profit = ctx.client.post_form(
        "/api/v3/order",
        &[
            ("symbol", spot.symbol.clone()),
            ("side", "BUY".into()),
            ("type", "TAKE_PROFIT".into()),
            ("timeInForce", "GTC".into()),
            ("quantity", "0.01".into()),
            ("price", "1.2".into()),
            ("stopPrice", "1.3".into()),
            ("userId", validation.to_string()),
            ("newClientOrderId", ctx.client_id("con02-v3-tp")),
        ],
    )?;
    expect_shared_error(&take_profit, 400, -1100, "bad_request", Some("TAKE_PROFIT"))?;
    let bad_tif = ctx.client.post_form(
        "/api/v3/order",
        &[
            ("symbol", spot.symbol.clone()),
            ("side", "BUY".into()),
            ("type", "LIMIT".into()),
            ("timeInForce", "ZZZ".into()),
            ("quantity", "0.01".into()),
            ("price", "1.2".into()),
            ("userId", validation.to_string()),
            ("newClientOrderId", ctx.client_id("con02-v3-tif")),
        ],
    )?;
    expect_shared_error(&bad_tif, 400, -1100, "bad_request", None)?;
    let wrong_symbol = ctx.client.post_form(
        "/api/v3/order",
        &[
            ("symbol", perp.symbol.clone()),
            ("side", "BUY".into()),
            ("type", "LIMIT".into()),
            ("quantity", "0.01".into()),
            ("price", "1.2".into()),
            ("userId", validation.to_string()),
            ("newClientOrderId", ctx.client_id("con02-v3-sym")),
        ],
    )?;
    expect_shared_error(&wrong_symbol, 400, -1121, "invalid_symbol", None)?;
    let missing_price = ctx.client.post_form(
        "/api/v3/order",
        &[
            ("symbol", spot.symbol.clone()),
            ("side", "BUY".into()),
            ("type", "LIMIT".into()),
            ("quantity", "0.01".into()),
            ("userId", validation.to_string()),
        ],
    )?;
    expect_shared_error(&missing_price, 400, -1102, "missing_parameter", Some("price"))?;

    for (label, order_type, msg) in [
        ("con02-fapi-tp", "TAKE_PROFIT", "TAKE_PROFIT"),
        ("con02-fapi-stop", "STOP", "Unsupported"),
    ] {
        let response = ctx.client.post_form(
            "/fapi/v1/order",
            &[
                ("symbol", perp.symbol.clone()),
                ("side", "BUY".into()),
                ("type", order_type.into()),
                ("timeInForce", "GTC".into()),
                ("quantity", "0.0001".into()),
                ("price", ref_text.clone()),
                ("stopPrice", decimal_text(ref_price + Decimal::from(100))),
                ("userId", validation.to_string()),
                ("newClientOrderId", ctx.client_id(label)),
            ],
        )?;
        expect_shared_error(&response, 400, -1100, "bad_request", Some(msg))?;
    }
    let depth_gap = ctx.client.get(
        "/eapi/v1/depth",
        &[("symbol", options.symbol.clone()), ("limit", "5".to_string())],
    )?;
    expect_shared_error(&depth_gap, 400, -1130, "invalid_parameter", None)?;

    // ------------------------------------------------------------ delivery and not-found routes
    let delivery_bad_symbol = ctx.client.get(
        "/delivery/v1/positions",
        &[("user_id", validation.to_string()), ("symbol", "NOPE".into())],
    )?;
    expect_legacy_error(&delivery_bad_symbol, 400, -1121, "invalid_symbol", None)?;
    let delivery_bad_mark = ctx.client.get("/delivery/v1/mark/NOPE", &[])?;
    expect_legacy_error(&delivery_bad_mark, 400, -1121, "invalid_symbol", None)?;
    let missing_intent = ctx.client.get(
        "/api/v1/orders/999999999999",
        &[("target", spot.target.clone())],
    )?;
    expect_legacy_error(&missing_intent, 404, -2011, "order_not_found", None)?;
    let missing_option_order = ctx.client.get(
        "/options/v1/orders/999999999999",
        &[("user_id", validation.to_string())],
    )?;
    expect_legacy_error(&missing_option_order, 404, -2013, "options_unknown_order", None)?;

    // ------------------------------------------------------------ batch bounds / duplicate keys
    let empty_batch = ctx
        .client
        .post_json("/api/v1/orders/batch", &json!({"orders": []}), true)?;
    expect_legacy_error(&empty_batch, 400, -1100, "bad_request", None)?;
    let duplicate_key = format!("duplicate-key-{}", ctx.run_id());
    let duplicate_batch = ctx.client.post_json(
        "/api/v1/orders/batch",
        &json!({
            "orders": [
                spot_ticket(validation, &duplicate_key),
                with_fields(&spot_ticket(validation, &duplicate_key), &[("price", json!("1.21"))]),
            ]
        }),
        true,
    )?;
    expect_legacy_error(&duplicate_batch, 400, -1100, "bad_request", Some("duplicate"))?;
    let too_many_orders: Vec<Value> = (0..65)
        .map(|index| spot_ticket(validation, &ctx.client_id(&format!("con02-batch-{index}"))))
        .collect();
    let too_many = ctx
        .client
        .post_json("/api/v1/orders/batch", &json!({"orders": too_many_orders}), true)?;
    expect_legacy_error(&too_many, 400, -1100, "bad_request", None)?;

    // ------------------------------------------------------------ transfer validation
    let zero_transfer = ctx.client.post_json(
        "/api/v1/wallet/transfer",
        &json!({
            "user_id": validation,
            "target": perp.target,
            "direction": "deposit",
            "amount": "0",
            "client_transfer_id": ctx.client_id("con02-transfer-zero"),
        }),
        true,
    )?;
    expect_legacy_error(&zero_transfer, 400, -1100, "bad_request", None)?;
    let bad_transfer_direction = ctx.client.post_json(
        "/api/v1/wallet/transfer",
        &json!({
            "user_id": validation,
            "target": spot.target,
            "direction": "deposit",
            "amount": "1",
            "client_transfer_id": ctx.client_id("con02-transfer-spot"),
        }),
        true,
    )?;
    expect_legacy_error(&bad_transfer_direction, 400, -1100, "bad_request", None)?;

    // ------------------------------------------------------------ extractor and payload gaps
    let malformed_json = ctx.client.request_raw(
        "POST",
        "/api/v1/orders",
        b"{bad",
        Some("application/json"),
        &[("X-Demo-Action", "submit".to_string())],
    )?;
    ensure(
        malformed_json.status == 400
            && !malformed_json.is_json()
            && malformed_json.content_type.contains("text/plain"),
        format!("malformed JSON gap changed: {}", malformed_json.summary()),
    )?;
    let wrong_content_type = ctx.client.request_raw(
        "POST",
        "/api/v1/orders",
        b"{}",
        Some("text/plain"),
        &[("X-Demo-Action", "submit".to_string())],
    )?;
    ensure(
        wrong_content_type.status == 415
            && !wrong_content_type.is_json()
            && wrong_content_type.content_type.contains("text/plain"),
        format!("content-type gap changed: {}", wrong_content_type.summary()),
    )?;
    let mut large_raw = Vec::with_capacity(1024 * 1024 + 80);
    large_raw.extend_from_slice(b"{\"pad\":\"");
    large_raw.extend(std::iter::repeat_n(b'a', 1024 * 1024 + 64));
    large_raw.extend_from_slice(b"\"}");
    let oversized_body = ctx.client.request_raw(
        "POST",
        "/api/v1/orders",
        &large_raw,
        Some("application/json"),
        &[("X-Demo-Action", "submit".to_string())],
    )?;
    ensure(
        oversized_body.status == 413
            && !oversized_body.is_json()
            && (oversized_body.content_type.contains("text/plain")
                || oversized_body.content_type.contains("text/html")),
        format!("payload-limit gap changed: {}", oversized_body.summary()),
    )?;
    let unknown_query = ctx.client.get(
        "/api/v1/assets",
        &[
            ("target", spot.target.clone()),
            ("user_id", validation.to_string()),
            ("bogus", "1".into()),
        ],
    )?;
    require_json_object(&unknown_query, Some(200))?;
    let unknown_query_v3 = ctx.client.get(
        "/api/v3/account",
        &[("userId", validation.to_string()), ("bogus", "1".into())],
    )?;
    require_json_object(&unknown_query_v3, Some(200))?;
    let freeze_unknown = ctx.client.post_json(
        "/api/v1/freeze",
        &with_fields(
            &spot_ticket(validation, &ctx.client_id("con02-freeze")),
            &[("bogus", json!("ignored"))],
        ),
        true,
    )?;
    require_json_object(&freeze_unknown, Some(200))?;

    // ------------------------------------------------------------ no mutation after rejects
    let after = snapshot_user_state(ctx, validation)?;
    expect_no_state_change(&before, &after)?;

    // ------------------------------------------------------------ oversized client id gap pin
    ensure(
        ctx.profile.known_gaps.oversized_client_id_accepted,
        "profile must declare oversized_client_id_accepted gap",
    )?;
    let oversized_id = format!("{}-{}", "x".repeat(160), ctx.client_id("con02-oversized"));
    ensure(oversized_id.len() > 128, "oversized client id fixture must exceed 128 bytes")?;
    let accepted = place_native(&mut ctx.client, &spot_ticket(reserve, &oversized_id))?;
    let accepted_body = require_json_object(&accepted, Some(202))?.clone();
    let accepted_value = Value::Object(accepted_body);
    ensure(
        value_str(&accepted_value, "state")? == "pending_submit"
            && value_str(&accepted_value, "status")? == "PENDING_NEW",
        format!("oversized client id gap changed: {accepted_value}"),
    )?;
    let status_url = value_str(&accepted_value, "status_url")?.to_string();
    let opened = poll_until_state(
        &mut ctx.client,
        &status_url,
        &["open", "filled"],
        order_timeout,
        poll_interval,
        "oversized-client-id order",
    )?;
    ensure(
        opened.get("state").and_then(Value::as_str) == Some("open")
            && opened.get("status").and_then(Value::as_str) == Some("NEW"),
        format!("oversized-client-id order not open: {opened}"),
    )?;
    let sequence = opened
        .get("engine_sequence")
        .and_then(Value::as_u64)
        .ok_or_else(|| crate::assertions::Failure::new("missing engine_sequence"))?;
    let cancelled = cancel_native(
        &mut ctx.client,
        &spot.target,
        reserve,
        "Buy",
        "1.2",
        sequence,
        0,
    )?;
    require_json_object(&cancelled, Some(200))?;
    poll_until_state(
        &mut ctx.client,
        &status_url,
        &["cancelled"],
        order_timeout,
        poll_interval,
        "oversized-client-id cancel",
    )?;
    ensure(
        ctx.profile.known_gaps.unknown_query_parameters_ignored,
        "profile must declare unknown_query_parameters_ignored gap",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_builders_and_field_overrides_preserve_types() {
        let base = spot_ticket(42, "cid");
        assert_eq!(base["user_id"], 42);
        assert_eq!(base["side"], "Buy");
        let changed = with_fields(&base, &[("price", json!("1.21"))]);
        assert_eq!(changed["price"], "1.21");
        assert_eq!(changed["user_id"], 42);
        let added = with_fields(&base, &[("bogus", json!({"x": 1}))]);
        assert_eq!(added["bogus"]["x"], 1);
        assert_eq!(with_fields(&json!([]), &[("a", json!(1))])["a"], 1);
    }
}
