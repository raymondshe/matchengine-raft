// API-SPT-04: Spot post-only and LIMIT_MAKER rest/cross/amend rejection.

use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::assertions::{
    Failure, TestResult, ensure, expect_shared_error, require_json_object,
};
use crate::flows::{amend_native, get_assets, place_native};
use crate::oracle::{balance_differences, decimal_text, parse_decimal_str};
use crate::stack::TestContext;
use crate::trading::{
    cancel_compat_order, cleanup_open_orders_with_prefix, fetch_book, fetch_compat_order,
    fetch_depth, fetch_open_orders, find_book_order_entry, merge_fields, place_native_settle,
    spot_limit_ticket, wait_compat_order,
};

pub const CASE_ID: &str = "API-SPT-04";
pub const CASE_NAME: &str = "Post-only and LIMIT_MAKER";
pub const SUITE: &str = "spot";
pub const DESCRIPTION: &str =
    "Non-crossing post-only/LIMIT_MAKER rest, crossing attempts reject without fill or hold, crossing amend is rejected preserving terms, and cancel releases the hold.";

fn best_ask(depth: &Value) -> TestResult<Decimal> {
    let value = depth
        .get("asks")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get(0))
        .ok_or_else(|| Failure::new("depth missing best ask"))?;
    value_decimal(value, "best ask")
}

fn value_decimal(value: &Value, label: &str) -> TestResult<Decimal> {
    crate::oracle::parse_decimal_value(value, label)
}

