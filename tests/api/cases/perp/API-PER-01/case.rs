// API-PER-01: Perpetual limit/market order lifecycle, TIFs and rejection matrix.

use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::assertions::{
    Failure, TestResult, ensure, expect_legacy_error, poll_until, require_json_object,
};
use crate::flows::{amend_native, value_decimal};
use crate::oracle::{
    amended_hold_amount, balance_differences, decimal_text, floor_multiple, parse_decimal_str,
    parse_decimal_value,
};
use crate::stack::TestContext;
use crate::trading::{
    cancel_compat_order, cleanup_open_orders_with_prefix, fetch_compat_order, fetch_depth,
    fetch_midpoint, fetch_open_orders, fetch_user_trades, filter_trade_rows_for_ids,
    freeze_asset_amount, freeze_preview, merge_fields, parse_perp_account, perp_limit_ticket,
    place_native_settle, wait_compat_order,
};

pub const CASE_ID: &str = "API-PER-01";
pub const CASE_NAME: &str = "Limit and market order lifecycle";
pub const SUITE: &str = "perp";
pub const DESCRIPTION: &str =
    "Perp maker rest/amend/cancel with exact holds, IOC partial fill plus reduce-only close, FOK unfillable, post-only, rejected quote/iceberg/stop fields and base-volume enforcement.";

fn best_ask_qty(depth: &Value, step: Decimal) -> TestResult<(Decimal, Decimal)> {
    best_level_qty(depth, "asks", step)
}

fn best_level_qty(depth: &Value, side: &str, step: Decimal) -> TestResult<(Decimal, Decimal)> {
    let row = depth
        .get(side)
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new(format!("perp depth missing best {side}")))?;
    let price = parse_decimal_value(
        row.first().ok_or_else(|| Failure::new("missing level price"))?,
        "level price",
    )?;
    let qty = parse_decimal_value(
        row.get(1).ok_or_else(|| Failure::new("missing level qty"))?,
        "level qty",
    )?;
    Ok((price, floor_multiple(qty, step)?))
}

