// API-CON-05: auth matrix, action header, unsupported routes and rate limits.

use serde_json::{json, Value};

use crate::assertions::{
    ensure, expect_error_envelope, expect_legacy_error, expect_rate_headers, expect_retry_headers,
    expect_shared_error, require_status, ErrorExpectation, TestResult,
};
use crate::client::eapi_sign_params;
use crate::flows::{expect_no_state_change, snapshot_user_state};
use crate::stack::TestContext;

pub const CASE_ID: &str = "API-CON-05";
pub const CASE_NAME: &str = "Auth, action header and rate limits";
pub const SUITE: &str = "foundation";
pub const DESCRIPTION: &str =
    "Native X-Demo-Action enforcement, options HMAC/API-key rejection matrix, unsupported Binance routes, weight/order-count 429 and repeat 418 with Retry-After and headers.";

fn native_spot_ticket(user: u64, client_order_id: &str) -> Value {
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

fn expect_429_and_418(
    response: &crate::client::Response,
    status: u16,
    code: i64,
    kind: &str,
) -> TestResult<crate::assertions::RateHeaders> {
    expect_error_envelope(
        response,
        &ErrorExpectation {
            status: Some(status),
            code: Some(code),
            kind: Some(kind),
            legacy: false,
            retryable: Some(true),
            retry_after_ms: Some(Some(1000)),
            msg_contains: None,
        },
    )?;
    expect_retry_headers(response, "1")?;
    expect_rate_headers(response)
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let spot_symbol = ctx.profile.symbols.spot.symbol.clone();
    let perp_symbol = ctx.profile.symbols.perp.symbol.clone();
    let perp_target = ctx.profile.symbols.perp.target.clone();
    let rate_limits = ctx.profile.rate_limits.clone();

    // ------------------------------------------------------------ native action header
    let auth_user = ctx.user("reserve_1")?;
    let before = snapshot_user_state(ctx, auth_user)?;
    let ticket = native_spot_ticket(auth_user, &ctx.client_id("con05-no-action"));
    let missing_action = ctx.client.post_json("/api/v1/orders", &ticket, false)?;
    expect_legacy_error(
        &missing_action,
        400,
        -1100,
        "bad_request",
        Some("X-Demo-Action"),
    )?;
    let transfer_missing_action = ctx.client.post_json(
        "/api/v1/wallet/transfer",
        &json!({
            "user_id": auth_user,
            "target": perp_target,
            "direction": "deposit",
            "amount": "1",
            "client_transfer_id": ctx.client_id("con05-transfer-no-action"),
        }),
        false,
    )?;
    expect_legacy_error(
        &transfer_missing_action,
        400,
        -1100,
        "bad_request",
        Some("X-Demo-Action"),
    )?;
    let after = snapshot_user_state(ctx, auth_user)?;
    expect_no_state_change(&before, &after)?;

    // ------------------------------------------------------------ options HMAC/key matrix
    let no_key = ctx.client.get("/eapi/v1/marginAccount", &[])?;
    expect_shared_error(&no_key, 401, -2014, "bad_api_key", None)?;
    let user_id_fallback = ctx.client.get(
        "/eapi/v1/marginAccount",
        &[("userId", auth_user.to_string())],
    )?;
    if ctx.profile.options_auth.allow_user_id_fallback {
        require_status(&user_id_fallback, &[200])?;
        let _ = expect_rate_headers(&user_id_fallback)?;
    } else {
        expect_shared_error(&user_id_fallback, 401, -2014, "bad_api_key", None)?;
    }
    let bad_key = ctx.client.get_headers(
        "/eapi/v1/marginAccount",
        &[],
        &[("X-MBX-APIKEY", "invalid-key".to_string())],
    )?;
    expect_shared_error(&bad_key, 401, -2015, "invalid_api_key", None)?;
    let order_no_key = ctx.client.get(
        "/eapi/v1/order",
        &[
            ("symbol", ctx.profile.symbols.options.symbol.clone()),
            ("orderId", "1".to_string()),
        ],
    )?;
    expect_shared_error(&order_no_key, 401, -2014, "bad_api_key", None)?;

    if let Some(credentials) = ctx.eapi_credentials() {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let signed = ctx.client.eapi_signed_get(
            "/eapi/v1/marginAccount",
            &[("symbol", ctx.profile.symbols.options.symbol.clone())],
            &credentials,
            now_ms,
            5000,
        )?;
        require_status(&signed, &[200])?;
        let _ = expect_rate_headers(&signed)?;
        let expired = ctx.client.eapi_signed_get(
            "/eapi/v1/marginAccount",
            &[("symbol", ctx.profile.symbols.options.symbol.clone())],
            &credentials,
            1000,
            5000,
        )?;
        expect_shared_error(&expired, 400, -1021, "timestamp_outside_window", None)?;
        let mut bad_credentials = credentials.clone();
        bad_credentials.api_secret = "wrong-secret".to_string();
        let bad_sig = ctx.client.eapi_signed_get(
            "/eapi/v1/marginAccount",
            &[("symbol", ctx.profile.symbols.options.symbol.clone())],
            &bad_credentials,
            now_ms,
            5000,
        )?;
        expect_shared_error(&bad_sig, 401, -1022, "invalid_signature", None)?;
        let online = eapi_sign_params(
            &[("symbol", ctx.profile.symbols.options.symbol.clone())],
            &credentials.api_secret,
            now_ms,
            5000,
        );
        let unsigned = ctx.client.get_headers(
            "/eapi/v1/marginAccount",
            &[],
            &[
                ("X-MBX-APIKEY", credentials.api_key.clone()),
                ("X-Query", crate::client::encode_pairs(&online)),
            ],
        )?;
        ensure(
            unsigned.status == 401 || unsigned.status == 400,
            "signed parameters in a header are not accepted",
        )?;
    } else {
        ensure(
            ctx.profile.known_gaps.options_private_auth_unconfigured_on_quickstart,
            "profile must record the unconfigured options auth fixture",
        )?;
    }

    // ------------------------------------------------------------ unsupported Binance routes
    for (method, path, expected_status) in [
        ("GET", "/api/v3/ping", 404u16),
        ("POST", "/api/v3/order/test", 404),
        ("POST", "/fapi/v1/batchOrders", 404),
        ("GET", "/fapi/v1/forceOrders", 404),
        ("POST", "/eapi/v1/transfer", 404),
        ("DELETE", "/api/v3/time", 405),
    ] {
        let response = match method {
            "GET" => ctx.client.get(path, &[])?,
            "DELETE" => ctx.client.delete(path, &[])?,
            _ => ctx.client.request_raw(method, path, b"", None, &[])?,
        };
        ensure(
            response.status == expected_status,
            format!("{method} {path}: expected {expected_status}, got {}", response.status),
        )?;
        ensure(
            response.raw.is_empty(),
            format!("{method} {path}: unsupported route gap changed: {}", response.summary()),
        )?;
    }
    ensure(
        ctx.profile.known_gaps.unknown_route_empty_404,
        "profile must declare unknown_route_empty_404 gap",
    )?;

    // ------------------------------------------------------------ rate headers on public surfaces
    for (path, query) in [
        ("/api/v3/time", Vec::<(&str, String)>::new()),
        ("/api/v3/depth", vec![("symbol", spot_symbol.clone()), ("limit", "5".into())]),
        ("/fapi/v1/premiumIndex", vec![("symbol", perp_symbol.clone())]),
        ("/eapi/v1/ping", vec![]),
    ] {
        let response = ctx.client.get(path, &query)?;
        require_status(&response, &[200])?;
        let _ = expect_rate_headers(&response)?;
    }

    // ------------------------------------------------------------ weight window 429 -> 418
    // Isolate the limiter bucket with a unique API key on a public endpoint.
    let weight_key = ctx.client_id("con05-weight-key");
    let weight_headers = [("X-MBX-APIKEY", weight_key)];
    let weight_limit = rate_limits.weight_limit_1m;
    let weight_probe = rate_limits.weight_probe_weight.max(1);
    let allowed_requests = weight_limit / weight_probe;
    let mut weight_count = 0u64;
    let mut got_429 = false;
    for _ in 0..(allowed_requests + 3) {
        weight_count += 1;
        let response = ctx.client.get_headers(
            &rate_limits.weight_probe_endpoint,
            &[],
            &weight_headers,
        )?;
        if response.status == 429 {
            let headers = expect_429_and_418(&response, 429, -1003, "admission")?;
            ensure(
                weight_count == allowed_requests + 1,
                format!(
                    "weight 429 at request {weight_count}, expected {}",
                    allowed_requests + 1
                ),
            )?;
            ensure(
                headers.used_weight_1m >= weight_limit + weight_probe,
                format!(
                    "weight 429 header used={} not over limit",
                    headers.used_weight_1m
                ),
            )?;
            got_429 = true;
            break;
        }
        require_status(&response, &[200])?;
        let headers = expect_rate_headers(&response)?;
        ensure(
            headers.used_weight_1m >= weight_count * weight_probe,
            format!(
                "weight header {} below expected {}",
                headers.used_weight_1m,
                weight_count * weight_probe
            ),
        )?;
    }
    ensure(got_429, "weight rate limit never returned 429")?;
    let weight_418 = ctx.client.get_headers(
        &rate_limits.weight_probe_endpoint,
        &[],
        &weight_headers,
    )?;
    let headers_418 = expect_429_and_418(&weight_418, 418, -1003, "admission")?;
    ensure(
        headers_418.used_weight_1m > weight_limit,
        "repeat weight violation should stay over limit",
    )?;

    // ------------------------------------------------------------ order-count window 429 -> 418
    // A unique API key isolates order counting; omitting userId keeps the
    // invalid-symbol probe away from the fixed test account.
    let order_key = ctx.client_id("con05-order-key");
    let order_headers = [("X-MBX-APIKEY", order_key)];
    let order_limit = rate_limits.order_limit_10s;
    let order_form = vec![
        ("symbol", "NOPE".to_string()),
        ("side", "BUY".to_string()),
        ("type", "LIMIT".to_string()),
        ("timeInForce", "GTC".to_string()),
        ("quantity", "0.01".to_string()),
        ("price", "1.2".to_string()),
        ("newClientOrderId", ctx.client_id("con05-order-limit")),
    ];
    let mut order_count = 0u64;
    let mut got_order_429 = false;
    for _ in 0..(order_limit + 5) {
        order_count += 1;
        let response =
            ctx.client
                .post_form_headers("/api/v3/order", &order_form, &order_headers)?;
        if response.status == 429 {
            let headers = expect_429_and_418(&response, 429, -1015, "order_limit")?;
            ensure(
                order_count == order_limit + 1,
                format!(
                    "order 429 at request {order_count}, expected {}",
                    order_limit + 1
                ),
            )?;
            ensure(
                headers.order_count_10s > order_limit,
                "order 429 header count not over limit",
            )?;
            got_order_429 = true;
            break;
        }
        expect_shared_error(&response, 400, -1121, "invalid_symbol", None)?;
        let headers = expect_rate_headers(&response)?;
        ensure(
            headers.order_count_10s == order_count,
            format!(
                "order count header {} != {}",
                headers.order_count_10s, order_count
            ),
        )?;
    }
    ensure(got_order_429, "order rate limit never returned 429")?;
    let order_418 = ctx.client.post_form_headers(
        "/api/v3/order",
        &order_form,
        &order_headers,
    )?;
    let headers_order_418 = expect_429_and_418(&order_418, 418, -1015, "order_limit")?;
    ensure(
        headers_order_418.order_count_10s > order_limit,
        "repeat order violation should stay over limit",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_ticket_has_action_required_fields() {
        let ticket = native_spot_ticket(5, "cid");
        assert_eq!(ticket["user_id"], 5);
        assert_eq!(ticket["type"], "Limit");
        assert_eq!(ticket["tif"], "GTC");
    }
}
