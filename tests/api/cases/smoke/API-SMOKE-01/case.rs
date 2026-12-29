// API-SMOKE-01: public-REST spot + perp happy path with exact decimal accounting.

use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::assertions::{
    ensure, poll_until, poll_until_state, require_json_array, require_json_object, TestResult,
};
use crate::flows::{
    fills_for_order, find_order_row, place_native, total_trade_qty, total_trade_quote,
    transfer_request, value_str, wait_transfer_complete, wait_transfer_history,
};
use crate::oracle::{
    adjust_free, apply_spot_fill, balance_differences, decimal_text, parse_decimal_value,
};
use crate::stack::TestContext;

pub const CASE_ID: &str = "API-SMOKE-01";
pub const CASE_NAME: &str = "Public REST spot + perp happy path";
pub const SUITE: &str = "smoke";
pub const DESCRIPTION: &str =
    "Market spot fill, exact balance accounting and cross-route reads, then perp deposit, market open, reduce-only close with PnL reconciliation and withdrawal.";

fn trade_fee_zero(rows: &[Value]) -> TestResult<()> {
    for row in rows {
        ensure(
            row.get("commission").is_some_and(|value| {
                parse_decimal_value(value, "commission")
                    .map(|fee| fee.is_zero())
                    .unwrap_or(false)
            }),
            format!("expected zero commission trade row: {row}"),
        )?;
    }
    Ok(())
}

fn account_available_held(account: &Value) -> TestResult<(Decimal, Decimal)> {
    let block = account
        .get("account")
        .and_then(Value::as_object)
        .ok_or_else(|| crate::assertions::Failure::new("perp account block missing"))?;
    let available = parse_decimal_value(
        block
            .get("available")
            .ok_or_else(|| crate::assertions::Failure::new("perp account available missing"))?,
        "available",
    )?;
    let held = parse_decimal_value(
        block
            .get("held")
            .ok_or_else(|| crate::assertions::Failure::new("perp account held missing"))?,
        "held",
    )?;
    Ok((available, held))
}

