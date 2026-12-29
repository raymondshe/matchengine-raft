// API-SPT-06: Spot iceberg orders: visible/hidden tranches, replenishment, priority, amend, cancel and validation.

use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::assertions::{
    Failure, TestResult, ensure, poll_until, require_json_object,
};
use crate::flows::{get_assets, value_decimal};
use crate::oracle::{
    apply_spot_trade_rows, balance_differences, decimal_text, parse_decimal_str,
};
use crate::stack::TestContext;
use crate::trading::{
    cancel_compat_order, cleanup_open_orders_with_prefix, fetch_book, fetch_compat_order,
    fetch_depth, fetch_open_orders, fetch_user_trades, filter_trade_rows_for_ids,
    find_book_order_entry, merge_fields, place_native_settle, spot_limit_ticket,
    wait_compat_order,
};

pub const CASE_ID: &str = "API-SPT-06";
pub const CASE_NAME: &str = "Iceberg";
pub const SUITE: &str = "spot";
pub const DESCRIPTION: &str =
    "Iceberg visible versus hidden tranche, replenishment and preserved queue priority, v3 icebergQty, amend/cancel holds, and display_volume validation.";

fn book_index(book: &Value, sequence: u64, side: &str) -> Option<usize> {
    book.get(side).and_then(Value::as_array).and_then(|rows| {
        rows.iter().position(|row| {
            row.get("order")
                .and_then(|order| order.get("sequence"))
                .and_then(Value::as_u64)
                == Some(sequence)
        })
    })
}

fn ensure_book(
    book: &Value,
    sequence: u64,
    side: &str,
    volume: &str,
    hidden: &str,
) -> TestResult<()> {
    let entry = find_book_order_entry(book, sequence)
        .ok_or_else(|| Failure::new(format!("order {sequence} missing from book {side}")))?;
    ensure(
        entry["order"]["volume"].as_str() == Some(volume)
            && entry["order"]["hidden_volume"].as_str() == Some(hidden),
        format!(
            "book iceberg mismatch for {sequence}: expected visible={volume} hidden={hidden}, got {entry}"
        ),
    )?;
    Ok(())
}

