// API-SPT-05: Spot stop orders: parking, cancel, trigger (last trade), and validation gaps.

use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::assertions::{
    Failure, TestResult, ensure, expect_legacy_error, expect_shared_error, poll_until,
};
use crate::flows::get_assets;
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

pub const CASE_ID: &str = "API-SPT-05";
pub const CASE_NAME: &str = "Stop orders";
pub const SUITE: &str = "spot";
pub const DESCRIPTION: &str =
    "Parked stop-market/stop-limit orders, cancel before trigger with exact hold release, last-trade trigger sweep, TAKE_PROFIT rejection and the v3 STOP_LOSS adapter gap.";

fn depth_best(depth: &Value) -> TestResult<(Decimal, Decimal)> {
    let bid = depth
        .get("bids")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get(0))
        .ok_or_else(|| Failure::new("depth missing best bid"))?;
    let ask = depth
        .get("asks")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get(0))
        .ok_or_else(|| Failure::new("depth missing best ask"))?;
    Ok((
        crate::oracle::parse_decimal_value(bid, "best bid")?,
        crate::oracle::parse_decimal_value(ask, "best ask")?,
    ))
}

fn trigger_prices(bid: Decimal, ask: Decimal, tick: Decimal) -> TestResult<(Decimal, Decimal, Decimal)> {
    let prime = bid + tick * Decimal::from(2);
    let stop = prime + tick * Decimal::from(2);
    let child = prime + tick * Decimal::from(4);
    if !(bid < prime && stop < child && child < ask) {
        return Err(Failure::new(format!(
            "spread {bid}..{ask} too narrow for stop trigger prices"
        )));
    }
    Ok((prime, stop, child))
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let user = ctx.user("spot_maker")?;
    let spot = ctx.profile.symbols.spot.clone();
    let tick = parse_decimal_str(&spot.price_tick, "spot tick")?;
    let prefix = "-spt05-";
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

    let mid = crate::trading::fetch_midpoint(&mut ctx.client, "/api/v3/depth", &spot.symbol, tick)?;
    let mid_text = decimal_text(mid);
    let depth = fetch_depth(&mut ctx.client, "/api/v3/depth", &spot.symbol, 5)?;
    let (bid, ask) = depth_best(&depth)?;
    let high_stop = decimal_text(ask + tick * Decimal::from(200));
    let low_stop = decimal_text(bid - tick * Decimal::from(200));

    // ------------------------------------------------------------ parked stops and cancel release
    for (label, side, order_type, stop_price, price) in [
        (
            "limit",
            "Buy",
            "Limit",
            high_stop.as_str(),
            mid_text.as_str(),
        ),
        (
            "market",
            "Sell",
            "Market",
            low_stop.as_str(),
            "0",
        ),
    ] {
        let before = get_assets(&mut ctx.client, &spot.target, user)?;
        let cid = ctx.client_id(&format!("spt05-park-{label}"));
        let mut fields: Vec<(&str, Value)> = vec![
            ("type", json!(order_type)),
            ("stop_price", json!(stop_price)),
            ("price", json!(price)),
            ("volume", json!("0.01")),
        ];
        if order_type == "Market" {
            fields.push(("tif", json!("GTC")));
            fields.push(("price", json!("0")));
        }
        let ticket = merge_fields(
            &spot_limit_ticket(&spot.target, user, side, &mid_text, "0.01", &cid),
            &fields,
        );
        let placed = place_native_settle(
            &mut ctx.client,
            &ticket,
            &["open"],
            order_timeout,
            poll_interval,
            &format!("stop {label} park"),
        )?;
        let seq = placed.sequence()?;
        let view = fetch_compat_order(
            &mut ctx.client,
            "/api/v3/order",
            &spot.symbol,
            user,
            Some(seq),
            None,
        )?;
        let body = crate::assertions::require_json_object(&view, Some(200))?.clone();
        let expected_type = if order_type == "Market" {
            "STOP_LOSS"
        } else {
            "STOP_LOSS_LIMIT"
        };
        ensure(
            body.get("status").and_then(Value::as_str) == Some("NEW")
                && body.get("type").and_then(Value::as_str) == Some(expected_type)
                && body.get("stopPrice").and_then(Value::as_str) == Some(stop_price),
            format!("stop {label} view mismatch: {body:?}"),
        )?;
        let entry = poll_until(
            &format!("stop {label} appears in book stops"),
            order_timeout,
            poll_interval,
            || {
                let book = fetch_book(&mut ctx.client, &spot.target, 500)?;
                match find_book_order_entry(&book, seq) {
                    Some(entry) => Ok(Some(entry.clone())),
                    None => Ok(None),
                }
            },
        )
        .map_err(|error| {
            Failure::new(format!("parked stop {label} missing from book stops: {error}"))
        })?;
        ensure(
            entry["order"]["stop_price"].as_str() == Some(stop_price),
            format!("stop {label} book mismatch: {entry}"),
        )?;
        let open = fetch_open_orders(&mut ctx.client, "/api/v3/openOrders", &spot.symbol, user)?;
        ensure(
            open.iter().any(|row| {
                row.get("orderId").and_then(Value::as_u64) == Some(seq)
                    && row.get("clientOrderId").and_then(Value::as_str) == Some(cid.as_str())
            }),
            format!("stop {label} missing from openOrders"),
        )?;
        let after_park = get_assets(&mut ctx.client, &spot.target, user)?;
        ensure(
            !balance_differences(&before, &after_park).is_empty(),
            format!("stop {label} parking did not reserve a hold"),
        )?;
        let _ = cancel_compat_order(
            &mut ctx.client,
            "/api/v3/order",
            &spot.symbol,
            user,
            Some(seq),
            None,
            order_timeout,
            poll_interval,
            &format!("stop {label} cancel"),
        )?;
        let after_cancel = get_assets(&mut ctx.client, &spot.target, user)?;
        let diffs = balance_differences(&before, &after_cancel);
        ensure(
            diffs.is_empty(),
            format!("stop {label} cancel hold mismatch: {diffs:?}"),
        )?;
    }

    // v3 STOP_LOSS_LIMIT parks and cancels.
    let v3_stop_id = ctx.client_id("spt05-v3-stop-limit");
    let v3_stop = ctx.client.post_form(
        "/api/v3/order",
        &[
            ("symbol", spot.symbol.clone()),
            ("side", "SELL".into()),
            ("type", "STOP_LOSS_LIMIT".into()),
            ("timeInForce", "GTC".into()),
            ("quantity", "0.01".into()),
            ("price", mid_text.clone()),
            ("stopPrice", low_stop.clone()),
            ("userId", user.to_string()),
            ("newClientOrderId", v3_stop_id.clone()),
            ("newOrderRespType", "RESULT".into()),
        ],
    )?;
    let v3_stop_body = crate::assertions::require_json_object(&v3_stop, Some(200))?.clone();
    ensure(
        v3_stop_body.get("type").and_then(Value::as_str) == Some("STOP_LOSS_LIMIT")
            && v3_stop_body.get("status").and_then(Value::as_str) == Some("NEW"),
        format!("v3 STOP_LOSS_LIMIT mismatch: {v3_stop_body:?}"),
    )?;
    let v3_seq = v3_stop_body["orderId"]
        .as_u64()
        .ok_or_else(|| Failure::new("v3 STOP_LOSS_LIMIT missing orderId"))?;
    let _ = cancel_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(v3_seq),
        None,
        order_timeout,
        poll_interval,
        "v3 stop-loss-limit cancel",
    )?;

    // v3 STOP_LOSS (market stop) is rejected by the engine with the adapter's IOC shape.
    ensure(
        ctx.manifest
            .known_gaps
            .iter()
            .any(|gap| gap.id == "spot-v3-stop-loss-rejected"),
        "manifest must record spot-v3-stop-loss-rejected",
    )?;
    let before_v3_sl = get_assets(&mut ctx.client, &spot.target, user)?;
    let v3_sl = ctx.client.post_form(
        "/api/v3/order",
        &[
            ("symbol", spot.symbol.clone()),
            ("side", "BUY".into()),
            ("type", "STOP_LOSS".into()),
            ("quantity", "0.01".into()),
            ("stopPrice", high_stop.clone()),
            ("userId", user.to_string()),
            ("newClientOrderId", ctx.client_id("spt05-v3-sl")),
            ("newOrderRespType", "RESULT".into()),
        ],
    )?;
    expect_shared_error(&v3_sl, 400, -2010, "rejected", None)?;
    let after_v3_sl = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&before_v3_sl, &after_v3_sl);
    ensure(
        diffs.is_empty(),
        format!("v3 STOP_LOSS rejection changed balances: {diffs:?}"),
    )?;
    let take_profit = ctx.client.post_form(
        "/api/v3/order",
        &[
            ("symbol", spot.symbol.clone()),
            ("side", "BUY".into()),
            ("type", "TAKE_PROFIT".into()),
            ("quantity", "0.01".into()),
            ("stopPrice", high_stop.clone()),
            ("userId", user.to_string()),
            ("newClientOrderId", ctx.client_id("spt05-v3-tp")),
            ("newOrderRespType", "RESULT".into()),
        ],
    )?;
    expect_shared_error(&take_profit, 400, -1100, "bad_request", Some("TAKE_PROFIT"))?;
    // ------------------------------------------------------------ stop-limit trigger sweep
    let depth = fetch_depth(&mut ctx.client, "/api/v3/depth", &spot.symbol, 5)?;
    let (bid, ask) = depth_best(&depth)?;
    let (prime, stop_price, child_price) = trigger_prices(bid, ask, tick)?;
    let prime_text = decimal_text(prime);
    let stop_text = decimal_text(stop_price);
    let child_text = decimal_text(child_price);
    let baseline = get_assets(&mut ctx.client, &spot.target, user)?;
    let mut order_ids = Vec::new();

    // Prime last trade at prime (< ask) using a self-cross.
    let prime_sell_id = ctx.client_id("spt05-prime-sell");
    let prime_sell = place_native_settle(
        &mut ctx.client,
        &spot_limit_ticket(&spot.target, user, "Sell", &prime_text, "0.01", &prime_sell_id),
        &["open"],
        order_timeout,
        poll_interval,
        "prime sell rest",
    )?;
    order_ids.push(prime_sell.sequence()?);
    let prime_buy_id = ctx.client_id("spt05-prime-buy");
    let prime_buy = place_native_settle(
        &mut ctx.client,
        &merge_fields(
            &spot_limit_ticket(&spot.target, user, "Buy", &prime_text, "0.01", &prime_buy_id),
            &[("tif", json!("IOC"))],
        ),
        &["filled"],
        order_timeout,
        poll_interval,
        "prime buy fill",
    )?;
    order_ids.push(prime_buy.sequence()?);

    // Park stop-limit buy at stop_price with child limit price child_price.
    let stop_id = ctx.client_id("spt05-trigger-stop");
    let stop_ticket = merge_fields(
        &spot_limit_ticket(
            &spot.target,
            user,
            "Buy",
            &child_text,
            "0.01",
            &stop_id,
        ),
        &[("stop_price", json!(stop_text))],
    );
    let stop = place_native_settle(
        &mut ctx.client,
        &stop_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "trigger stop park",
    )?;
    let stop_seq = stop.sequence()?;
    order_ids.push(stop_seq);

    // Provide liquidity for the child at child_price, then trigger at stop_price.
    let child_sell_id = ctx.client_id("spt05-child-sell");
    let child_sell = place_native_settle(
        &mut ctx.client,
        &spot_limit_ticket(&spot.target, user, "Sell", &child_text, "0.01", &child_sell_id),
        &["open"],
        order_timeout,
        poll_interval,
        "child liquidity rest",
    )?;
    order_ids.push(child_sell.sequence()?);
    let trigger_sell_id = ctx.client_id("spt05-trigger-sell");
    let trigger_sell = place_native_settle(
        &mut ctx.client,
        &spot_limit_ticket(&spot.target, user, "Sell", &stop_text, "0.01", &trigger_sell_id),
        &["open"],
        order_timeout,
        poll_interval,
        "trigger sell rest",
    )?;
    order_ids.push(trigger_sell.sequence()?);
    let trigger_buy_id = ctx.client_id("spt05-trigger-buy");
    let trigger_buy = place_native_settle(
        &mut ctx.client,
        &merge_fields(
            &spot_limit_ticket(&spot.target, user, "Buy", &stop_text, "0.01", &trigger_buy_id),
            &[("tif", json!("IOC"))],
        ),
        &["filled"],
        order_timeout,
        poll_interval,
        "trigger buy fill",
    )?;
    order_ids.push(trigger_buy.sequence()?);

    let stop_filled = wait_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        None,
        Some(&stop_id),
        &["FILLED"],
        order_timeout,
        poll_interval,
        "triggered stop filled",
    )?;
    ensure(
        stop_filled.get("type").and_then(Value::as_str) == Some("STOP_LOSS_LIMIT")
            && stop_filled.get("executedQty").and_then(Value::as_str) == Some("0.01")
            && stop_filled.get("price").and_then(Value::as_str) == Some(child_text.as_str()),
        format!("triggered stop fill mismatch: {stop_filled}"),
    )?;
    for (label, order_id) in [
        ("prime sell", order_ids[0]),
        ("prime buy", order_ids[1]),
        ("child sell", child_sell.sequence()?),
        ("trigger sell", trigger_sell.sequence()?),
        ("trigger buy", trigger_buy.sequence()?),
    ] {
        let _ = label;
        let _ = order_id;
    }
    let _ = fetch_compat_order;
    let _ = wait_compat_order;
    let _ = child_sell_id;
    let _ = trigger_sell_id;
    let _ = trigger_buy_id;

    // Exact balance accounting from every fill in this cycle.
    let trades = fetch_user_trades(
        &mut ctx.client,
        "/api/v3/myTrades",
        &spot.symbol,
        user,
        1000,
    )?;
    let cycle_rows = filter_trade_rows_for_ids(&trades, &order_ids);
    ensure(
        cycle_rows.len() >= 6,
        format!("expected at least six fill rows, got {}", cycle_rows.len()),
    )?;
    let expected =
        apply_spot_trade_rows(&baseline, &cycle_rows, &spot.base_asset, &spot.quote_asset)?;
    // Wait briefly for all ledger fills of the trigger cycle to land.
    let after = crate::assertions::poll_until(
        "stop trigger cycle balances settle",
        order_timeout,
        poll_interval,
        || {
            let assets = get_assets(&mut ctx.client, &spot.target, user)?;
            if balance_differences(&expected, &assets).is_empty() {
                Ok(Some(assets))
            } else {
                Ok(None)
            }
        },
    )?;
    ensure(
        balance_differences(&expected, &after).is_empty(),
        "stop trigger balance mismatch",
    )?;
    let open = fetch_open_orders(&mut ctx.client, "/api/v3/openOrders", &spot.symbol, user)?;
    ensure(
        open.iter().all(|row| {
            !row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_some_and(|cid| cid.contains(prefix))
        }),
        "SPT-05 left open orders",
    )?;
    let _ = expect_legacy_error;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(text: &str) -> Decimal {
        Decimal::from_str_exact(text).unwrap()
    }

    #[test]
    fn depth_best_reads_bid_and_ask() {
        let depth = json!({"bids": [["1.2", "1"]], "asks": [["1.3", "2"]]});
        assert_eq!(depth_best(&depth).unwrap(), (dec("1.2"), dec("1.3")));
        assert!(depth_best(&json!({"bids": []})).is_err());
    }

    #[test]
    fn trigger_prices_stay_inside_spread() {
        let (prime, stop, child) = trigger_prices(dec("1.2"), dec("1.3"), dec("0.01")).unwrap();
        assert!(dec("1.2") < prime);
        assert!(prime < stop);
        assert!(stop < child);
        assert!(child < dec("1.3"));
        assert!(trigger_prices(dec("1.2"), dec("1.2001"), dec("0.01")).is_err());
    }
}