fn account_position_fields(account: &Value) -> TestResult<(Decimal, Decimal, Decimal)> {
    let rows = account
        .get("positions")
        .and_then(Value::as_array)
        .ok_or_else(|| crate::assertions::Failure::new("perp account positions missing"))?;
    if rows.is_empty() {
        return Ok((Decimal::ZERO, Decimal::ZERO, Decimal::ZERO));
    }
    let position = rows[0]
        .get("position")
        .and_then(Value::as_object)
        .ok_or_else(|| crate::assertions::Failure::new("perp account position object missing"))?;
    let size = parse_decimal_value(
        position
            .get("size")
            .ok_or_else(|| crate::assertions::Failure::new("position size missing"))?,
        "size",
    )?;
    let entry = parse_decimal_value(
        position
            .get("entry_price")
            .ok_or_else(|| crate::assertions::Failure::new("position entry_price missing"))?,
        "entry_price",
    )?;
    let realized = parse_decimal_value(
        position
            .get("realized_pnl")
            .ok_or_else(|| crate::assertions::Failure::new("position realized_pnl missing"))?,
        "realized_pnl",
    )?;
    Ok((size, entry, realized))
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let transfer_timeout = ctx.timing().transfer_timeout();
    let spot_user = ctx.user("smoke_spot")?;
    let perp_user = ctx.user("smoke_perp")?;
    let spot = ctx.profile.symbols.spot.clone();
    let perp = ctx.profile.symbols.perp.clone();

    // ------------------------------------------------------------ spot market buy fill
    let spot_before = crate::flows::get_assets(&mut ctx.client, &spot.target, spot_user)?;
    let spot_client_id = ctx.client_id("smoke-spot-buy");
    let spot_place = place_native(
        &mut ctx.client,
        &json!({
            "target": spot.target,
            "user_id": spot_user,
            "side": "Buy",
            "type": "Market",
            "tif": "IOC",
            "volume": "0.01",
            "volume_unit": "base",
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": spot_client_id,
            "wait_ms": 0,
        }),
    )?;
    let spot_place_body = require_json_object(&spot_place, Some(202))?.clone();
    let spot_place_value = Value::Object(spot_place_body);
    let spot_intent = value_str(&spot_place_value, "intent_id")?.to_string();
    let spot_status_url = value_str(&spot_place_value, "status_url")?.to_string();
    let spot_filled = poll_until_state(
        &mut ctx.client,
        &spot_status_url,
        &["filled"],
        order_timeout,
        poll_interval,
        "smoke spot market fill",
    )?;
    let spot_sequence = spot_filled["engine_sequence"]
        .as_u64()
        .ok_or_else(|| crate::assertions::Failure::new("spot fill missing sequence"))?;

    let v3_order_response = ctx.client.get(
        "/api/v3/order",
        &[
            ("symbol", spot.symbol.clone()),
            ("orderId", spot_sequence.to_string()),
            ("userId", spot_user.to_string()),
        ],
    )?;
    let v3_order = require_json_object(&v3_order_response, Some(200))?.clone();
    ensure(
        v3_order.get("status").and_then(Value::as_str) == Some("FILLED")
            && v3_order.get("type").and_then(Value::as_str) == Some("MARKET")
            && v3_order.get("side").and_then(Value::as_str) == Some("BUY")
            && v3_order.get("clientOrderId").and_then(Value::as_str) == Some(spot_client_id.as_str())
            && v3_order.get("intentId").and_then(Value::as_str) == Some(spot_intent.as_str()),
        format!("spot filled order cross-route mismatch: {v3_order:?}"),
    )?;
    let spot_trades_response = ctx.client.get(
        "/api/v3/myTrades",
        &[
            ("symbol", spot.symbol.clone()),
            ("userId", spot_user.to_string()),
            ("limit", "100".into()),
        ],
    )?;
    let all_trades = require_json_array(&spot_trades_response, Some(200))?;
    let trades = fills_for_order(all_trades, spot_sequence);
    ensure(!trades.is_empty(), "spot fill produced no myTrades row")?;
    trade_fee_zero(&trades)?;
    let trade_qty = total_trade_qty(&trades)?;
    let trade_quote = total_trade_quote(&trades)?;
    ensure(trade_qty > Decimal::ZERO && trade_quote > Decimal::ZERO, "trade totals must be positive")?;
    ensure(
        parse_decimal_value(&v3_order["executedQty"], "executedQty")? == trade_qty,
        "v3 executedQty disagrees with myTrades sum",
    )?;
    ensure(
        parse_decimal_value(&v3_order["cummulativeQuoteQty"], "cummulativeQuoteQty")? == trade_quote,
        "v3 cummulativeQuoteQty disagrees with myTrades sum",
    )?;

    let spot_expected = apply_spot_fill(
        &spot_before,
        "BUY",
        trade_qty,
        trade_quote,
        &spot.base_asset,
        &spot.quote_asset,
        Decimal::ZERO,
        None,
    )?;
    let spot_after = crate::flows::get_assets(&mut ctx.client, &spot.target, spot_user)?;
    let spot_diffs = balance_differences(&spot_expected, &spot_after);
    ensure(spot_diffs.is_empty(), format!("spot balance accounting mismatch: {spot_diffs:?}"))?;

    let spot_open_orders = ctx.client.get(
        "/api/v3/openOrders",
        &[("symbol", spot.symbol.clone()), ("userId", spot_user.to_string())],
    )?;
    ensure(
        find_order_row(require_json_array(&spot_open_orders, Some(200))?, Some(spot_sequence), None, None)
            .is_none(),
        "filled market order must not rest in openOrders",
    )?;
    let spot_all_orders = ctx.client.get(
        "/api/v3/allOrders",
        &[
            ("symbol", spot.symbol.clone()),
            ("userId", spot_user.to_string()),
            ("limit", "100".into()),
        ],
    )?;
    ensure(
        find_order_row(
            require_json_array(&spot_all_orders, Some(200))?,
            Some(spot_sequence),
            Some(&spot_client_id),
            Some(&spot_intent),
        )
        .is_some(),
        "filled spot order missing from allOrders",
    )?;
    let native_spot_view = ctx.client.get(
        &format!("/api/v1/orders/{spot_intent}"),
        &[("target", spot.target.clone())],
    )?;
    let native_spot_body = require_json_object(&native_spot_view, Some(200))?.clone();
    ensure(
        native_spot_body.get("state").and_then(Value::as_str) == Some("filled")
            && native_spot_body.get("status").and_then(Value::as_str) == Some("FILLED"),
        "native spot intent did not reach filled/FILLED",
    )?;

    // ------------------------------------------------------------ perp deposit
    let perp_spot_before = crate::flows::get_assets(&mut ctx.client, &spot.target, perp_user)?;
    let account_before_response = ctx.client.get(
        "/api/v1/perp/account",
        &[
            ("target", perp.target.clone()),
            ("user_id", perp_user.to_string()),
        ],
    )?;
    let account_before =
        Value::Object(require_json_object(&account_before_response, Some(200))?.clone());
    let (available_before, held_before) = account_available_held(&account_before)?;
    let (baseline_size, _baseline_entry, baseline_realized) =
        account_position_fields(&account_before)?;
    let deposit_client_id = ctx.client_id("smoke-perp-deposit");
    let deposit = transfer_request(
        &mut ctx.client,
        perp_user,
        &perp.target,
        "deposit",
        "2000",
        &deposit_client_id,
        true,
    )?;
    let deposit_body = require_json_object(&deposit, Some(202))?.clone();
    let deposit_value = Value::Object(deposit_body);
    let deposit_transfer_id = value_str(&deposit_value, "transfer_id")?.to_string();
    wait_transfer_complete(
        &mut ctx.client,
        perp_user,
        &deposit_transfer_id,
        Some(&perp.target),
        transfer_timeout,
        poll_interval,
    )?;
    let perp_spot_after_deposit =
        crate::flows::get_assets(&mut ctx.client, &spot.target, perp_user)?;
    let expected_spot_after_deposit = adjust_free(&perp_spot_before, "USDT", Decimal::from(-2000));
    let deposit_diffs = balance_differences(&expected_spot_after_deposit, &perp_spot_after_deposit);
    ensure(
        deposit_diffs.is_empty(),
        format!("spot USDT did not decrease by deposit: {deposit_diffs:?}"),
    )?;
    let account_deposit_response = ctx.client.get(
        "/api/v1/perp/account",
        &[
            ("target", perp.target.clone()),
            ("user_id", perp_user.to_string()),
        ],
    )?;
    let account_deposit =
        Value::Object(require_json_object(&account_deposit_response, Some(200))?.clone());
    let (available_deposit, held_deposit) = account_available_held(&account_deposit)?;
    ensure(
        available_deposit == available_before + Decimal::from(2000)
            && held_deposit == held_before,
        format!("perp account did not receive deposit: before={available_before}/{held_before} after={available_deposit}/{held_deposit}"),
    )?;
    let income_response = ctx.client.get(
        "/fapi/v1/income",
        &[
            ("symbol", perp.symbol.clone()),
            ("userId", perp_user.to_string()),
            ("limit", "500".into()),
        ],
    )?;
    let income_rows = require_json_array(&income_response, Some(200))?;
    let transfer_income = income_rows
        .iter()
        .find(|row| {
            row.get("transactionId").and_then(Value::as_str)
                == Some(deposit_transfer_id.as_str())
        })
        .ok_or_else(|| crate::assertions::Failure::new("income missing deposit TRANSFER row"))?;
    ensure(
        transfer_income.get("incomeType").and_then(Value::as_str) == Some("TRANSFER")
            && parse_decimal_value(&transfer_income["income"], "income")? == Decimal::from(2000),
        "deposit income row mismatch",
    )?;

    // ------------------------------------------------------------ perp open long
    let expected_qty = parse_decimal_value(&json!("0.0001"), "expected qty")?;
    let expected_after_open = baseline_size + expected_qty;
    let open_client_id = ctx.client_id("smoke-perp-open");
    let open_place = place_native(
        &mut ctx.client,
        &json!({
            "target": perp.target,
            "user_id": perp_user,
            "side": "Buy",
            "type": "Market",
            "tif": "IOC",
            "volume": "0.0001",
            "volume_unit": "base",
            "leverage": perp.default_test_leverage,
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": open_client_id,
            "wait_ms": 0,
        }),
    )?;
    let open_place_body = require_json_object(&open_place, Some(202))?.clone();
    let open_place_value = Value::Object(open_place_body);
    let open_intent = value_str(&open_place_value, "intent_id")?.to_string();
    let open_status_url = value_str(&open_place_value, "status_url")?.to_string();
    let open_filled = poll_until_state(
        &mut ctx.client,
        &open_status_url,
        &["filled"],
        order_timeout,
        poll_interval,
        "smoke perp open fill",
    )?;
    let open_sequence = open_filled["engine_sequence"]
        .as_u64()
        .ok_or_else(|| crate::assertions::Failure::new("perp open fill missing sequence"))?;
    let open_fapi_order = ctx.client.get(
        "/fapi/v1/order",
        &[
            ("symbol", perp.symbol.clone()),
            ("orderId", open_sequence.to_string()),
            ("userId", perp_user.to_string()),
        ],
    )?;
    let open_fapi_order_body = require_json_object(&open_fapi_order, Some(200))?.clone();
    ensure(
        open_fapi_order_body.get("status").and_then(Value::as_str) == Some("FILLED")
            && open_fapi_order_body.get("side").and_then(Value::as_str) == Some("BUY")
            && open_fapi_order_body.get("type").and_then(Value::as_str) == Some("MARKET")
            && open_fapi_order_body.get("clientOrderId").and_then(Value::as_str)
                == Some(open_client_id.as_str()),
        "perp open order cross-route mismatch",
    )?;
    let perp_trades_response = ctx.client.get(
        "/fapi/v1/userTrades",
        &[
            ("symbol", perp.symbol.clone()),
            ("userId", perp_user.to_string()),
            ("limit", "500".into()),
        ],
    )?;
    let perp_trade_rows = require_json_array(&perp_trades_response, Some(200))?;
    let open_trades = fills_for_order(perp_trade_rows, open_sequence);
    ensure(
        open_trades.len() == 1,
        format!("expected one perp fill, got {}", open_trades.len()),
    )?;
    let open_trade = &open_trades[0];
    trade_fee_zero(&open_trades)?;
    let open_price = parse_decimal_value(&open_trade["price"], "open price")?;
    let open_qty = parse_decimal_value(&open_trade["qty"], "open qty")?;
    ensure(
        open_qty == expected_qty
            && open_trade.get("side").and_then(Value::as_str) == Some("BUY")
            && open_trade.get("buyer").and_then(Value::as_bool) == Some(true),
        "perp open trade row mismatch",
    )?;
    let account_open_response = poll_until(
        "perp account open position",
        order_timeout,
        poll_interval,
        || {
            let response = ctx.client.get(
                "/api/v1/perp/account",
                &[
                    ("target", perp.target.clone()),
                    ("user_id", perp_user.to_string()),
                ],
            )?;
            if response.status != 200 {
                return Ok(None);
            }
            let (size, _, _) = account_position_fields(&response.body)?;
            if size == expected_after_open {
                Ok(Some(response))
            } else {
                Ok(None)
            }
        },
    )?;
    let account_open = require_json_object(&account_open_response, Some(200))?.clone();
    let account_open_value = Value::Object(account_open);
    let (available_open, held_open) = account_available_held(&account_open_value)?;
    let (size_open, entry_after_open, _) = account_position_fields(&account_open_value)?;
    ensure(
        size_open == expected_after_open,
        format!("open position size {size_open} != {expected_after_open}"),
    )?;
    ensure(entry_after_open > Decimal::ZERO, "open entry price must be positive")?;
    ensure(
        available_open + held_open == available_deposit + held_deposit,
        "perp account total collateral changed on fee-free open",
    )?;
    let open_position = account_open_value["positions"]
        .as_array()
        .and_then(|rows| rows.first())
        .and_then(|row| row.get("position"))
        .ok_or_else(|| crate::assertions::Failure::new("perp account missing open position"))?;
    ensure(
        parse_decimal_value(&open_position["size"], "position size")? == expected_after_open
            && parse_decimal_value(&open_position["entry_price"], "entry_price")?
                == entry_after_open,
        "open position accounting mismatch",
    )?;
    let native_position_response = poll_until(
        "native perp position matches open size",
        order_timeout,
        poll_interval,
        || {
            let response = ctx.client.get(
                "/api/v1/perp/positions",
                &[
                    ("target", perp.target.clone()),
                    ("user_id", perp_user.to_string()),
                ],
            )?;
            if response.status != 200 {
                return Ok(None);
            }
            let matches = response
                .body
                .as_array()
                .is_some_and(|rows| {
                    rows.iter().any(|row| {
                        row.get("position")
                            .and_then(|position| position.get("size"))
                            .and_then(|size| parse_decimal_value(size, "size").ok())
                            == Some(expected_after_open)
                    })
                });
            if matches {
                Ok(Some(response))
            } else {
                Ok(None)
            }
        },
    )?;
    let native_position_rows =
        require_json_array(&native_position_response, Some(200))?;
    let native_position_row = native_position_rows
        .iter()
        .find(|row| {
            row.get("position")
                .and_then(|position| position.get("size"))
                .and_then(|size| parse_decimal_value(size, "size").ok())
                == Some(expected_after_open)
        })
        .ok_or_else(|| crate::assertions::Failure::new("native open position row missing"))?;
    let native_position_object = native_position_row
        .get("position")
        .and_then(Value::as_object)
        .ok_or_else(|| crate::assertions::Failure::new("native position object missing"))?;
    ensure(
        parse_decimal_value(&Value::Object(native_position_object.clone())["entry_price"], "entry_price")?
            == entry_after_open
            && native_position_object
                == open_position.as_object().ok_or_else(|| {
                    crate::assertions::Failure::new("account open position not object")
                })?,
        "native position disagrees with account open position",
    )?;
    let risk_open_response = poll_until(
        "positionRisk matches open size",
        order_timeout,
        poll_interval,
        || {
            let response = ctx.client.get(
                "/fapi/v1/positionRisk",
                &[("symbol", perp.symbol.clone()), ("userId", perp_user.to_string())],
            )?;
            if response.status != 200 {
                return Ok(None);
            }
            let matches = response.body.as_array().is_some_and(|rows| {
                rows.iter().any(|row| {
                    row.get("positionAmt")
                        .and_then(|value| parse_decimal_value(value, "positionAmt").ok())
                        == Some(expected_after_open)
                })
            });
            if matches {
                Ok(Some(response))
            } else {
                Ok(None)
            }
        },
    )?;
    let risk_open_rows = require_json_array(&risk_open_response, Some(200))?;
    let risk_open = risk_open_rows
        .iter()
        .find(|row| {
            row.get("positionAmt")
                .and_then(|value| parse_decimal_value(value, "positionAmt").ok())
                == Some(expected_after_open)
        })
        .ok_or_else(|| crate::assertions::Failure::new("positionRisk open row missing"))?;
    ensure(
        parse_decimal_value(&risk_open["positionAmt"], "positionAmt")? == expected_after_open
            && parse_decimal_value(&risk_open["entryPrice"], "entryPrice")? == entry_after_open
            && risk_open.get("symbol").and_then(Value::as_str) == Some(perp.symbol.as_str()),
        "positionRisk disagrees with open position",
    )?;
    let open_native_view = ctx.client.get(
        &format!("/api/v1/orders/{open_intent}"),
        &[("target", perp.target.clone())],
    )?;
    let open_native_body = require_json_object(&open_native_view, Some(200))?.clone();
    ensure(
        open_native_body.get("state").and_then(Value::as_str) == Some("filled")
            && open_native_body.get("status").and_then(Value::as_str) == Some("FILLED"),
        "native perp intent not filled",
    )?;

    // ------------------------------------------------------------ perp reduce-only close
    let close_client_id = ctx.client_id("smoke-perp-close");
    let close_place = place_native(
        &mut ctx.client,
        &json!({
            "target": perp.target,
            "user_id": perp_user,
            "side": "Sell",
            "type": "Market",
            "tif": "IOC",
            "volume": "0.0001",
            "volume_unit": "base",
            "leverage": perp.default_test_leverage,
            "reduce_only": true,
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": close_client_id,
            "wait_ms": 0,
        }),
    )?;
    let close_place_body = require_json_object(&close_place, Some(202))?.clone();
    let close_place_value = Value::Object(close_place_body);
    let close_status_url = value_str(&close_place_value, "status_url")?.to_string();
    let close_filled = poll_until_state(
        &mut ctx.client,
        &close_status_url,
        &["filled"],
        order_timeout,
        poll_interval,
        "smoke perp close fill",
    )?;
    let close_sequence = close_filled["engine_sequence"]
        .as_u64()
        .ok_or_else(|| crate::assertions::Failure::new("perp close fill missing sequence"))?;
    let trades_after_close_response = ctx.client.get(
        "/fapi/v1/userTrades",
        &[
            ("symbol", perp.symbol.clone()),
            ("userId", perp_user.to_string()),
            ("limit", "500".into()),
        ],
    )?;
    let trade_rows_after_close = require_json_array(&trades_after_close_response, Some(200))?;
    let close_trades = fills_for_order(trade_rows_after_close, close_sequence);
    ensure(
        close_trades.len() == 1,
        format!("expected one close fill, got {}", close_trades.len()),
    )?;
    let close_trade = &close_trades[0];
    trade_fee_zero(&close_trades)?;
    let close_price = parse_decimal_value(&close_trade["price"], "close price")?;
    let trade_pnl = parse_decimal_value(&close_trade["realizedPnl"], "realizedPnl")?;
    ensure(
        close_trade.get("side").and_then(Value::as_str) == Some("SELL")
            && close_trade.get("buyer").and_then(Value::as_bool) == Some(false),
        "perp close trade row mismatch",
    )?;
    let ledger_pnl = ((close_price - entry_after_open) * expected_qty).trunc_with_scale(18);
    let projected_pnl = ((close_price - open_price) * expected_qty).trunc_with_scale(18);
    // The fill-history projection replays the retained trade window from a
    // flat position. On a long-lived fixed-user lab that window can be missing
    // older fills, so its net position before this close may not equal the
    // account's actual position. Check that precondition rather than assuming
    // a zero account position means the retained window starts flat.
    let mut window_net_before_close = Decimal::ZERO;
    for row in trade_rows_after_close {
        if row.get("orderId").and_then(Value::as_u64) == Some(close_sequence) {
            continue;
        }
        let qty = parse_decimal_value(&row["qty"], "window qty")?;
        let side = row.get("side").and_then(Value::as_str).unwrap_or("");
        if side == "BUY" {
            window_net_before_close += qty;
        } else if side == "SELL" {
            window_net_before_close -= qty;
        }
    }
    let window_faithful = window_net_before_close == expected_after_open;
    let projection_gap_pinned = ctx
        .manifest
        .known_gaps
        .iter()
        .any(|gap| gap.id == "fapi-pnl-projection-assumes-flat-start");
    if window_faithful && baseline_size.is_zero() {
        ensure(
            trade_pnl == ledger_pnl,
            format!(
                "close trade realizedPnl mismatch: expected {} got {}",
                decimal_text(ledger_pnl),
                decimal_text(trade_pnl)
            ),
        )?;
    } else if window_faithful {
        ensure(
            trade_pnl == projected_pnl,
            format!(
                "fill-history realizedPnl projection changed: expected {} got {}",
                decimal_text(projected_pnl),
                decimal_text(trade_pnl)
            ),
        )?;
        ensure(
            projection_gap_pinned,
            "manifest must record fapi-pnl-projection-assumes-flat-start gap",
        )?;
    } else {
        ensure(
            projection_gap_pinned,
            "manifest must record fapi-pnl-projection-assumes-flat-start gap",
        )?;
    }
    let account_closed_response = poll_until(
        "perp account returns to baseline size after close",
        order_timeout,
        poll_interval,
        || {
            let response = ctx.client.get(
                "/api/v1/perp/account",
                &[
                    ("target", perp.target.clone()),
                    ("user_id", perp_user.to_string()),
                ],
            )?;
            if response.status != 200 {
                return Ok(None);
            }
            let (size, _, _) = account_position_fields(&response.body)?;
            if size == baseline_size {
                Ok(Some(response))
            } else {
                Ok(None)
            }
        },
    )?;
    let account_closed = require_json_object(&account_closed_response, Some(200))?.clone();
    let account_closed_value = Value::Object(account_closed);
    let (available_closed, held_closed) = account_available_held(&account_closed_value)?;
    let (size_closed, _entry_closed, realized_closed) =
        account_position_fields(&account_closed_value)?;
    ensure(size_closed == baseline_size, "position size did not return to baseline")?;
    ensure(
        realized_closed == baseline_realized + ledger_pnl,
        format!(
            "position realized_pnl mismatch: expected {}, got {}",
            decimal_text(baseline_realized + ledger_pnl),
            decimal_text(realized_closed)
        ),
    )?;
    ensure(
        available_closed + held_closed == available_open + held_open + ledger_pnl,
        "perp account total collateral did not move by ledger realized PnL",
    )?;
    let native_after_close = poll_until(
        "native perp position matches baseline size after close",
        order_timeout,
        poll_interval,
        || {
            let response = ctx.client.get(
                "/api/v1/perp/positions",
                &[
                    ("target", perp.target.clone()),
                    ("user_id", perp_user.to_string()),
                ],
            )?;
            if response.status != 200 {
                return Ok(None);
            }
            let matches = if baseline_size.is_zero() {
                response.body.as_array().is_some_and(|rows| {
                    rows.is_empty()
                        || rows.iter().all(|row| {
                            row.get("position")
                                .and_then(|position| position.get("size"))
                                .and_then(|size| parse_decimal_value(size, "size").ok())
                                .is_some_and(|size| size.is_zero())
                        })
                })
            } else {
                response.body.as_array().is_some_and(|rows| {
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
    let native_after_close_rows = require_json_array(&native_after_close, Some(200))?;
    if baseline_size.is_zero()
        && let Some(row) = native_after_close_rows.first()
    {
            let position = row
                .get("position")
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    crate::assertions::Failure::new("closed native position object missing")
                })?;
            ensure(
                parse_decimal_value(&Value::Object(position.clone())["size"], "closed size")?
                    .is_zero(),
                "native position not flat after close",
            )?;
    }
    let risk_closed = if baseline_size.is_zero() {
        poll_until(
            "positionRisk empty after close",
            order_timeout,
            poll_interval,
            || {
                let response = ctx.client.get(
                    "/fapi/v1/positionRisk",
                    &[("symbol", perp.symbol.clone()), ("userId", perp_user.to_string())],
                )?;
                if response.status == 200
                    && response.body.as_array().is_some_and(|rows| rows.is_empty())
                {
                    Ok(Some(response))
                } else {
                    Ok(None)
                }
            },
        )?
    } else {
        poll_until(
            "positionRisk matches baseline after close",
            order_timeout,
            poll_interval,
            || {
                let response = ctx.client.get(
                    "/fapi/v1/positionRisk",
                    &[("symbol", perp.symbol.clone()), ("userId", perp_user.to_string())],
                )?;
                if response.status == 200
                    && response.body.as_array().is_some_and(|rows| {
                        rows.iter().any(|row| {
                            row.get("positionAmt")
                                .and_then(|value| parse_decimal_value(value, "positionAmt").ok())
                                == Some(baseline_size)
                        })
                    })
                {
                    Ok(Some(response))
                } else {
                    Ok(None)
                }
            },
        )?
    };
    let risk_closed_rows = require_json_array(&risk_closed, Some(200))?;
    if baseline_size.is_zero() {
        ensure(
            risk_closed_rows.is_empty(),
            "positionRisk must be empty after flat close",
        )?;
    } else {
        let risk = risk_closed_rows.first().ok_or_else(|| {
            crate::assertions::Failure::new("baseline positionRisk row missing")
        })?;
        let account_closed_position = account_closed_value["positions"]
            .as_array()
            .and_then(|rows| rows.first())
            .and_then(|row| row.get("position"))
            .ok_or_else(|| {
                crate::assertions::Failure::new("baseline account position missing")
            })?;
        ensure(
            parse_decimal_value(&risk["entryPrice"], "entryPrice")?
                == parse_decimal_value(&account_closed_position["entry_price"], "entry_price")?,
            "positionRisk entry disagrees with baseline account position",
        )?;
    }
    let income_after_close_response = ctx.client.get(
        "/fapi/v1/income",
        &[
            ("symbol", perp.symbol.clone()),
            ("userId", perp_user.to_string()),
            ("limit", "500".into()),
        ],
    )?;
    let income_after_close =
        require_json_array(&income_after_close_response, Some(200))?;
    let pnl_income = income_after_close.iter().find(|row| {
        row.get("incomeType").and_then(Value::as_str) == Some("REALIZED_PNL")
            && row.get("orderId").and_then(Value::as_u64) == Some(close_sequence)
    });
    if trade_pnl.is_zero() {
        ensure(
            pnl_income.is_none(),
            "zero close realizedPnl should not emit REALIZED_PNL income",
        )?;
        ensure(
            !window_faithful && projection_gap_pinned,
            "zero close trade realizedPnl without stale-window projection gap",
        )?;
    } else {
        let pnl_income = pnl_income
            .ok_or_else(|| crate::assertions::Failure::new("income missing REALIZED_PNL row"))?;
        ensure(
            parse_decimal_value(&pnl_income["income"], "income")? == trade_pnl,
            "income REALIZED_PNL disagrees with trade realizedPnl",
        )?;
    }
    let fapi_all_after = ctx.client.get(
        "/fapi/v1/allOrders",
        &[
            ("symbol", perp.symbol.clone()),
            ("userId", perp_user.to_string()),
            ("limit", "500".into()),
        ],
    )?;
    let fapi_all_rows = require_json_array(&fapi_all_after, Some(200))?;
    for order_id in [open_sequence, close_sequence] {
        let row = fapi_all_rows
            .iter()
            .find(|row| row.get("orderId").and_then(Value::as_u64) == Some(order_id))
            .ok_or_else(|| {
                crate::assertions::Failure::new(format!(
                    "fapi allOrders missing order {order_id}"
                ))
            })?;
        ensure(
            row.get("status").and_then(Value::as_str) == Some("FILLED"),
            "fapi order not FILLED in allOrders",
        )?;
    }
    let fapi_open_after = ctx.client.get(
        "/fapi/v1/openOrders",
        &[("symbol", perp.symbol.clone()), ("userId", perp_user.to_string())],
    )?;
    let fapi_open_after_rows = require_json_array(&fapi_open_after, Some(200))?;
    for order_id in [open_sequence, close_sequence] {
        ensure(
            !fapi_open_after_rows
                .iter()
                .any(|row| row.get("orderId").and_then(Value::as_u64) == Some(order_id)),
            "filled order remained in openOrders",
        )?;
    }

    // ------------------------------------------------------------ perp withdraw back to spot
    let withdraw_client_id = ctx.client_id("smoke-perp-withdraw");
    let withdraw = transfer_request(
        &mut ctx.client,
        perp_user,
        &perp.target,
        "withdraw",
        "100",
        &withdraw_client_id,
        true,
    )?;
    let withdraw_body = require_json_object(&withdraw, Some(202))?.clone();
    let withdraw_transfer_id =
        value_str(&Value::Object(withdraw_body), "transfer_id")?.to_string();
    wait_transfer_complete(
        &mut ctx.client,
        perp_user,
        &withdraw_transfer_id,
        Some(&perp.target),
        transfer_timeout,
        poll_interval,
    )?;
    let perp_spot_final = crate::flows::get_assets(&mut ctx.client, &spot.target, perp_user)?;
    let expected_spot_final = adjust_free(&perp_spot_after_deposit, "USDT", Decimal::from(100));
    let withdraw_diffs = balance_differences(&expected_spot_final, &perp_spot_final);
    ensure(
        withdraw_diffs.is_empty(),
        format!("withdraw did not credit spot USDT: {withdraw_diffs:?}"),
    )?;
    let account_final_response = ctx.client.get(
        "/api/v1/perp/account",
        &[
            ("target", perp.target.clone()),
            ("user_id", perp_user.to_string()),
        ],
    )?;
    let account_final = require_json_object(&account_final_response, Some(200))?.clone();
    let (available_final, held_final) = account_available_held(&Value::Object(account_final))?;
    ensure(
        available_final == available_closed - Decimal::from(100)
            && held_final == held_closed,
        "perp account available after withdraw mismatch",
    )?;
    let transfer_rows = wait_transfer_history(
        &mut ctx.client,
        perp_user,
        &[&deposit_transfer_id, &withdraw_transfer_id],
        transfer_timeout,
        poll_interval,
    )?;
    ensure(
        transfer_rows.len() >= 2
            && crate::flows::transfer_history_complete(
                &transfer_rows,
                &[&deposit_transfer_id, &withdraw_transfer_id],
            ),
        "wallet transfer history missing complete deposit/withdraw rows",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_helpers_parse_block_and_empty_positions() {
        let body = json!({
            "account": {"available": "10.5", "held": "1.25"},
            "positions": []
        });
        assert_eq!(
            account_available_held(&body).unwrap(),
            (
                Decimal::from_str_exact("10.5").unwrap(),
                Decimal::from_str_exact("1.25").unwrap()
            )
        );
        assert_eq!(
            account_position_fields(&body).unwrap(),
            (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO)
        );
        let with_position = json!({
            "account": {"available": "10", "held": "1"},
            "positions": [{"position": {"size": "0.001", "entry_price": "100", "realized_pnl": "-0.5"}}]
        });
        assert_eq!(
            account_position_fields(&with_position).unwrap(),
            (
                Decimal::from_str_exact("0.001").unwrap(),
                Decimal::from_str_exact("100").unwrap(),
                Decimal::from_str_exact("-0.5").unwrap()
            )
        );
        assert!(account_available_held(&json!({})).is_err());
        assert!(account_position_fields(&json!({})).is_err());
    }

    #[test]
    fn fee_zero_helper_accepts_zero_and_rejects_missing_or_positive() {
        let rows = vec![json!({"commission": "0"})];
        trade_fee_zero(&rows).unwrap();
        let positive = vec![json!({"commission": "0.01"})];
        assert!(trade_fee_zero(&positive).is_err());
        let nonzero_price = vec![json!({"commission": "0.000"})];
        trade_fee_zero(&nonzero_price).unwrap();
        assert!(trade_fee_zero(&[json!({})]).is_err());
    }
}