fn start_balance(
    balances: &std::collections::BTreeMap<String, crate::oracle::Balance>,
    time: u64,
    base: &str,
    quote: &str,
) -> TestResult<()> {
    let _ = (balances, time, base, quote);
    Ok(())
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let user = ctx.user("spot_maker")?;
    let spot = ctx.profile.symbols.spot.clone();
    let tick = parse_decimal_str(&spot.price_tick, "spot tick")?;
    let prefix = "-spt06-";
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

    let depth = fetch_depth(&mut ctx.client, "/api/v3/depth", &spot.symbol, 5)?;
    let best_bid = depth
        .get("bids")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get(0))
        .ok_or_else(|| Failure::new("spt06 depth missing best bid"))
        .and_then(|value| crate::oracle::parse_decimal_value(value, "spt06 best bid"))?;
    let best_ask = depth
        .get("asks")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get(0))
        .ok_or_else(|| Failure::new("spt06 depth missing best ask"))
        .and_then(|value| crate::oracle::parse_decimal_value(value, "spt06 best ask"))?;
    let maker_price = crate::oracle::floor_multiple(
        ((best_bid + best_ask) / Decimal::from(2)).trunc_with_scale(18),
        tick,
    )?;
    ensure(
        maker_price > best_bid && maker_price < best_ask,
        format!("spt06 spread has no interior tick: bid={best_bid} ask={best_ask}"),
    )?;
    let mid_text = decimal_text(maker_price);

    // ------------------------------------------------------------ display_volume validation
    let baseline = get_assets(&mut ctx.client, &spot.target, user)?;
    for (label, display) in [("gt-volume", "0.02"), ("negative", "-0.01"), ("off-step", "0.011")] {
        let ticket = merge_fields(
            &spot_limit_ticket(
                &spot.target,
                user,
                "Buy",
                &mid_text,
                "0.01",
                &ctx.client_id(&format!("spt06-bad-{label}")),
            ),
            &[("display_volume", json!(display))],
        );
        let rejected = place_native_settle(
            &mut ctx.client,
            &ticket,
            &["rejected"],
            order_timeout,
            poll_interval,
            &format!("iceberg invalid {label} rejected"),
        )?;
        ensure(
            rejected.sequence().is_err() && rejected.status() == Some("REJECTED"),
            format!("iceberg invalid {label} shape mismatch: {:?}", rejected.final_view),
        )?;
    }
    let after_validation = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&baseline, &after_validation);
    ensure(
        diffs.is_empty(),
        format!("invalid iceberg display mutated balances: {diffs:?}"),
    )?;

    // ------------------------------------------------------------ two icebergs at one price
    let baseline = get_assets(&mut ctx.client, &spot.target, user)?;
    let a_id = ctx.client_id("spt06-a");
    let a_ticket = merge_fields(
        &spot_limit_ticket(&spot.target, user, "Buy", &mid_text, "0.05", &a_id),
        &[("display_volume", json!("0.02"))],
    );
    let a = place_native_settle(
        &mut ctx.client,
        &a_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "iceberg A open",
    )?;
    let seq_a = a.sequence()?;
    let b_id = ctx.client_id("spt06-b");
    let b_ticket = merge_fields(
        &spot_limit_ticket(&spot.target, user, "Buy", &mid_text, "0.03", &b_id),
        &[("display_volume", json!("0.01"))],
    );
    let b = place_native_settle(
        &mut ctx.client,
        &b_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "iceberg B open",
    )?;
    let seq_b = b.sequence()?;

    let book = poll_until(
        "iceberg A and B visible in book",
        order_timeout,
        poll_interval,
        || {
            let book = fetch_book(&mut ctx.client, &spot.target, 500)?;
            let both = find_book_order_entry(&book, seq_a).is_some()
                && find_book_order_entry(&book, seq_b).is_some();
            Ok(both.then_some(book))
        },
    )?;
    ensure_book(&book, seq_a, "bids", "0.02", "0.03")?;
    ensure_book(&book, seq_b, "bids", "0.01", "0.02")?;
    let idx_a = book_index(&book, seq_a, "bids")
        .ok_or_else(|| Failure::new("iceberg A missing from bids"))?;
    let idx_b = book_index(&book, seq_b, "bids")
        .ok_or_else(|| Failure::new("iceberg B missing from bids"))?;
    ensure(idx_a < idx_b, "iceberg A should keep FIFO priority over B")?;
    for (client_id, seq, orig, iceberg) in [
        (&a_id, seq_a, "0.05", "0.02"),
        (&b_id, seq_b, "0.03", "0.01"),
    ] {
        let response = fetch_compat_order(
            &mut ctx.client,
            "/api/v3/order",
            &spot.symbol,
            user,
            Some(seq),
            None,
        )?;
        let body = require_json_object(&response, Some(200))?.clone();
        ensure(
            body.get("clientOrderId").and_then(Value::as_str) == Some(client_id.as_str())
                && body.get("origQty").and_then(Value::as_str) == Some(orig)
                && body.get("icebergQty").and_then(Value::as_str) == Some(iceberg)
                && body.get("status").and_then(Value::as_str) == Some("NEW"),
            format!("iceberg compat view mismatch for {client_id}: {body:?}"),
        )?;
    }

    // First taker sell partially consumes A's visible tranche.
    let t1_id = ctx.client_id("spt06-take-1");
    let t1 = place_native_settle(
        &mut ctx.client,
        &merge_fields(
            &spot_limit_ticket(&spot.target, user, "Sell", &mid_text, "0.01", &t1_id),
            &[("tif", json!("IOC"))],
        ),
        &["filled"],
        order_timeout,
        poll_interval,
        "iceberg first taker",
    )?;
    let seq_t1 = t1.sequence()?;
    let a_partial = wait_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(seq_a),
        None,
        &["PARTIALLY_FILLED"],
        order_timeout,
        poll_interval,
        "iceberg A partial",
    )?;
    ensure(
        a_partial.get("executedQty").and_then(Value::as_str) == Some("0.01"),
        format!("iceberg A first partial mismatch: {a_partial}"),
    )?;
    let book = poll_until(
        "iceberg A first partial book",
        order_timeout,
        poll_interval,
        || {
            let book = fetch_book(&mut ctx.client, &spot.target, 500)?;
            let entry = find_book_order_entry(&book, seq_a);
            let ok = entry.is_some_and(|entry| {
                entry["order"]["volume"].as_str() == Some("0.01")
                    && entry["order"]["hidden_volume"].as_str() == Some("0.03")
            });
            if ok { Ok(Some(book)) } else { Ok(None) }
        },
    )?;
    ensure_book(&book, seq_b, "bids", "0.01", "0.02")?;

    // Second taker consumes the remaining visible tranche and triggers refill (priority kept).
    let t2_id = ctx.client_id("spt06-take-2");
    let t2 = place_native_settle(
        &mut ctx.client,
        &merge_fields(
            &spot_limit_ticket(&spot.target, user, "Sell", &mid_text, "0.01", &t2_id),
            &[("tif", json!("IOC"))],
        ),
        &["filled"],
        order_timeout,
        poll_interval,
        "iceberg second taker",
    )?;
    let seq_t2 = t2.sequence()?;
    let book = poll_until(
        "iceberg A replenishes",
        order_timeout,
        poll_interval,
        || {
            let book = fetch_book(&mut ctx.client, &spot.target, 500)?;
            let entry = find_book_order_entry(&book, seq_a);
            let ok = entry.is_some_and(|entry| {
                entry["order"]["volume"].as_str() == Some("0.02")
                    && entry["order"]["hidden_volume"].as_str() == Some("0.01")
            });
            if ok { Ok(Some(book)) } else { Ok(None) }
        },
    )?;
    ensure_book(&book, seq_b, "bids", "0.01", "0.02")?;
    let idx_a2 = book_index(&book, seq_a, "bids")
        .ok_or_else(|| Failure::new("iceberg A missing after refill"))?;
    let idx_b2 = book_index(&book, seq_b, "bids")
        .ok_or_else(|| Failure::new("iceberg B missing after refill"))?;
    ensure(idx_a2 < idx_b2, "iceberg refill must preserve queue priority")?;
    let a_after = fetch_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(seq_a),
        None,
    )?;
    let a_after_body = require_json_object(&a_after, Some(200))?.clone();
    ensure(
        a_after_body.get("orderId").and_then(Value::as_u64) == Some(seq_a)
            && a_after_body.get("executedQty").and_then(Value::as_str) == Some("0.02")
            && a_after_body.get("status").and_then(Value::as_str) == Some("PARTIALLY_FILLED"),
        format!("iceberg A after refill mismatch: {a_after_body:?}"),
    )?;

    // Amend B's open volume (same price keeps its sequence/priority).
    let amend = crate::flows::amend_native(
        &mut ctx.client,
        &spot.target,
        user,
        "Buy",
        &mid_text,
        seq_b,
        None,
        Some("0.02"),
        2_000,
    )?;
    let amend_body = require_json_object(&amend, Some(200))?.clone();
    ensure(
        amend_body.get("error").is_none_or(Value::is_null),
        format!("iceberg B amend failed: {amend_body:?}"),
    )?;
    let b_amended = poll_until(
        "iceberg B amend visible",
        order_timeout,
        poll_interval,
        || {
            let response = fetch_compat_order(
                &mut ctx.client,
                "/api/v3/order",
                &spot.symbol,
                user,
                None,
                Some(&b_id),
            )?;
            if response.status != 200 || !response.is_json() {
                return Ok(None);
            }
            if response.body.get("origQty").and_then(Value::as_str) == Some("0.02")
                && response.body.get("icebergQty").and_then(Value::as_str) == Some("0.01")
                && response.body.get("orderId").and_then(Value::as_u64) == Some(seq_b)
            {
                Ok(Some(response.body.clone()))
            } else {
                Ok(None)
            }
        },
    )?;
    ensure(
        b_amended.get("status").and_then(Value::as_str) == Some("NEW"),
        format!("iceberg B amended status mismatch: {b_amended}"),
    )?;
    let book = poll_until(
        "iceberg B shrink visible",
        order_timeout,
        poll_interval,
        || {
            let book = fetch_book(&mut ctx.client, &spot.target, 500)?;
            let entry = find_book_order_entry(&book, seq_b);
            let ok = entry.is_some_and(|entry| {
                entry["order"]["volume"].as_str() == Some("0.01")
                    && entry["order"]["hidden_volume"].as_str() == Some("0.01")
            });
            if ok { Ok(Some(book)) } else { Ok(None) }
        },
    )?;
    ensure_book(&book, seq_a, "bids", "0.02", "0.01")?;

    // Cancel both icebergs and verify exact balances after fills.
    for seq in [seq_a, seq_b] {
        let _ = cancel_compat_order(
            &mut ctx.client,
            "/api/v3/order",
            &spot.symbol,
            user,
            Some(seq),
            None,
            order_timeout,
            poll_interval,
            "iceberg cancel",
        )?;
    }
    let trades = fetch_user_trades(
        &mut ctx.client,
        "/api/v3/myTrades",
        &spot.symbol,
        user,
        1000,
    )?;
    let rows = filter_trade_rows_for_ids(&trades, &[seq_a, seq_t1, seq_t2]);
    ensure(rows.len() >= 4, "iceberg fills missing trade rows")?;
    let expected =
        apply_spot_trade_rows(&baseline, &rows, &spot.base_asset, &spot.quote_asset)?;
    let after = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&expected, &after);
    ensure(diffs.is_empty(), format!("iceberg balance mismatch: {diffs:?}"))?;

    // ------------------------------------------------------------ v3 icebergQty placement
    let depth2 = fetch_depth(&mut ctx.client, "/api/v3/depth", &spot.symbol, 5)?;
    let ask2 = depth2
        .get("asks")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get(0))
        .ok_or_else(|| Failure::new("spt06 v3 depth missing best ask"))
        .and_then(|value| crate::oracle::parse_decimal_value(value, "spt06 v3 best ask"))?;
    let bid2 = depth2
        .get("bids")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get(0))
        .ok_or_else(|| Failure::new("spt06 v3 depth missing best bid"))
        .and_then(|value| crate::oracle::parse_decimal_value(value, "spt06 v3 best bid"))?;
    let sell_price = crate::oracle::floor_multiple(
        ((bid2 + ask2) / Decimal::from(2)).trunc_with_scale(18),
        tick,
    )?;
    ensure(
        sell_price > bid2 && sell_price < ask2,
        format!("spt06 v3 spread has no interior tick: bid={bid2} ask={ask2}"),
    )?;
    let before_v3 = get_assets(&mut ctx.client, &spot.target, user)?;
    let v3_id = ctx.client_id("spt06-v3");
    let v3 = ctx.client.post_form(
        "/api/v3/order",
        &[
            ("symbol", spot.symbol.clone()),
            ("side", "SELL".into()),
            ("type", "LIMIT".into()),
            ("timeInForce", "GTC".into()),
            ("quantity", "0.03".into()),
            ("price", decimal_text(sell_price)),
            ("icebergQty", "0.01".into()),
            ("userId", user.to_string()),
            ("newClientOrderId", v3_id.clone()),
            ("newOrderRespType", "RESULT".into()),
        ],
    )?;
    let v3_body = require_json_object(&v3, Some(200))?.clone();
    let v3_seq = v3_body["orderId"]
        .as_u64()
        .ok_or_else(|| Failure::new("v3 iceberg missing orderId"))?;
    ensure(
        v3_body.get("origQty").and_then(Value::as_str) == Some("0.03")
            && v3_body.get("icebergQty").and_then(Value::as_str) == Some("0.01")
            && v3_body.get("status").and_then(Value::as_str) == Some("NEW"),
        format!("v3 iceberg response mismatch: {v3_body:?}"),
    )?;
    let book = poll_until(
        "iceberg v3 visible in book",
        order_timeout,
        poll_interval,
        || {
            let book = fetch_book(&mut ctx.client, &spot.target, 500)?;
            Ok(find_book_order_entry(&book, v3_seq).is_some().then_some(book))
        },
    )?;
    ensure_book(&book, v3_seq, "asks", "0.01", "0.02")?;
    let _ = cancel_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(v3_seq),
        None,
        order_timeout,
        poll_interval,
        "v3 iceberg cancel",
    )?;
    let after_v3 = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&before_v3, &after_v3);
    ensure(
        diffs.is_empty(),
        format!("v3 iceberg hold release mismatch: {diffs:?}"),
    )?;
    let open = fetch_open_orders(&mut ctx.client, "/api/v3/openOrders", &spot.symbol, user)?;
    ensure(
        open.iter().all(|row| {
            !row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_some_and(|cid| cid.contains(prefix))
        }),
        "SPT-06 left open orders",
    )?;
    let _ = start_balance;
    let _ = value_decimal;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn book_lookup_and_index_find_orders_by_sequence() {
        let book = json!({
            "bids": [
                {"order": {"sequence": 5, "volume": "0.02", "hidden_volume": "0.03"}},
                {"order": {"sequence": 7, "volume": "0.01", "hidden_volume": "0.02"}}
            ],
            "asks": []
        });
        assert_eq!(book_index(&book, 7, "bids"), Some(1));
        assert_eq!(book_index(&book, 9, "bids"), None);
        ensure_book(&book, 5, "bids", "0.02", "0.03").unwrap();
        assert!(ensure_book(&book, 5, "bids", "0.01", "0.03").is_err());
        assert!(ensure_book(&book, 9, "bids", "0.01", "0.0").is_err());
    }
}
