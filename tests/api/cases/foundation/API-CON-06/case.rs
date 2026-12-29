// API-CON-06: cross-route consistency after spot and perp lifecycle steps.

use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::assertions::{
    ensure, expect_shared_error, poll_until, poll_until_state, require_json_array,
    require_json_object, TestResult,
};
use crate::flows::{
    cancel_native, find_order_row, get_assets, place_native, transfer_request, value_str,
    wait_transfer_complete,
};
use crate::oracle::{balance_differences, balances_from_account_body, parse_decimal_value};
use crate::stack::TestContext;

pub const CASE_ID: &str = "API-CON-06";
pub const CASE_NAME: &str = "Cross-route consistency";
pub const SUITE: &str = "foundation";
pub const DESCRIPTION: &str =
    "Native, compatibility, account and position reads agree after list/cancel/fill, with no cross-user or cross-product leakage.";

fn require_row<'a>(rows: &'a [Value], label: &str) -> TestResult<&'a Value> {
    rows.first()
        .ok_or_else(|| crate::assertions::Failure::new(format!("{label}: expected a row, got none")))
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let transfer_timeout = ctx.timing().transfer_timeout();
    let user = ctx.user("cross_route")?;
    let other_slot = ctx.user("other_user")?;
    let other = if other_slot == user { user + 1 } else { other_slot };
    let spot_symbol = ctx.profile.symbols.spot.symbol.clone();
    let spot_target = ctx.profile.symbols.spot.target.clone();
    let perp_symbol = ctx.profile.symbols.perp.symbol.clone();
    let perp_target = ctx.profile.symbols.perp.target.clone();

    // ------------------------------------------------------------ spot rest -> reads -> cancel
    let spot_client_id = ctx.client_id("con06-spot");
    let place = place_native(
        &mut ctx.client,
        &json!({
            "target": spot_target,
            "user_id": user,
            "side": "Buy",
            "type": "Limit",
            "tif": "GTC",
            "price": "1.2",
            "volume": "0.01",
            "volume_unit": "base",
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": spot_client_id,
            "wait_ms": 0,
        }),
    )?;
    let place_body = require_json_object(&place, Some(202))?.clone();
    let place_value = Value::Object(place_body);
    let intent_id = value_str(&place_value, "intent_id")?.to_string();
    let status_url = value_str(&place_value, "status_url")?.to_string();
    let open = poll_until_state(
        &mut ctx.client,
        &status_url,
        &["open"],
        order_timeout,
        poll_interval,
        "cross-route spot open",
    )?;
    let sequence = open["engine_sequence"]
        .as_u64()
        .ok_or_else(|| crate::assertions::Failure::new("missing engine_sequence"))?;

    let v3_query = ctx.client.get(
        "/api/v3/order",
        &[
            ("symbol", spot_symbol.clone()),
            ("orderId", sequence.to_string()),
            ("userId", user.to_string()),
        ],
    )?;
    let v3_order = require_json_object(&v3_query, Some(200))?.clone();
    ensure(
        v3_order.get("clientOrderId").and_then(Value::as_str) == Some(spot_client_id.as_str())
            && v3_order.get("intentId").and_then(Value::as_str) == Some(intent_id.as_str())
            && v3_order.get("side").and_then(Value::as_str) == Some("BUY")
            && v3_order.get("type").and_then(Value::as_str) == Some("LIMIT")
            && v3_order.get("status").and_then(Value::as_str) == Some("NEW")
            && v3_order.get("price").and_then(Value::as_str) == Some("1.2")
            && v3_order.get("origQty").and_then(Value::as_str) == Some("0.01")
            && v3_order.get("executedQty").and_then(Value::as_str) == Some("0"),
        format!("v3 order disagrees with native open view: {v3_order:?}"),
    )?;
    ensure(v3_order.get("isWorking").and_then(Value::as_bool) == Some(true), "v3 open order must be working")?;

    let all_orders_response = ctx.client.get(
        "/api/v3/allOrders",
        &[
            ("symbol", spot_symbol.clone()),
            ("userId", user.to_string()),
            ("limit", "100".into()),
        ],
    )?;
    let all_orders = require_json_array(&all_orders_response, Some(200))?;
    let row = find_order_row(all_orders, Some(sequence), Some(&spot_client_id), Some(&intent_id))
        .ok_or_else(|| crate::assertions::Failure::new("allOrders missing native order"))?;
    ensure(
        row.get("status").and_then(Value::as_str) == Some("NEW")
            && row.get("price").and_then(Value::as_str) == Some("1.2"),
        "allOrders row disagrees with order query",
    )?;
    let open_response = ctx.client.get(
        "/api/v3/openOrders",
        &[("symbol", spot_symbol.clone()), ("userId", user.to_string())],
    )?;
    let open_rows = require_json_array(&open_response, Some(200))?;
    ensure(
        find_order_row(open_rows, Some(sequence), None, None).is_some(),
        "openOrders missing native order",
    )?;

    // account projections agree exactly
    let assets = get_assets(&mut ctx.client, &spot_target, user)?;
    let account_response = ctx.client.get(
        "/api/v3/account",
        &[("userId", user.to_string())],
    )?;
    let account_body = require_json_object(&account_response, Some(200))?.clone();
    let account_value = Value::Object(account_body);
    ensure(
        account_value.get("accountType").and_then(Value::as_str) == Some("SPOT"),
        "v3 accountType must be SPOT",
    )?;
    let account_balances = balances_from_account_body(&account_value)?;
    let diffs = balance_differences(&assets, &account_balances);
    ensure(
        diffs.is_empty(),
        format!("account/assets balance disagreement: {diffs:?}"),
    )?;

    // cross-user and cross-product isolation
    let other_order = ctx.client.get(
        "/api/v3/order",
        &[
            ("symbol", spot_symbol.clone()),
            ("orderId", sequence.to_string()),
            ("userId", other.to_string()),
        ],
    )?;
    // Pinned known gap: orderId lookup does not check ownership, while the
    // origClientOrderId lookup below is user-scoped.
    ensure(
        other_order.status == 200
            && require_json_object(&other_order, Some(200))?
                .get("clientOrderId")
                .and_then(Value::as_str)
                == Some(spot_client_id.as_str()),
        format!("orderId ownership gap changed: {}", other_order.summary()),
    )?;
    ensure(
        ctx.manifest
            .known_gaps
            .iter()
            .any(|gap| gap.id == "compat-order-query-not-owner-scoped"),
        "manifest must record compat-order-query-not-owner-scoped gap",
    )?;
    let other_order_by_client = ctx.client.get(
        "/api/v3/order",
        &[
            ("symbol", spot_symbol.clone()),
            ("origClientOrderId", spot_client_id.clone()),
            ("userId", other.to_string()),
        ],
    )?;
    expect_shared_error(&other_order_by_client, 400, -2011, "order_not_found", None)?;
    let other_all = ctx.client.get(
        "/api/v3/allOrders",
        &[
            ("symbol", spot_symbol.clone()),
            ("userId", other.to_string()),
            ("limit", "100".into()),
        ],
    )?;
    let other_rows = require_json_array(&other_all, Some(200))?;
    ensure(
        find_order_row(other_rows, None, Some(&spot_client_id), None).is_none(),
        "other user's allOrders leaked order",
    )?;
    let wrong_product_spot = ctx.client.get(
        "/api/v3/order",
        &[
            ("symbol", perp_symbol.clone()),
            ("orderId", sequence.to_string()),
            ("userId", user.to_string()),
        ],
    )?;
    expect_shared_error(&wrong_product_spot, 400, -1121, "invalid_symbol", None)?;
    let wrong_product_perp = ctx.client.get(
        "/fapi/v1/order",
        &[
            ("symbol", spot_symbol.clone()),
            ("orderId", sequence.to_string()),
            ("userId", user.to_string()),
        ],
    )?;
    expect_shared_error(&wrong_product_perp, 400, -1121, "invalid_symbol", None)?;

    let _ = cancel_native(
        &mut ctx.client,
        &spot_target,
        user,
        "Buy",
        "1.2",
        sequence,
        0,
    )?;
    let cancelled = poll_until_state(
        &mut ctx.client,
        &status_url,
        &["cancelled"],
        order_timeout,
        poll_interval,
        "cross-route cancel",
    )?;
    ensure(
        cancelled.get("status").and_then(Value::as_str) == Some("CANCELED"),
        "native cancel status must be CANCELED",
    )?;
    let v3_after = ctx.client.get(
        "/api/v3/order",
        &[
            ("symbol", spot_symbol.clone()),
            ("orderId", sequence.to_string()),
            ("userId", user.to_string()),
        ],
    )?;
    let v3_after_body = require_json_object(&v3_after, Some(200))?.clone();
    ensure(
        v3_after_body.get("status").and_then(Value::as_str) == Some("CANCELED")
            && v3_after_body.get("isWorking").and_then(Value::as_bool) == Some(false)
            && v3_after_body.get("executedQty").and_then(Value::as_str) == Some("0"),
        format!("v3 order after cancel disagrees: {v3_after_body:?}"),
    )?;
    let open_after = ctx.client.get(
        "/api/v3/openOrders",
        &[("symbol", spot_symbol.clone()), ("userId", user.to_string())],
    )?;
    let open_after_rows = require_json_array(&open_after, Some(200))?;
    ensure(
        find_order_row(open_after_rows, Some(sequence), None, None).is_none(),
        "canceled order remained in openOrders",
    )?;
    let all_after = ctx.client.get(
        "/api/v3/allOrders",
        &[
            ("symbol", spot_symbol.clone()),
            ("userId", user.to_string()),
            ("limit", "100".into()),
        ],
    )?;
    let all_after_rows = require_json_array(&all_after, Some(200))?;
    let row_after = find_order_row(all_after_rows, Some(sequence), None, None)
        .ok_or_else(|| crate::assertions::Failure::new("allOrders missing canceled order"))?;
    ensure(
        row_after.get("status").and_then(Value::as_str) == Some("CANCELED"),
        "allOrders row not CANCELED",
    )?;
    let assets_after = get_assets(&mut ctx.client, &spot_target, user)?;
    let account_after = ctx.client.get("/api/v3/account", &[("userId", user.to_string())])?;
    let account_after_value =
        Value::Object(require_json_object(&account_after, Some(200))?.clone());
    let diffs_after = balance_differences(&assets_after, &balances_from_account_body(&account_after_value)?);
    ensure(diffs_after.is_empty(), format!("post-cancel balances disagree: {diffs_after:?}"))?;

    // Baseline perp projections agree even when the fixed account already has a position.
    let native_positions = ctx.client.get(
        "/api/v1/perp/positions",
        &[("target", perp_target.clone()), ("user_id", user.to_string())],
    )?;
    let risk_positions = ctx.client.get(
        "/fapi/v1/positionRisk",
        &[("symbol", perp_symbol.clone()), ("userId", user.to_string())],
    )?;
    let baseline_native_rows = require_json_array(&native_positions, Some(200))?;
    let baseline_risk_rows = require_json_array(&risk_positions, Some(200))?;
    let baseline_size = baseline_native_rows
        .first()
        .and_then(|row| row.get("position"))
        .and_then(|position| position.get("size"))
        .map(|size| parse_decimal_value(size, "baseline size"))
        .transpose()?
        .unwrap_or(Decimal::ZERO);
    if baseline_size.is_zero() {
        ensure(
            baseline_risk_rows.is_empty(),
            "baseline flat native position should match empty positionRisk",
        )?;
    } else {
        let risk = require_row(baseline_risk_rows, "baseline positionRisk")?;
        ensure(
            parse_decimal_value(&risk["positionAmt"], "positionAmt")? == baseline_size,
            "baseline native position and positionRisk disagree",
        )?;
    }

    // ------------------------------------------------------------ perp fill and position agreement
    let transfer_client_id = ctx.client_id("con06-transfer");
    let transfer = transfer_request(
        &mut ctx.client,
        user,
        &perp_target,
        "deposit",
        "100",
        &transfer_client_id,
        true,
    )?;
    let transfer_body = require_json_object(&transfer, Some(202))?.clone();
    let transfer_id = value_str(&Value::Object(transfer_body), "transfer_id")?.to_string();
    wait_transfer_complete(
        &mut ctx.client,
        user,
        &transfer_id,
        Some(&perp_target),
        transfer_timeout,
        poll_interval,
    )?;

    let expected_qty = parse_decimal_value(&json!("0.0001"), "expected qty")?;
    let expected_after_open = baseline_size + expected_qty;
    let perp_client_id = ctx.client_id("con06-perp-open");
    let perp_place = place_native(
        &mut ctx.client,
        &json!({
            "target": perp_target,
            "user_id": user,
            "side": "Buy",
            "type": "Market",
            "tif": "IOC",
            "volume": "0.0001",
            "volume_unit": "base",
            "leverage": ctx.profile.symbols.perp.default_test_leverage,
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": perp_client_id,
            "wait_ms": 0,
        }),
    )?;
    let perp_place_body = require_json_object(&perp_place, Some(202))?.clone();
    let perp_place_value = Value::Object(perp_place_body);
    let perp_status_url = value_str(&perp_place_value, "status_url")?.to_string();
    let perp_filled = poll_until_state(
        &mut ctx.client,
        &perp_status_url,
        &["filled"],
        order_timeout,
        poll_interval,
        "perp market fill",
    )?;
    let perp_sequence = perp_filled["engine_sequence"]
        .as_u64()
        .ok_or_else(|| crate::assertions::Failure::new("perp fill missing sequence"))?;
    let fapi_order_response = ctx.client.get(
        "/fapi/v1/order",
        &[
            ("symbol", perp_symbol.clone()),
            ("orderId", perp_sequence.to_string()),
            ("userId", user.to_string()),
        ],
    )?;
    let fapi_order = require_json_object(&fapi_order_response, Some(200))?.clone();
    ensure(
        fapi_order.get("clientOrderId").and_then(Value::as_str) == Some(perp_client_id.as_str())
            && fapi_order.get("status").and_then(Value::as_str) == Some("FILLED")
            && fapi_order.get("side").and_then(Value::as_str) == Some("BUY")
            && fapi_order.get("type").and_then(Value::as_str) == Some("MARKET"),
        format!("fapi order disagrees with native filled intent: {fapi_order:?}"),
    )?;
    let perp_account_response = ctx.client.get(
        "/api/v1/perp/account",
        &[("target", perp_target.clone()), ("user_id", user.to_string())],
    )?;
    let perp_account = require_json_object(&perp_account_response, Some(200))?.clone();
    let native_positions_response = poll_until(
        "native perp position visible",
        order_timeout,
        poll_interval,
        || {
            let response = ctx.client.get(
                "/api/v1/perp/positions",
                &[("target", perp_target.clone()), ("user_id", user.to_string())],
            )?;
            let has_open = response
                .body
                .as_array()
                .map(|rows| {
                    rows.iter().any(|row| {
                        row.get("position")
                            .and_then(|position| position.get("size"))
                            .and_then(|size| parse_decimal_value(size, "size").ok())
                            == Some(expected_after_open)
                    })
                })
                .unwrap_or(false);
            if response.status == 200 && has_open {
                Ok(Some(response))
            } else {
                Ok(None)
            }
        },
    )?;
    let native_positions_rows = require_json_array(&native_positions_response, Some(200))?;
    let native_position = require_row(native_positions_rows, "native perp positions")?;
    let position_object = native_position
        .get("position")
        .and_then(Value::as_object)
        .ok_or_else(|| crate::assertions::Failure::new("native position missing position object"))?;
    let risk_response = poll_until(
        "positionRisk visible",
        order_timeout,
        poll_interval,
        || {
            let response = ctx.client.get(
                "/fapi/v1/positionRisk",
                &[("symbol", perp_symbol.clone()), ("userId", user.to_string())],
            )?;
            if response.status == 200
                && response.body.as_array().is_some_and(|rows| {
                    rows.iter().any(|row| {
                        row.get("positionAmt")
                            .and_then(|value| parse_decimal_value(value, "positionAmt").ok())
                            == Some(expected_after_open)
                    })
                })
            {
                Ok(Some(response))
            } else {
                Ok(None)
            }
        },
    )?;
    let risk_rows = require_json_array(&risk_response, Some(200))?;
    let risk = require_row(risk_rows, "positionRisk")?;
    let trade_response = ctx.client.get(
        "/fapi/v1/userTrades",
        &[
            ("symbol", perp_symbol.clone()),
            ("userId", user.to_string()),
            ("limit", "100".into()),
        ],
    )?;
    let trade_rows = require_json_array(&trade_response, Some(200))?;
    let trade = trade_rows
        .iter()
        .find(|row| row.get("orderId").and_then(Value::as_u64) == Some(perp_sequence))
        .ok_or_else(|| crate::assertions::Failure::new("userTrades missing filled perp order"))?;
    let trade_price = parse_decimal_value(&trade["price"], "trade.price")?;
    let trade_qty = parse_decimal_value(&trade["qty"], "trade.qty")?;
    ensure(
        trade_qty == expected_qty
            && trade.get("clientOrderId").and_then(Value::as_str) == Some(perp_client_id.as_str())
            && trade.get("buyer").and_then(Value::as_bool) == Some(true),
        "userTrades row mismatch",
    )?;
    ensure(trade_price > Decimal::ZERO, "trade price must be positive")?;
    let native_position_value = Value::Object(position_object.clone());
    let native_entry = parse_decimal_value(&native_position_value["entry_price"], "entry_price")?;
    ensure(
        parse_decimal_value(&native_position_value["size"], "size")? == expected_after_open,
        "native position size did not grow by fill",
    )?;
    ensure(
        parse_decimal_value(&risk["positionAmt"], "positionAmt")? == expected_after_open
            && parse_decimal_value(&risk["entryPrice"], "entryPrice")? == native_entry
            && risk.get("symbol").and_then(Value::as_str) == Some(perp_symbol.as_str()),
        format!("positionRisk disagrees with native position: {risk:?}"),
    )?;
    let positions_in_account = perp_account["positions"]
        .as_array()
        .ok_or_else(|| crate::assertions::Failure::new("perp account positions missing"))?;
    let account_position = require_row(positions_in_account, "perp account positions")?;
    ensure(
        account_position.get("position").and_then(Value::as_object) == Some(position_object),
        "perp account position and positions route disagree",
    )?;

    // reduce-only close clears both projections
    let close_client_id = ctx.client_id("con06-perp-close");
    let close_place = place_native(
        &mut ctx.client,
        &json!({
            "target": perp_target,
            "user_id": user,
            "side": "Sell",
            "type": "Market",
            "tif": "IOC",
            "volume": "0.0001",
            "volume_unit": "base",
            "leverage": ctx.profile.symbols.perp.default_test_leverage,
            "reduce_only": true,
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": close_client_id,
            "wait_ms": 0,
        }),
    )?;
    let close_body = require_json_object(&close_place, Some(202))?.clone();
    let close_url = value_str(&Value::Object(close_body), "status_url")?.to_string();
    poll_until_state(
        &mut ctx.client,
        &close_url,
        &["filled"],
        order_timeout,
        poll_interval,
        "perp reduce-only fill",
    )?;
    let baseline_flat = baseline_size.is_zero();
    let risk_after = poll_until(
        "positionRisk matches baseline after close",
        order_timeout,
        poll_interval,
        || {
            let response = ctx.client.get(
                "/fapi/v1/positionRisk",
                &[("symbol", perp_symbol.clone()), ("userId", user.to_string())],
            )?;
            if response.status != 200 {
                return Ok(None);
            }
            let rows = response.body.as_array();
            let matches = if baseline_flat {
                rows.is_some_and(|rows| rows.is_empty())
            } else {
                rows.is_some_and(|rows| {
                    rows.iter().any(|row| {
                        row.get("positionAmt")
                            .and_then(|value| parse_decimal_value(value, "positionAmt").ok())
                            == Some(baseline_size)
                    })
                })
            };
            if matches {
                Ok(Some(response))
            } else {
                Ok(None)
            }
        },
    )?;
    let risk_after_rows = require_json_array(&risk_after, Some(200))?;
    let native_after = poll_until(
        "native perp position matches baseline after close",
        order_timeout,
        poll_interval,
        || {
            let response = ctx.client.get(
                "/api/v1/perp/positions",
                &[("target", perp_target.clone()), ("user_id", user.to_string())],
            )?;
            if response.status != 200 {
                return Ok(None);
            }
            let rows = response.body.as_array();
            let matches = if baseline_flat {
                rows.is_some_and(|rows| {
                    rows.is_empty()
                        || rows.iter().all(|row| {
                            row.get("position")
                                .and_then(|position| position.get("size"))
                                .and_then(|size| parse_decimal_value(size, "size").ok())
                                .is_some_and(|size| size.is_zero())
                        })
                })
            } else {
                rows.is_some_and(|rows| {
                    rows.iter().any(|row| {
                        row.get("position")
                            .and_then(|position| position.get("size"))
                            .and_then(|size| parse_decimal_value(size, "size").ok())
                            == Some(baseline_size)
                    })
                })
            };
            if matches {
                Ok(Some(response))
            } else {
                Ok(None)
            }
        },
    )?;
    let native_after_rows = require_json_array(&native_after, Some(200))?;
    if baseline_flat {
        if let Some(row) = native_after_rows.first() {
            let position = row.get("position").and_then(Value::as_object).ok_or_else(|| {
                crate::assertions::Failure::new("closed native position missing position object")
            })?;
            ensure(
                parse_decimal_value(&Value::Object(position.clone())["size"], "closed size")?
                    .is_zero(),
                "native position not flat after close",
            )?;
        }
    } else {
        let row = require_row(native_after_rows, "native baseline position")?;
        let position = row
            .get("position")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                crate::assertions::Failure::new("baseline native position object missing")
            })?;
        let native_entry =
            parse_decimal_value(&Value::Object(position.clone())["entry_price"], "entry_price")?;
        let risk = require_row(risk_after_rows, "baseline positionRisk")?;
        ensure(
            parse_decimal_value(&risk["entryPrice"], "entryPrice")? == native_entry,
            "native and risk entry price disagree at baseline after close",
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_row_returns_first_or_failure() {
        let rows = vec![json!({"a": 1}), json!({"a": 2})];
        assert_eq!(require_row(&rows, "test").unwrap()["a"], 1);
        assert!(require_row(&[], "test").is_err());
    }
}
