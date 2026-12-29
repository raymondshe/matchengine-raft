// API-CON-03: idempotency and retries across native, compatibility and transfers.

use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::assertions::{
    ensure, expect_legacy_error, expect_shared_error, extract_lifecycle_state, poll_until,
    poll_until_state, require_json_array, require_json_object, require_status, TestResult,
};
use crate::flows::{
    amend_native, cancel_native, expect_no_state_change, place_native, snapshot_user_state,
    transfer_request, value_str, wait_transfer_complete, wait_transfer_history,
};
use crate::oracle::{decimal_text, floor_multiple, parse_decimal_str};
use crate::stack::TestContext;

pub const CASE_ID: &str = "API-CON-03";
pub const CASE_NAME: &str = "Idempotency and retries";
pub const SUITE: &str = "foundation";
pub const DESCRIPTION: &str =
    "Same client key + same payload returns one economic effect, changed payload rejects, duplicate cancel/amend and transfer retries stay single-effect.";

fn spot_payload(user: u64, client_order_id: &str) -> Value {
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

fn run_put_fields(body: &Value, overrides: &[(&str, Value)]) -> Value {
    let mut object = body.as_object().cloned().unwrap_or_default();
    for (key, value) in overrides {
        object.insert((*key).to_string(), value.clone());
    }
    Value::Object(object)
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let transfer_timeout = ctx.timing().transfer_timeout();
    let user = ctx.user("idempotency")?;
    let spot_symbol = ctx.profile.symbols.spot.symbol.clone();
    let spot_target = ctx.profile.symbols.spot.target.clone();
    let perp_symbol = ctx.profile.symbols.perp.symbol.clone();
    let perp_target = ctx.profile.symbols.perp.target.clone();

    // ------------------------------------------------------------ native spot retry / cancel / amend
    let client_id = ctx.client_id("con03-native-spot");
    let payload = spot_payload(user, &client_id);
    let first = place_native(&mut ctx.client, &payload)?;
    let first_body = require_json_object(&first, Some(202))?.clone();
    let first_value = Value::Object(first_body.clone());
    let intent_id = value_str(&first_value, "intent_id")?.to_string();
    let status_url = value_str(&first_value, "status_url")?.to_string();
    let opened = poll_until_state(
        &mut ctx.client,
        &status_url,
        &["open", "filled"],
        order_timeout,
        poll_interval,
        "native spot open",
    )?;
    let sequence = opened
        .get("engine_sequence")
        .and_then(Value::as_u64)
        .ok_or_else(|| crate::assertions::Failure::new("open order missing engine_sequence"))?;
    ensure(
        opened.get("state").and_then(Value::as_str) == Some("open"),
        "native spot order expected open",
    )?;

    let before_replay = snapshot_user_state(ctx, user)?;
    let replay = place_native(&mut ctx.client, &payload)?;
    require_status(&replay, &[200, 202])?;
    let replay_body = require_json_object(&replay, None)?.clone();
    ensure(
        replay_body.get("intent_id").and_then(Value::as_str) == Some(intent_id.as_str()),
        format!("native replay returned different intent_id: {replay_body:?}"),
    )?;
    let after_replay = snapshot_user_state(ctx, user)?;
    expect_no_state_change(&before_replay, &after_replay)?;

    let changed = place_native(
        &mut ctx.client,
        &run_put_fields(&payload, &[("price", json!("1.21"))]),
    )?;
    expect_legacy_error(&changed, 409, -2010, "duplicate_client_key", None)?;
    let after_changed = snapshot_user_state(ctx, user)?;
    expect_no_state_change(&before_replay, &after_changed)?;

    let first_cancel = cancel_native(
        &mut ctx.client,
        &spot_target,
        user,
        "Buy",
        "1.2",
        sequence,
        0,
    )?;
    require_range_status(&first_cancel, &[200, 202])?;
    poll_until_state(
        &mut ctx.client,
        &status_url,
        &["cancelled"],
        order_timeout,
        poll_interval,
        "native spot cancel",
    )?;
    let before_second_cancel = snapshot_user_state(ctx, user)?;
    let second_cancel = cancel_native(
        &mut ctx.client,
        &spot_target,
        user,
        "Buy",
        "1.2",
        sequence,
        0,
    )?;
    let second_cancel_body = require_json_object(&second_cancel, Some(200))?.clone();
    ensure(
        second_cancel_body.get("state").and_then(Value::as_str) == Some("cancelled")
            && second_cancel_body.get("status").and_then(Value::as_str) == Some("CANCELED"),
        format!("duplicate native cancel not idempotent: {second_cancel_body:?}"),
    )?;
    let after_second_cancel = snapshot_user_state(ctx, user)?;
    expect_no_state_change(&before_second_cancel, &after_second_cancel)?;

    // Native amend once, then stale retry is rejected without a second effect.
    let amend_client_id = ctx.client_id("con03-native-amend");
    let amend_place = place_native(&mut ctx.client, &spot_payload(user, &amend_client_id))?;
    let amend_place_body = require_json_object(&amend_place, Some(202))?.clone();
    let amend_place_value = Value::Object(amend_place_body);
    let amend_status_url = value_str(&amend_place_value, "status_url")?.to_string();
    let amend_opened = poll_until_state(
        &mut ctx.client,
        &amend_status_url,
        &["open"],
        order_timeout,
        poll_interval,
        "amend order open",
    )?;
    let old_sequence = amend_opened["engine_sequence"]
        .as_u64()
        .ok_or_else(|| crate::assertions::Failure::new("amend order missing sequence"))?;
    let amend_response = amend_native(
        &mut ctx.client,
        &spot_target,
        user,
        "Buy",
        "1.2",
        old_sequence,
        Some("1.21"),
        Some("0.02"),
        0,
    )?;
    require_status(&amend_response, &[200])?;
    let amended = poll_until(
        "native amend settles",
        order_timeout,
        poll_interval,
        || {
            let response = ctx.client.get(&amend_status_url, &[])?;
            if response.status != 200 || !response.is_json() {
                return Ok(None);
            }
            let body = &response.body;
            if extract_lifecycle_state(body).as_deref() == Some("open")
                && body.get("engine_sequence").and_then(Value::as_u64) != Some(old_sequence)
            {
                Ok(Some(body.clone()))
            } else {
                Ok(None)
            }
        },
    )?;
    let new_sequence = amended["engine_sequence"]
        .as_u64()
        .ok_or_else(|| crate::assertions::Failure::new("amended order missing new sequence"))?;
    let v3_query = ctx.client.get(
        "/api/v3/order",
        &[
            ("symbol", spot_symbol.clone()),
            ("orderId", new_sequence.to_string()),
            ("userId", user.to_string()),
        ],
    )?;
    let v3_query_body = require_json_object(&v3_query, Some(200))?.clone();
    ensure(
        v3_query_body.get("price").and_then(Value::as_str) == Some("1.21")
            && v3_query_body.get("origQty").and_then(Value::as_str) == Some("0.02"),
        format!("amend did not apply exactly once: {v3_query_body:?}"),
    )?;
    let before_amend_retry = snapshot_user_state(ctx, user)?;
    let amend_retry = amend_native(
        &mut ctx.client,
        &spot_target,
        user,
        "Buy",
        "1.2",
        old_sequence,
        Some("1.21"),
        Some("0.02"),
        0,
    )?;
    expect_legacy_error(&amend_retry, 404, -2011, "order_not_found", None)?;
    let after_amend_retry = snapshot_user_state(ctx, user)?;
    expect_no_state_change(&before_amend_retry, &after_amend_retry)?;
    let _ = cancel_native(
        &mut ctx.client,
        &spot_target,
        user,
        "Buy",
        "1.21",
        new_sequence,
        0,
    )?;
    poll_until_state(
        &mut ctx.client,
        &amend_status_url,
        &["cancelled"],
        order_timeout,
        poll_interval,
        "amended order cancel",
    )?;

    // ------------------------------------------------------------ /api/v3 idempotency
    let v3_client_id = ctx.client_id("con03-v3");
    let v3_form = vec![
        ("symbol", spot_symbol.clone()),
        ("side", "BUY".to_string()),
        ("type", "LIMIT".to_string()),
        ("timeInForce", "GTC".to_string()),
        ("quantity", "0.01".to_string()),
        ("price", "1.2".to_string()),
        ("userId", user.to_string()),
        ("newClientOrderId", v3_client_id.clone()),
        ("newOrderRespType", "RESULT".to_string()),
    ];
    let v3_place = ctx.client.post_form("/api/v3/order", &v3_form)?;
    let v3_place_body = require_json_object(&v3_place, Some(200))?.clone();
    let v3_order_id = v3_place_body["orderId"]
        .as_u64()
        .ok_or_else(|| crate::assertions::Failure::new("v3 order missing orderId"))?;
    let before_v3_replay = snapshot_user_state(ctx, user)?;
    let v3_replay = ctx.client.post_form("/api/v3/order", &v3_form)?;
    let v3_replay_body = require_json_object(&v3_replay, Some(200))?.clone();
    ensure(
        v3_replay_body.get("orderId").and_then(Value::as_u64) == Some(v3_order_id),
        format!("v3 replay returned different orderId: {v3_replay_body:?}"),
    )?;
    let after_v3_replay = snapshot_user_state(ctx, user)?;
    expect_no_state_change(&before_v3_replay, &after_v3_replay)?;
    let mut changed_form = v3_form.clone();
    for pair in &mut changed_form {
        if pair.0 == "price" {
            pair.1 = "1.21".to_string();
        }
    }
    let v3_changed = ctx.client.post_form("/api/v3/order", &changed_form)?;
    expect_shared_error(&v3_changed, 409, -2010, "duplicate_client_key", None)?;
    let after_v3_changed = snapshot_user_state(ctx, user)?;
    expect_no_state_change(&before_v3_replay, &after_v3_changed)?;
    let v3_cancel_query = vec![
        ("symbol", spot_symbol.clone()),
        ("orderId", v3_order_id.to_string()),
        ("userId", user.to_string()),
    ];
    let v3_cancel = ctx.client.delete("/api/v3/order", &v3_cancel_query)?;
    require_status(&v3_cancel, &[200, 202])?;
    let v3_cancel_body = require_json_object(&v3_cancel, None)?.clone();
    ensure(
        matches!(
            v3_cancel_body.get("status").and_then(Value::as_str),
            Some("PENDING_CANCEL") | Some("CANCELED")
        ),
        format!("unexpected v3 cancel status: {v3_cancel_body:?}"),
    )?;
    let canceled = poll_until(
        "v3 order reaches CANCELED",
        order_timeout,
        poll_interval,
        || {
            let response = ctx.client.get("/api/v3/order", &v3_cancel_query)?;
            if response.status != 200 || !response.is_json() {
                return Ok(None);
            }
            if response.body.get("status").and_then(Value::as_str) == Some("CANCELED") {
                Ok(Some(response.body.clone()))
            } else {
                Ok(None)
            }
        },
    )?;
    ensure(
        canceled.get("status").and_then(Value::as_str) == Some("CANCELED"),
        "v3 cancel did not converge",
    )?;
    let v3_cancel_replay = ctx.client.delete("/api/v3/order", &v3_cancel_query)?;
    require_status(&v3_cancel_replay, &[200, 202])?;
    let _ = require_json_object(&v3_cancel_replay, None)?;
    let v3_all_response = ctx.client.get(
        "/api/v3/allOrders",
        &[
            ("symbol", spot_symbol.clone()),
            ("userId", user.to_string()),
            ("limit", "100".to_string()),
        ],
    )?;
    let v3_all = require_json_array(&v3_all_response, Some(200))?;
    let v3_count = v3_all
        .iter()
        .filter(|row| row.get("clientOrderId").and_then(Value::as_str) == Some(v3_client_id.as_str()))
        .count();
    ensure(v3_count == 1, format!("v3 duplicate created {v3_count} orders"))?;

    // ------------------------------------------------------------ transfer + /fapi idempotency
    let transfer_client_id = ctx.client_id("con03-transfer");
    let transfer = transfer_request(
        &mut ctx.client,
        user,
        &perp_target,
        "deposit",
        "500",
        &transfer_client_id,
        true,
    )?;
    let transfer_body = require_json_object(&transfer, Some(202))?.clone();
    let transfer_id = value_str(&Value::Object(transfer_body.clone()), "transfer_id")?.to_string();
    ensure(
        transfer_body.get("state").and_then(Value::as_str) == Some("pending"),
        format!("unexpected transfer initial state: {transfer_body:?}"),
    )?;
    let transfer_retry = transfer_request(
        &mut ctx.client,
        user,
        &perp_target,
        "deposit",
        "500",
        &transfer_client_id,
        true,
    )?;
    let transfer_retry_body = require_json_object(&transfer_retry, Some(202))?.clone();
    ensure(
        transfer_retry_body.get("transfer_id").and_then(Value::as_str) == Some(transfer_id.as_str()),
        format!("transfer retry returned different id: {transfer_retry_body:?}"),
    )?;
    wait_transfer_complete(
        &mut ctx.client,
        user,
        &transfer_id,
        Some(&perp_target),
        transfer_timeout,
        poll_interval,
    )?;
    let transfer_after = transfer_request(
        &mut ctx.client,
        user,
        &perp_target,
        "deposit",
        "500",
        &transfer_client_id,
        true,
    )?;
    let transfer_after_body = require_json_object(&transfer_after, Some(202))?.clone();
    ensure(
        transfer_after_body.get("transfer_id").and_then(Value::as_str) == Some(transfer_id.as_str()),
        "transfer retry after completion returned different id",
    )?;
    let transfer_rows = wait_transfer_history(
        &mut ctx.client,
        user,
        &[transfer_id.as_str()],
        transfer_timeout,
        poll_interval,
    )?;
    let matching_transfers = transfer_rows
        .iter()
        .filter(|row| {
            row.get("transfer_id")
                .map(|value| {
                    value.as_str().map(str::to_string).unwrap_or_else(|| value.to_string())
                })
                .as_deref()
                == Some(transfer_id.as_str())
        })
        .count();
    ensure(matching_transfers == 1, "transfer retry duplicated transfer row")?;
    let income_response = ctx.client.get(
        "/fapi/v1/income",
        &[
            ("symbol", perp_symbol.clone()),
            ("userId", user.to_string()),
            ("limit", "200".to_string()),
        ],
    )?;
    let income_rows = require_json_array(&income_response, Some(200))?;
    let transfer_income = income_rows
        .iter()
        .filter(|row| row.get("transactionId").and_then(Value::as_str) == Some(transfer_id.as_str()))
        .count();
    ensure(transfer_income == 1, "transfer retry duplicated income row")?;

    let mark_response = ctx
        .client
        .get("/fapi/v1/premiumIndex", &[("symbol", perp_symbol.clone())])?;
    let mark_body = require_json_object(&mark_response, Some(200))?.clone();
    let market = Value::Object(mark_body);
    let mark = crate::flows::value_decimal(&market, "markPrice")?;
    let tick = parse_decimal_str(&ctx.profile.symbols.perp.price_tick, "perp tick")?;
    let ref_price = floor_multiple(mark * Decimal::from(98) / Decimal::from(100), tick)?;
    let ref_text = decimal_text(ref_price);
    let fapi_client_id = ctx.client_id("con03-fapi");
    let fapi_form = vec![
        ("symbol", perp_symbol.clone()),
        ("side", "BUY".to_string()),
        ("type", "LIMIT".to_string()),
        ("timeInForce", "GTC".to_string()),
        ("quantity", "0.0001".to_string()),
        ("price", ref_text.clone()),
        ("userId", user.to_string()),
        ("newClientOrderId", fapi_client_id.clone()),
        ("newOrderRespType", "RESULT".to_string()),
    ];
    let fapi_place = ctx.client.post_form("/fapi/v1/order", &fapi_form)?;
    let fapi_place_body = require_json_object(&fapi_place, Some(200))?.clone();
    let fapi_order_id = fapi_place_body["orderId"]
        .as_u64()
        .ok_or_else(|| crate::assertions::Failure::new("fapi order missing orderId"))?;
    let before_fapi_replay = snapshot_user_state(ctx, user)?;
    let fapi_replay = ctx.client.post_form("/fapi/v1/order", &fapi_form)?;
    let fapi_replay_body = require_json_object(&fapi_replay, Some(200))?.clone();
    ensure(
        fapi_replay_body.get("orderId").and_then(Value::as_u64) == Some(fapi_order_id),
        "fapi replay returned different orderId",
    )?;
    let after_fapi_replay = snapshot_user_state(ctx, user)?;
    expect_no_state_change(&before_fapi_replay, &after_fapi_replay)?;
    let mut fapi_changed = fapi_form.clone();
    for pair in &mut fapi_changed {
        if pair.0 == "price" {
            pair.1 = decimal_text(ref_price + tick);
        }
    }
    let fapi_changed_response = ctx.client.post_form("/fapi/v1/order", &fapi_changed)?;
    expect_shared_error(&fapi_changed_response, 409, -2010, "perp_conflict", None)?;
    let after_fapi_changed = snapshot_user_state(ctx, user)?;
    expect_no_state_change(&before_fapi_replay, &after_fapi_changed)?;
    let fapi_query = vec![
        ("symbol", perp_symbol.clone()),
        ("orderId", fapi_order_id.to_string()),
        ("userId", user.to_string()),
    ];
    let fapi_cancel = ctx.client.delete("/fapi/v1/order", &fapi_query)?;
    require_status(&fapi_cancel, &[200, 202])?;
    let _ = require_json_object(&fapi_cancel, None)?;
    let fapi_canceled = poll_until(
        "fapi order reaches CANCELED",
        order_timeout,
        poll_interval,
        || {
            let response = ctx.client.get("/fapi/v1/order", &fapi_query)?;
            if response.status != 200 || !response.is_json() {
                return Ok(None);
            }
            if response.body.get("status").and_then(Value::as_str) == Some("CANCELED") {
                Ok(Some(response.body.clone()))
            } else {
                Ok(None)
            }
        },
    )?;
    ensure(
        fapi_canceled.get("status").and_then(Value::as_str) == Some("CANCELED"),
        "fapi cancel did not converge",
    )?;
    let fapi_cancel_replay = ctx.client.delete("/fapi/v1/order", &fapi_query)?;
    if matches!(fapi_cancel_replay.status, 200 | 202) {
        let _ = require_json_object(&fapi_cancel_replay, None)?;
    } else {
        // Repeat cancel after the terminal state reports Unknown order sent.
        expect_shared_error(&fapi_cancel_replay, 400, -2011, "order_not_found", None)?;
    }
    let fapi_all_response = ctx.client.get(
        "/fapi/v1/allOrders",
        &[
            ("symbol", perp_symbol.clone()),
            ("userId", user.to_string()),
            ("limit", "100".to_string()),
        ],
    )?;
    let fapi_all = require_json_array(&fapi_all_response, Some(200))?;
    let fapi_count = fapi_all
        .iter()
        .filter(|row| row.get("clientOrderId").and_then(Value::as_str) == Some(fapi_client_id.as_str()))
        .count();
    ensure(fapi_count == 1, format!("fapi duplicate created {fapi_count} orders"))?;
    Ok(())
}

fn require_range_status(
    response: &crate::client::Response,
    statuses: &[u16],
) -> TestResult<()> {
    require_status(response, statuses)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_override_helper_replaces_fields() {
        let base = spot_payload(7, "cid");
        assert_eq!(base["user_id"], 7);
        let changed = run_put_fields(&base, &[("price", json!("1.21"))]);
        assert_eq!(changed["price"], "1.21");
        assert_eq!(changed["client_order_id"], "cid");
        let empty = run_put_fields(&json!([]), &[("a", json!(1))]);
        assert_eq!(empty["a"], 1);
    }

    #[test]
    fn require_range_status_accepts_either() {
        let response = crate::client::Response {
            method: "GET".into(),
            path: "/x".into(),
            status: 202,
            headers: std::collections::BTreeMap::new(),
            content_type: "application/json".into(),
            body: json!({}),
            raw: Vec::new(),
            elapsed_ms: 0,
        };
        require_range_status(&response, &[200, 202]).unwrap();
        assert!(require_range_status(&response, &[200]).is_err());
    }
}