fn crossing_price(ask: Decimal, tick: Decimal) -> TestResult<Decimal> {
    let aligned = crate::oracle::floor_multiple(ask, tick)?;
    let distance = (aligned * Decimal::from_str_exact("0.01").unwrap())
        .max(tick * Decimal::from(100));
    let steps = (distance / tick).ceil();
    Ok(aligned + steps * tick)
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let user = ctx.user("spot_maker")?;
    let spot = ctx.profile.symbols.spot.clone();
    let tick = parse_decimal_str(&spot.price_tick, "spot tick")?;
    let prefix = "-spt04-";
    cleanup_open_orders_with_prefix(
        &mut ctx.client,
        "/api/v3/openOrders",
        "/api/v3/order",
        &spot.symbol,
        user,
        prefix,
        order_timeout,
        poll_interval,
    )?;

    // ------------------------------------------------------------ native post-only rest + book flag
    let baseline = get_assets(&mut ctx.client, &spot.target, user)?;
    let depth = fetch_depth(&mut ctx.client, "/api/v3/depth", &spot.symbol, 5)?;
    let bid = depth
        .get("bids")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get(0))
        .ok_or_else(|| Failure::new("spt04 depth missing best bid"))
        .and_then(|value| value_decimal(value, "spt04 best bid"))?;
    let resting_price = crate::oracle::floor_multiple(
        bid - Decimal::from_str_exact("0.05").unwrap(),
        tick,
    )?;
    ensure(
        resting_price > Decimal::ZERO,
        "spt04 resting price not positive",
    )?;
    let mid_text = decimal_text(resting_price);
    let ask = best_ask(&depth)?;
    let cross = crossing_price(ask, tick)?;
    let cross_text = decimal_text(cross);
    let rest_id = ctx.client_id("spt04-rest");
    let rest_ticket = merge_fields(
        &spot_limit_ticket(&spot.target, user, "Buy", &mid_text, "0.01", &rest_id),
        &[("post_only", json!(true))],
    );
    let placed = place_native_settle(
        &mut ctx.client,
        &rest_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "post-only rest",
    )?;
    let seq = placed.sequence()?;
    let entry = crate::assertions::poll_until(
        "post-only order visible in book",
        order_timeout,
        poll_interval,
        || {
            let book = fetch_book(&mut ctx.client, &spot.target, 500)?;
            Ok(find_book_order_entry(&book, seq).cloned())
        },
    )
    .map_err(|error| Failure::new(format!("post-only order missing from book: {error}")))?;
    ensure(
        entry["order"]["post_only"].as_bool() == Some(true)
            && entry["order"]["price"].as_str() == Some(mid_text.as_str()),
        format!("post-only book flag/price mismatch: {entry}"),
    )?;
    let view = fetch_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(seq),
        None,
    )?;
    let view_body = require_json_object(&view, Some(200))?.clone();
    ensure(
        view_body.get("status").and_then(Value::as_str) == Some("NEW")
            && view_body.get("type").and_then(Value::as_str) == Some("LIMIT_MAKER"),
        format!("post-only compat view mismatch: {view_body:?}"),
    )?;

    // Crossing amend is rejected and leaves the original terms/sequence intact.
    let amend = amend_native(
        &mut ctx.client,
        &spot.target,
        user,
        "Buy",
        &mid_text,
        seq,
        Some(&cross_text),
        None,
        2_000,
    )?;
    let amend_body = require_json_object(&amend, Some(200))?.clone();
    ensure(
        amend_body.get("error").and_then(Value::as_str) == Some("amend_rejected")
            && amend_body.get("state").and_then(Value::as_str) == Some("open")
            && amend_body.get("client_order_id").and_then(Value::as_str)
                == Some(rest_id.as_str()),
        format!("crossing amend response mismatch: {amend_body:?}"),
    )?;
    let after_failed_amend = fetch_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        None,
        Some(&rest_id),
    )?;
    let after_amend_body = require_json_object(&after_failed_amend, Some(200))?.clone();
    ensure(
        after_amend_body.get("orderId").and_then(Value::as_u64) == Some(seq)
            && after_amend_body.get("price").and_then(Value::as_str)
                == Some(mid_text.as_str())
            && after_amend_body.get("origQty").and_then(Value::as_str) == Some("0.01")
            && after_amend_body.get("status").and_then(Value::as_str) == Some("NEW"),
        format!("rejected crossing amend mutated order: {after_amend_body:?}"),
    )?;
    let _ = cancel_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        None,
        Some(&rest_id),
        order_timeout,
        poll_interval,
        "post-only cancel",
    )?;
    let after_cancel = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&baseline, &after_cancel);
    ensure(
        diffs.is_empty(),
        format!("post-only cancel did not release hold: {diffs:?}"),
    )?;

    // ------------------------------------------------------------ native crossing rejects
    let before_cross = get_assets(&mut ctx.client, &spot.target, user)?;
    let cross_id = ctx.client_id("spt04-native-cross");
    let cross_ticket = merge_fields(
        &spot_limit_ticket(&spot.target, user, "Buy", &cross_text, "0.01", &cross_id),
        &[("post_only", json!(true))],
    );
    let rejected = place_native_settle(
        &mut ctx.client,
        &cross_ticket,
        &["rejected"],
        order_timeout,
        poll_interval,
        "native post-only crossing rejected",
    )?;
    ensure(
        rejected.sequence().is_err() && rejected.status() == Some("REJECTED"),
        format!("native crossing rejection mismatch: {:?}", rejected.final_view),
    )?;
    let after_cross = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&before_cross, &after_cross);
    ensure(
        diffs.is_empty(),
        format!("native crossing rejection changed balances: {diffs:?}"),
    )?;
    let open = fetch_open_orders(&mut ctx.client, "/api/v3/openOrders", &spot.symbol, user)?;
    ensure(
        open.iter().all(|row| {
            row.get("clientOrderId").and_then(Value::as_str) != Some(cross_id.as_str())
        }),
        "native crossing rejection left an open order",
    )?;

    // ------------------------------------------------------------ v3 LIMIT_MAKER rest + crossing
    let v3_rest_id = ctx.client_id("spt04-v3-rest");
    let v3_rest = ctx.client.post_form(
        "/api/v3/order",
        &[
            ("symbol", spot.symbol.clone()),
            ("side", "BUY".into()),
            ("type", "LIMIT_MAKER".into()),
            ("quantity", "0.01".into()),
            ("price", mid_text.clone()),
            ("userId", user.to_string()),
            ("newClientOrderId", v3_rest_id.clone()),
            ("newOrderRespType", "RESULT".into()),
        ],
    )?;
    let v3_rest_body = require_json_object(&v3_rest, Some(200))?.clone();
    let v3_seq = v3_rest_body["orderId"]
        .as_u64()
        .ok_or_else(|| Failure::new("v3 LIMIT_MAKER missing orderId"))?;
    ensure(
        v3_rest_body.get("type").and_then(Value::as_str) == Some("LIMIT_MAKER")
            && v3_rest_body.get("timeInForce").and_then(Value::as_str) == Some("GTC")
            && v3_rest_body.get("status").and_then(Value::as_str) == Some("NEW"),
        format!("v3 LIMIT_MAKER rest mismatch: {v3_rest_body:?}"),
    )?;
    let _ = cancel_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(v3_seq),
        None,
        order_timeout,
        poll_interval,
        "v3 LIMIT_MAKER cancel",
    )?;
    let after_v3_cancel = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&baseline, &after_v3_cancel);
    ensure(
        diffs.is_empty(),
        format!("v3 LIMIT_MAKER cancel did not restore balances: {diffs:?}"),
    )?;

    let before_v3_cross = get_assets(&mut ctx.client, &spot.target, user)?;
    let v3_cross_id = ctx.client_id("spt04-v3-cross");
    let v3_cross = ctx.client.post_form(
        "/api/v3/order",
        &[
            ("symbol", spot.symbol.clone()),
            ("side", "BUY".into()),
            ("type", "LIMIT_MAKER".into()),
            ("quantity", "0.01".into()),
            ("price", cross_text.clone()),
            ("userId", user.to_string()),
            ("newClientOrderId", v3_cross_id.clone()),
            ("newOrderRespType", "RESULT".into()),
        ],
    )?;
    expect_shared_error(&v3_cross, 400, -2010, "rejected", None)?;
    let after_v3_cross = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&before_v3_cross, &after_v3_cross);
    ensure(
        diffs.is_empty(),
        format!("v3 LIMIT_MAKER crossing changed balances: {diffs:?}"),
    )?;
    let open = fetch_open_orders(&mut ctx.client, "/api/v3/openOrders", &spot.symbol, user)?;
    ensure(
        open.iter().all(|row| {
            row.get("clientOrderId").and_then(Value::as_str) != Some(v3_cross_id.as_str())
        }),
        "v3 LIMIT_MAKER crossing left an open order",
    )?;
    let all = crate::trading::fetch_array_value(
        &mut ctx.client,
        "/api/v3/allOrders",
        &[
            ("symbol", spot.symbol.clone()),
            ("userId", user.to_string()),
            ("limit", "100".to_string()),
        ],
    )?;
    ensure(
        all.iter().all(|row| {
            row.get("clientOrderId").and_then(Value::as_str) != Some(v3_cross_id.as_str())
                || row.get("status").and_then(Value::as_str) == Some("REJECTED")
        }),
        "v3 LIMIT_MAKER crossing left a non-rejected history row",
    )?;
    let _ = place_native;
    let _ = wait_compat_order;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(text: &str) -> Decimal {
        Decimal::from_str_exact(text).unwrap()
    }

    #[test]
    fn crossing_price_is_far_above_the_ask() {
        let ask = dec("1.31");
        let tick = dec("0.00001");
        let cross = crossing_price(ask, tick).unwrap();
        assert!(cross > ask + tick * Decimal::from(100));
        assert!(cross > ask);
        assert!((cross % tick).is_zero());
        assert!(crossing_price(ask, Decimal::ZERO).is_err());
    }

    #[test]
    fn best_ask_extracts_first_depth_level() {
        let depth = json!({"asks": [["1.3", "2"]], "bids": [["1.2", "1"]]});
        assert_eq!(best_ask(&depth).unwrap(), dec("1.3"));
        assert!(best_ask(&json!({"asks": []})).is_err());
    }
}