fn perp_account(ctx: &mut TestContext, user: u64) -> TestResult<crate::trading::PerpAccountState> {
    let target = ctx.profile.symbols.perp.target.clone();
    let response = ctx.client.get(
        "/api/v1/perp/account",
        &[("target", target), ("user_id", user.to_string())],
    )?;
    let body = require_json_object(&response, Some(200))?.clone();
    parse_perp_account(&Value::Object(body))
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let user = ctx.user("perp_maker")?;
    let perp = ctx.profile.symbols.perp.clone();
    let tick = parse_decimal_str(&perp.price_tick, "perp tick")?;
    let step = parse_decimal_str(&perp.quantity_step, "perp step")?;
    let leverage = perp.default_test_leverage;
    let prefix = "-per01-";
    cleanup_open_orders_with_prefix(
        &mut ctx.client,
        "/fapi/v1/openOrders",
        "/fapi/v1/order",
        &perp.symbol,
        user,
        prefix,
        order_timeout,
        poll_interval,
    )?;

    let baseline = perp_account(ctx, user)?;
    let mid = fetch_midpoint(&mut ctx.client, "/fapi/v1/depth", &perp.symbol, tick)?;
    let mid_text = decimal_text(mid);

    // ------------------------------------------------------------ maker rest/amend/cancel
    let maker_id = ctx.client_id("per01-maker");
    let maker_ticket = perp_limit_ticket(
        &perp.target,
        user,
        "Buy",
        &mid_text,
        "0.0001",
        leverage,
        &maker_id,
    );
    let freeze = freeze_preview(&mut ctx.client, &maker_ticket)?;
    let (freeze_asset, freeze_amount) = freeze_asset_amount(&freeze)?;
    ensure(freeze_asset == perp.margin_asset, "perp freeze asset mismatch")?;
    let maker = place_native_settle(
        &mut ctx.client,
        &maker_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "perp maker open",
    )?;
    let maker_seq = maker.sequence()?;
    let open_view = fetch_compat_order(
        &mut ctx.client,
        "/fapi/v1/order",
        &perp.symbol,
        user,
        Some(maker_seq),
        None,
    )?;
    let open_body = require_json_object(&open_view, Some(200))?.clone();
    ensure(
        open_body.get("status").and_then(Value::as_str) == Some("NEW")
            && open_body.get("type").and_then(Value::as_str) == Some("LIMIT")
            && open_body.get("side").and_then(Value::as_str) == Some("BUY")
            && open_body.get("price").and_then(Value::as_str) == Some(mid_text.as_str())
            && open_body.get("origQty").and_then(Value::as_str) == Some("0.0001")
            && open_body.get("timeInForce").and_then(Value::as_str) == Some("GTC"),
        format!("perp maker view mismatch: {open_body:?}"),
    )?;
    let after_rest = perp_account(ctx, user)?;
    ensure(
        after_rest.available == baseline.available - freeze_amount
            && after_rest.held == baseline.held + freeze_amount,
        format!(
            "perp maker hold mismatch: before={}/{} after={}/{} freeze={freeze_amount}",
            baseline.available, baseline.held, after_rest.available, after_rest.held
        ),
    )?;

    let new_price = mid - tick * Decimal::from(2);
    let new_price_text = decimal_text(new_price);
    let amend = amend_native(
        &mut ctx.client,
        &perp.target,
        user,
        "Buy",
        &mid_text,
        maker_seq,
        Some(&new_price_text),
        Some("0.0002"),
        2_000,
    )?;
    let amend_body = require_json_object(&amend, Some(200))?.clone();
    ensure(
        amend_body.get("error").is_none_or(Value::is_null),
        format!("perp amend failed: {amend_body:?}"),
    )?;
    let amended = poll_until(
        "perp amend visible",
        order_timeout,
        poll_interval,
        || {
            let response = fetch_compat_order(
                &mut ctx.client,
                "/fapi/v1/order",
                &perp.symbol,
                user,
                None,
                Some(&maker_id),
            )?;
            if response.status != 200 || !response.is_json() {
                return Ok(None);
            }
            if response.body.get("price").and_then(Value::as_str)
                == Some(new_price_text.as_str())
                && response.body.get("origQty").and_then(Value::as_str) == Some("0.0002")
            {
                Ok(Some(response.body.clone()))
            } else {
                Ok(None)
            }
        },
    )?;
    let amended_seq = amended["orderId"]
        .as_u64()
        .ok_or_else(|| Failure::new("amended perp order missing orderId"))?;
    let old_notional = (mid * Decimal::from_str_exact("0.0001").unwrap()).trunc_with_scale(18);
    let new_notional =
        (new_price * Decimal::from_str_exact("0.0002").unwrap()).trunc_with_scale(18);
    let old_required = (old_notional / Decimal::from(leverage)).trunc_with_scale(18);
    let new_required = (new_notional / Decimal::from(leverage)).trunc_with_scale(18);
    let expected_hold = amended_hold_amount(freeze_amount, old_required, new_required);
    let after_amend = perp_account(ctx, user)?;
    ensure(
        after_amend.available == baseline.available - expected_hold
            && after_amend.held == baseline.held + expected_hold,
        format!(
            "perp amend hold mismatch: expected hold {} got available={} held={}",
            decimal_text(expected_hold),
            decimal_text(after_amend.available),
            decimal_text(after_amend.held)
        ),
    )?;
    let bad_amend = amend_native(
        &mut ctx.client,
        &perp.target,
        user,
        "Buy",
        &new_price_text,
        amended_seq,
        Some("1.234567"),
        None,
        2_000,
    )?;
    expect_legacy_error(&bad_amend, 400, -1100, "bad_request", Some("tick"))?;
    let after_bad = perp_account(ctx, user)?;
    ensure(
        after_bad == after_amend,
        "failed perp amend changed account terms",
    )?;
    let _ = cancel_compat_order(
        &mut ctx.client,
        "/fapi/v1/order",
        &perp.symbol,
        user,
        None,
        Some(&maker_id),
        order_timeout,
        poll_interval,
        "perp maker cancel",
    )?;
    let after_cancel = perp_account(ctx, user)?;
    ensure(
        after_cancel.available == baseline.available
            && after_cancel.held == baseline.held
            && after_cancel.size == baseline.size,
        format!(
            "perp maker cancel did not restore account: {after_cancel:?} baseline={baseline:?}"
        ),
    )?;

    // ------------------------------------------------------------ post-only and IOC/FOK
    let po_id = ctx.client_id("per01-post-only");
    let po_ticket = merge_fields(
        &perp_limit_ticket(
            &perp.target,
            user,
            "Buy",
            &mid_text,
            "0.0001",
            leverage,
            &po_id,
        ),
        &[("post_only", json!(true))],
    );
    let po = place_native_settle(
        &mut ctx.client,
        &po_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "perp post-only rest",
    )?;
    let _ = cancel_compat_order(
        &mut ctx.client,
        "/fapi/v1/order",
        &perp.symbol,
        user,
        Some(po.sequence()?),
        None,
        order_timeout,
        poll_interval,
        "perp post-only cancel",
    )?;
    let po_before = perp_account(ctx, user)?;
    let depth_for_cross = fetch_depth(&mut ctx.client, "/fapi/v1/depth", &perp.symbol, 5)?;
    let cross_ask = depth_for_cross["asks"][0][0]
        .as_str()
        .ok_or_else(|| Failure::new("perp depth missing ask for post-only crossing"))?;
    let cross_price = parse_decimal_str(cross_ask, "cross ask")? + tick * Decimal::from(100);
    let cross_price_text = decimal_text(cross_price);
    let po_cross_id = ctx.client_id("per01-post-only-cross");
    let po_cross = merge_fields(
        &perp_limit_ticket(
            &perp.target,
            user,
            "Buy",
            &cross_price_text,
            "0.0001",
            leverage,
            &po_cross_id,
        ),
        &[("post_only", json!(true))],
    );
    let rejected_po = place_native_settle(
        &mut ctx.client,
        &po_cross,
        &["rejected"],
        order_timeout,
        poll_interval,
        "perp post-only crossing rejected",
    )?;
    ensure(
        rejected_po.sequence().is_err() && rejected_po.status() == Some("REJECTED"),
        format!("perp post-only crossing mismatch: {:?}", rejected_po.final_view),
    )?;
    ensure(
        perp_account(ctx, user)? == po_before,
        "rejected perp post-only changed account",
    )?;

    // IOC partial fill on the side that increases the current position, then reduce-only close.
    let depth = fetch_depth(&mut ctx.client, "/fapi/v1/depth", &perp.symbol, 5)?;
    let increase_long = baseline.size >= Decimal::ZERO;
    let (open_side, open_level, close_side) = if increase_long {
        ("Buy", "asks", "Sell")
    } else {
        ("Sell", "bids", "Buy")
    };
    let (best_price, top_qty) = best_level_qty(&depth, open_level, step)?;
    ensure(
        top_qty >= step && top_qty <= Decimal::from_str_exact("0.005").unwrap(),
        format!("unexpected perp top level qty {top_qty}"),
    )?;
    let ioc_qty = top_qty + step;
    let ioc_id = ctx.client_id("per01-ioc-partial");
    let ioc_ticket = merge_fields(
        &perp_limit_ticket(
            &perp.target,
            user,
            open_side,
            &decimal_text(best_price),
            &decimal_text(ioc_qty),
            leverage,
            &ioc_id,
        ),
        &[("tif", json!("IOC"))],
    );
    let ioc = place_native_settle(
        &mut ctx.client,
        &ioc_ticket,
        &["cancelled"],
        order_timeout,
        poll_interval,
        "perp IOC partial cancel remainder",
    )?;
    let ioc_seq = ioc.sequence()?;
    let ioc_view = wait_compat_order(
        &mut ctx.client,
        "/fapi/v1/order",
        &perp.symbol,
        user,
        Some(ioc_seq),
        None,
        &["CANCELED"],
        order_timeout,
        poll_interval,
        "perp IOC partial terminal",
    )?;
    ensure(
        value_decimal(&ioc_view, "executedQty")? == top_qty
            && value_decimal(&ioc_view, "origQty")? == ioc_qty,
        format!("perp IOC partial view mismatch: {ioc_view}"),
    )?;
    let trades = fetch_user_trades(
        &mut ctx.client,
        "/fapi/v1/userTrades",
        &perp.symbol,
        user,
        1000,
    )?;
    let fills = filter_trade_rows_for_ids(&trades, &[ioc_seq]);
    let filled_qty = crate::trading::trade_total(&fills, "qty")?;
    ensure(
        filled_qty == top_qty,
        format!("perp IOC partial trade qty mismatch: {filled_qty} vs {top_qty}"),
    )?;
    let after_fill = perp_account(ctx, user)?;
    ensure(
        after_fill.size == baseline.size + top_qty,
        format!(
            "perp IOC partial size mismatch: baseline={} after={} filled={}",
            baseline.size, after_fill.size, top_qty
        ),
    )?;
    let close_id = ctx.client_id("per01-reduce-close");
    let close_ticket = json!({
        "target": perp.target,
        "user_id": user,
        "side": close_side,
        "type": "Market",
        "tif": "IOC",
        "volume": decimal_text(top_qty),
        "volume_unit": "base",
        "leverage": leverage,
        "reduce_only": true,
        "maker_fee_rate": "0",
        "taker_fee_rate": "0",
        "client_order_id": close_id,
        "wait_ms": 0,
    });
    let close = place_native_settle(
        &mut ctx.client,
        &close_ticket,
        &["filled"],
        order_timeout,
        poll_interval,
        "perp reduce-only close",
    )?;
    let close_seq = close.sequence()?;
    let close_trades = fetch_user_trades(
        &mut ctx.client,
        "/fapi/v1/userTrades",
        &perp.symbol,
        user,
        1000,
    )?;
    let close_fills = filter_trade_rows_for_ids(&close_trades, &[close_seq]);
    ensure(
        !close_fills.is_empty(),
        "reduce-only close produced no fills",
    )?;
    let after_close = perp_account(ctx, user)?;
    ensure(
        after_close.size == baseline.size,
        format!(
            "reduce-only close did not return to baseline size: {} vs {}",
            after_close.size, baseline.size
        ),
    )?;

    // FOK unfillable at top ask rejects and leaves no order/hold.
    let fok_before = perp_account(ctx, user)?;
    let fok_id = ctx.client_id("per01-fok");
    let depth = fetch_depth(&mut ctx.client, "/fapi/v1/depth", &perp.symbol, 5)?;
    let (best_ask, top_qty) = best_ask_qty(&depth, step)?;
    let fok_ticket = merge_fields(
        &perp_limit_ticket(
            &perp.target,
            user,
            "Buy",
            &decimal_text(best_ask),
            &decimal_text(top_qty + step),
            leverage,
            &fok_id,
        ),
        &[("tif", json!("FOK"))],
    );
    let fok = place_native_settle(
        &mut ctx.client,
        &fok_ticket,
        &["rejected"],
        order_timeout,
        poll_interval,
        "perp FOK unfillable",
    )?;
    ensure(
        fok.sequence().is_err() && fok.status() == Some("REJECTED"),
        format!("perp FOK unfillable mismatch: {:?}", fok.final_view),
    )?;
    ensure(
        perp_account(ctx, user)? == fok_before,
        "perp FOK rejection changed account",
    )?;

    // Unsupported delta fields rejected before reservation.
    let field_before = perp_account(ctx, user)?;
    for (label, overrides, needle) in [
        (
            "quote-volume",
            vec![("volume_unit", json!("quote"))],
            Some("base volume"),
        ),
        (
            "iceberg",
            vec![("display_volume", json!("0.0001"))],
            Some("iceberg"),
        ),
        (
            "stop-price",
            vec![("stop_price", json!("1"))],
            Some("stop"),
        ),
    ] {
        let ticket = merge_fields(
            &perp_limit_ticket(
                &perp.target,
                user,
                "Buy",
                &mid_text,
                "0.0001",
                leverage,
                &ctx.client_id(&format!("per01-bad-{label}")),
            ),
            &overrides,
        );
        let response = crate::flows::place_native(&mut ctx.client, &ticket)?;
        expect_legacy_error(&response, 400, -1100, "bad_request", needle)?;
    }
    ensure(
        perp_account(ctx, user)? == field_before,
        "unsupported perp fields changed account",
    )?;
    let open = fetch_open_orders(&mut ctx.client, "/fapi/v1/openOrders", &perp.symbol, user)?;
    ensure(
        open.iter().all(|row| {
            !row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_some_and(|cid| cid.contains(prefix))
        }),
        "PER-01 left open orders",
    )?;
    let _ = balance_differences;
    let _ = parse_decimal_str;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(text: &str) -> Decimal {
        Decimal::from_str_exact(text).unwrap()
    }

    #[test]
    fn best_ask_qty_floors_to_step() {
        let depth = json!({"asks": [["100.5", "0.0019"]]});
        let (price, qty) = best_ask_qty(&depth, dec("0.0001")).unwrap();
        assert_eq!(price, dec("100.5"));
        assert_eq!(qty, dec("0.0019"));
        assert!(best_ask_qty(&json!({"asks": []}), dec("0.0001")).is_err());
    }
}
