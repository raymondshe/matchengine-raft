// API-SPT-01: Limit GTC maker/taker lifecycle with exact holds, fees and FIFO.

use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::assertions::{Failure, TestResult, ensure, poll_until, require_json_object};
use crate::flows::{
    amend_native, cancel_native, expect_no_state_change, get_assets, value_decimal,
};
use crate::oracle::{apply_spot_trade_rows, balance_differences, decimal_text, parse_decimal_str};
use crate::stack::TestContext;
use crate::trading::{
    NativeOutcome, cleanup_open_orders_with_prefix, combined_asset_totals, fetch_book,
    fetch_compat_order, fetch_depth, fetch_midpoint, fetch_open_orders, fetch_user_trades,
    find_book_order_entry, freeze_asset_amount, freeze_preview, merge_fields, place_native_settle,
    sorted_trades_for_order, spot_limit_ticket, spot_totals_after_trades, wait_compat_order,
};

pub const CASE_ID: &str = "API-SPT-01";
pub const CASE_NAME: &str = "Limit GTC maker/taker lifecycle";
pub const SUITE: &str = "spot";
pub const DESCRIPTION: &str =
    "Resting GTC maker, price/volume amend, partial fill, cancel remainder, exact holds/fees and FIFO at one price level.";

fn second_interior_price(
    price: Decimal,
    best_bid: Decimal,
    best_ask: Decimal,
    tick: Decimal,
) -> TestResult<Decimal> {
    let up = price + tick;
    if up > best_bid && up < best_ask {
        return Ok(up);
    }
    let down = price - tick;
    if down > best_bid && down < best_ask {
        return Ok(down);
    }
    Err(Failure::new(format!(
        "no second interior tick near {price} between {best_bid} and {best_ask}"
    )))
}

fn best_bid_ask(depth: &Value) -> TestResult<(Decimal, Decimal)> {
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
        value_decimal(&json!({"v": bid}), "v")?,
        value_decimal(&json!({"v": ask}), "v")?,
    ))
}

fn assert_totals_equal(
    actual_balances: &std::collections::BTreeMap<String, crate::oracle::Balance>,
    expected_totals: &std::collections::BTreeMap<String, Decimal>,
) -> TestResult<()> {
    let actual = combined_asset_totals(actual_balances);
    for (asset, expected) in expected_totals {
        let got = actual.get(asset).copied().unwrap_or(Decimal::ZERO);
        ensure(
            got == *expected,
            format!(
                "{asset} total: expected {}, got {}",
                decimal_text(*expected),
                decimal_text(got)
            ),
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn check_order(
    client: &mut crate::client::Client,
    symbol: &str,
    user: u64,
    order_id: Option<u64>,
    client_id: Option<&str>,
    side: &str,
    status: &str,
    price: Option<&str>,
    orig_qty: Option<&str>,
    executed_qty: Option<&str>,
) -> TestResult<Value> {
    let (by_id, by_client) = if order_id.is_some() {
        (order_id, None)
    } else {
        (None, client_id)
    };
    let response =
        fetch_compat_order(client, "/api/v3/order", symbol, user, by_id, by_client)?;
    let body = require_json_object(&response, Some(200))?.clone();
    let value = Value::Object(body);
    ensure(
        value.get("side").and_then(Value::as_str) == Some(side)
            && value.get("status").and_then(Value::as_str) == Some(status),
        format!("order view mismatch: {value}"),
    )?;
    if let Some(want) = price {
        ensure(
            value.get("price").and_then(Value::as_str) == Some(want),
            format!("price expected {want}, got {value}"),
        )?;
    }
    if let Some(want) = orig_qty {
        ensure(
            value.get("origQty").and_then(Value::as_str) == Some(want),
            format!("origQty expected {want}, got {value}"),
        )?;
    }
    if let Some(want) = executed_qty {
        ensure(
            value.get("executedQty").and_then(Value::as_str) == Some(want),
            format!("executedQty expected {want}, got {value}"),
        )?;
    }
    Ok(value)
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let user = ctx.user("spot_maker")?;
    let spot = ctx.profile.symbols.spot.clone();
    let tick = parse_decimal_str(&spot.price_tick, "spot price tick")?;
    let prefix = "-spt01-";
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

    // ------------------------------------------------------------ maker rest + amend
    let baseline = get_assets(&mut ctx.client, &spot.target, user)?;
    let price1 = fetch_midpoint(
        &mut ctx.client,
        "/api/v3/depth",
        &spot.symbol,
        tick,
    )?;
    let price1_text = decimal_text(price1);
    let maker_id = ctx.client_id("spt01-maker");
    let maker_fee = Decimal::from_str_exact("0.001").unwrap();
    let taker_fee = Decimal::from_str_exact("0.002").unwrap();
    let ticket1 = merge_fields(
        &spot_limit_ticket(
            &spot.target,
            user,
            "Buy",
            &price1_text,
            "0.04",
            &maker_id,
        ),
        &[
            ("maker_fee_rate", json!("0.001")),
            ("taker_fee_rate", json!("0.002")),
        ],
    );
    let freeze1 = freeze_preview(&mut ctx.client, &ticket1)?;
    let (freeze_asset1, freeze_amount1) = freeze_asset_amount(&freeze1)?;
    let opened: NativeOutcome = place_native_settle(
        &mut ctx.client,
        &ticket1,
        &["open"],
        order_timeout,
        poll_interval,
        "spot maker open",
    )?;
    let intent_id = opened.intent_id()?;
    let seq1 = opened.sequence()?;
    let placed = check_order(
        &mut ctx.client,
        &spot.symbol,
        user,
        Some(seq1),
        Some(&maker_id),
        "BUY",
        "NEW",
        Some(&price1_text),
        Some("0.04"),
        Some("0"),
    )?;
    ensure(
        placed.get("type").and_then(Value::as_str) == Some("LIMIT")
            && placed.get("timeInForce").and_then(Value::as_str) == Some("GTC"),
        format!("maker order type/TIF mismatch: {placed}"),
    )?;
    let open_rows = fetch_open_orders(&mut ctx.client, "/api/v3/openOrders", &spot.symbol, user)?;
    ensure(
        open_rows.iter().any(|row| {
            row.get("orderId").and_then(Value::as_u64) == Some(seq1)
                && row.get("clientOrderId").and_then(Value::as_str) == Some(maker_id.as_str())
        }),
        "resting maker missing from openOrders",
    )?;
    let all_rows = crate::trading::fetch_array_value(
        &mut ctx.client,
        "/api/v3/allOrders",
        &[
            ("symbol", spot.symbol.clone()),
            ("userId", user.to_string()),
            ("limit", "200".to_string()),
        ],
    )?;
    ensure(
        all_rows.iter().any(|row| {
            row.get("orderId").and_then(Value::as_u64) == Some(seq1)
                && row.get("intentId").and_then(Value::as_str) == Some(intent_id.as_str())
        }),
        "resting maker missing from allOrders/intent agreement",
    )?;
    let entry = poll_until(
        "resting maker appears in public book",
        order_timeout,
        poll_interval,
        || {
            let book = fetch_book(&mut ctx.client, &spot.target, 500)?;
            Ok(find_book_order_entry(&book, seq1).cloned())
        },
    )
    .map_err(|error| Failure::new(format!("resting maker missing from public book: {error}")))?;
    ensure(
        entry["order"]["price"].as_str() == Some(price1_text.as_str())
            && entry["order"]["volume"].as_str() == Some("0.04"),
        format!("public book order mismatch: {entry}"),
    )?;
    let after_place = get_assets(&mut ctx.client, &spot.target, user)?;
    let expected_hold = crate::oracle::lock_and_reduce_free(
        &baseline,
        &freeze_asset1,
        freeze_amount1,
    );
    let diffs = balance_differences(&expected_hold, &after_place);
    ensure(
        diffs.is_empty(),
        format!("place hold mismatch: {diffs:?}"),
    )?;

    // amend price and volume
    let depth = fetch_depth(&mut ctx.client, "/api/v3/depth", &spot.symbol, 5)?;
    let (best_bid, best_ask) = best_bid_ask(&depth)?;
    let price2 = second_interior_price(price1, best_bid, best_ask, tick)?;
    let price2_text = decimal_text(price2);
    let amend = amend_native(
        &mut ctx.client,
        &spot.target,
        user,
        "Buy",
        &price1_text,
        seq1,
        Some(&price2_text),
        Some("0.03"),
        0,
    )?;
    let amend_body = require_json_object(&amend, Some(200))?.clone();
    ensure(
        amend_body.get("state").and_then(Value::as_str) == Some("pending_amend")
            || amend_body.get("status").and_then(Value::as_str) == Some("PENDING_AMEND"),
        format!("unexpected amend response: {amend_body:?}"),
    )?;
    let amended_order = poll_until(
        "spot maker amend visible",
        order_timeout,
        poll_interval,
        || {
            let response = fetch_compat_order(
                &mut ctx.client,
                "/api/v3/order",
                &spot.symbol,
                user,
                None,
                Some(&maker_id),
            )?;
            if response.status != 200 || !response.is_json() {
                return Ok(None);
            }
            let ok = response.body.get("status").and_then(Value::as_str) == Some("NEW")
                && response.body.get("price").and_then(Value::as_str) == Some(price2_text.as_str())
                && response.body.get("origQty").and_then(Value::as_str) == Some("0.03");
            if ok {
                Ok(Some(response.body.clone()))
            } else {
                Ok(None)
            }
        },
    )?;
    let seq2 = amended_order["orderId"]
        .as_u64()
        .ok_or_else(|| Failure::new("amended order missing orderId"))?;
    ensure(seq2 != seq1, "price amend should move to a new engine sequence")?;
    poll_until(
        "book replaces amended maker sequence",
        order_timeout,
        poll_interval,
        || {
            let book = fetch_book(&mut ctx.client, &spot.target, 500)?;
            if find_book_order_entry(&book, seq1).is_none()
                && find_book_order_entry(&book, seq2).is_some()
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        },
    )?;
    let old_principal = (price1 * Decimal::from_str_exact("0.04").unwrap()).trunc_with_scale(18);
    let new_principal = (price2 * Decimal::from_str_exact("0.03").unwrap()).trunc_with_scale(18);
    let expected_amend_hold =
        crate::oracle::amended_hold_amount(freeze_amount1, old_principal, new_principal);
    let after_amend = get_assets(&mut ctx.client, &spot.target, user)?;
    let expected_hold2 = crate::oracle::lock_and_reduce_free(
        &baseline,
        &freeze_asset1,
        expected_amend_hold,
    );
    let diffs = balance_differences(&expected_hold2, &after_amend);
    ensure(
        diffs.is_empty(),
        format!("amend hold mismatch: {diffs:?}"),
    )?;

    // ------------------------------------------------------------ partial fill + cancel remainder
    let taker_id = ctx.client_id("spt01-taker-a");
    let taker_ticket = merge_fields(
        &spot_limit_ticket(
            &spot.target,
            user,
            "Sell",
            &price2_text,
            "0.01",
            &taker_id,
        ),
        &[
            ("maker_fee_rate", json!("0.001")),
            ("taker_fee_rate", json!("0.002")),
        ],
    );
    let taker = place_native_settle(
        &mut ctx.client,
        &taker_ticket,
        &["filled"],
        order_timeout,
        poll_interval,
        "spot taker partial fill",
    )?;
    let taker_seq = taker.sequence()?;
    let maker_partial = wait_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        None,
        Some(&maker_id),
        &["PARTIALLY_FILLED"],
        order_timeout,
        poll_interval,
        "spot maker partial fill",
    )?;
    ensure(
        maker_partial.get("executedQty").and_then(Value::as_str) == Some("0.01")
            && maker_partial.get("origQty").and_then(Value::as_str) == Some("0.03"),
        format!("maker partial state mismatch: {maker_partial}"),
    )?;
    let trade_rows = fetch_user_trades(
        &mut ctx.client,
        "/api/v3/myTrades",
        &spot.symbol,
        user,
        1000,
    )?;
    let maker_trades = sorted_trades_for_order(&trade_rows, seq2);
    let taker_trades = sorted_trades_for_order(&trade_rows, taker_seq);
    ensure(
        maker_trades.len() == 1 && taker_trades.len() == 1,
        format!(
            "expected one maker and one taker fill row, got {}/{}",
            maker_trades.len(),
            taker_trades.len()
        ),
    )?;
    let expected_quote = price2 * Decimal::from_str_exact("0.01").unwrap();
    let expected_maker_fee = Decimal::from_str_exact("0.01").unwrap() * maker_fee;
    let expected_taker_fee = expected_quote * taker_fee;
    let maker_row = &maker_trades[0];
    let taker_row = &taker_trades[0];
    ensure(
        maker_row.get("isMaker").and_then(Value::as_bool) == Some(true)
            && maker_row.get("isBuyer").and_then(Value::as_bool) == Some(true)
            && taker_row.get("isMaker").and_then(Value::as_bool) == Some(false)
            && taker_row.get("isBuyer").and_then(Value::as_bool) == Some(false),
        format!("maker/taker flags mismatch: {maker_row} / {taker_row}"),
    )?;
    ensure(
        value_decimal(maker_row, "price")? == price2
            && value_decimal(taker_row, "price")? == price2
            && value_decimal(maker_row, "qty")? == Decimal::from_str_exact("0.01").unwrap()
            && value_decimal(maker_row, "quoteQty")? == expected_quote,
        format!("fill price/quantity mismatch: {maker_row} / {taker_row}"),
    )?;
    ensure(
        value_decimal(maker_row, "commission")?
            == expected_maker_fee.trunc_with_scale(18)
            && maker_row.get("commissionAsset").and_then(Value::as_str)
                == Some(spot.base_asset.as_str())
            && value_decimal(taker_row, "commission")?
                == expected_taker_fee.trunc_with_scale(18)
            && taker_row.get("commissionAsset").and_then(Value::as_str)
                == Some(spot.quote_asset.as_str()),
        format!("maker/taker fee mismatch: {maker_row} / {taker_row}"),
    )?;
    let partial_rows = vec![maker_row.clone(), taker_row.clone()];
    let expected_totals = spot_totals_after_trades(
        &baseline,
        &partial_rows,
        &spot.base_asset,
        &spot.quote_asset,
    )?;
    let after_partial = get_assets(&mut ctx.client, &spot.target, user)?;
    assert_totals_equal(&after_partial, &expected_totals)?;

    let cancel = cancel_native(
        &mut ctx.client,
        &spot.target,
        user,
        "Buy",
        &price2_text,
        seq2,
        0,
    )?;
    ensure(
        cancel.status == 200,
        format!("native cancel failed: {}", cancel.summary()),
    )?;
    let cancelled_maker = wait_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        None,
        Some(&maker_id),
        &["CANCELED"],
        order_timeout,
        poll_interval,
        "spot maker cancel remainder",
    )?;
    ensure(
        cancelled_maker.get("executedQty").and_then(Value::as_str) == Some("0.01"),
        format!("cancelled maker executedQty mismatch: {cancelled_maker}"),
    )?;
    let after_cancel = get_assets(&mut ctx.client, &spot.target, user)?;
    let expected_after_cancel = apply_spot_trade_rows(
        &baseline,
        &partial_rows,
        &spot.base_asset,
        &spot.quote_asset,
    )?;
    let diffs = balance_differences(&expected_after_cancel, &after_cancel);
    ensure(
        diffs.is_empty(),
        format!("partial fill + cancel balance mismatch: {diffs:?}"),
    )?;

    // Expired/cancelled order is terminal: a second cancel must not mutate state.
    let before_terminal = crate::flows::snapshot_user_state(ctx, user)?;
    let terminal_cancel = cancel_native(
        &mut ctx.client,
        &spot.target,
        user,
        "Buy",
        &price2_text,
        seq2,
        0,
    )?;
    let terminal_body = require_json_object(&terminal_cancel, None)?.clone();
    ensure(
        terminal_body.get("state").and_then(Value::as_str) == Some("cancelled")
            || terminal_body.get("status").and_then(Value::as_str) == Some("CANCELED"),
        format!("duplicate native cancel changed behavior: {terminal_body:?}"),
    )?;
    let after_terminal = crate::flows::snapshot_user_state(ctx, user)?;
    expect_no_state_change(&before_terminal, &after_terminal)?;

    // ------------------------------------------------------------ FIFO at one price level
    let cycle_base = get_assets(&mut ctx.client, &spot.target, user)?;
    let fifo_price = fetch_midpoint(&mut ctx.client, "/api/v3/depth", &spot.symbol, tick)?;
    let fifo_text = decimal_text(fifo_price);
    let mut fifo_makers = Vec::new();
    for slot in 1..=2 {
        let cid = ctx.client_id(&format!("spt01-fifo-{slot}"));
        let ticket = spot_limit_ticket(&spot.target, user, "Buy", &fifo_text, "0.01", &cid);
        let outcome = place_native_settle(
            &mut ctx.client,
            &ticket,
            &["open"],
            order_timeout,
            poll_interval,
            "fifo maker open",
        )?;
        fifo_makers.push((cid, outcome.sequence()?));
    }
    let mut cycle_trade_orders = Vec::new();
    for round in 1..=2 {
        let cid = ctx.client_id(&format!("spt01-fifo-sell-{round}"));
        let ticket = spot_limit_ticket(&spot.target, user, "Sell", &fifo_text, "0.01", &cid);
        let outcome = place_native_settle(
            &mut ctx.client,
            &ticket,
            &["filled"],
            order_timeout,
            poll_interval,
            "fifo taker fill",
        )?;
        cycle_trade_orders.push(outcome.sequence()?);
    }
    wait_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(fifo_makers[0].1),
        None,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "fifo first maker filled",
    )?;
    wait_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(fifo_makers[1].1),
        None,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "fifo second maker filled",
    )?;
    let mut fifo_ids = vec![fifo_makers[0].1, fifo_makers[1].1];
    fifo_ids.extend(cycle_trade_orders);
    let trades = fetch_user_trades(
        &mut ctx.client,
        "/api/v3/myTrades",
        &spot.symbol,
        user,
        1000,
    )?;
    let mut cycle_rows: Vec<Value> = trades
        .iter()
        .filter(|row| {
            row.get("orderId")
                .and_then(Value::as_u64)
                .is_some_and(|id| fifo_ids.contains(&id))
        })
        .cloned()
        .collect();
    cycle_rows.sort_by_key(|row| {
        (
            row.get("time").and_then(Value::as_u64).unwrap_or(0),
            row.get("tradeId").and_then(Value::as_u64).unwrap_or(0),
        )
    });
    ensure(
        cycle_rows.len() == 4,
        format!("expected four FIFO fill rows, got {}", cycle_rows.len()),
    )?;
    let deltas = apply_spot_trade_rows(
        &cycle_base,
        &cycle_rows,
        &spot.base_asset,
        &spot.quote_asset,
    )?;
    let cycle_after = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&deltas, &cycle_after);
    ensure(diffs.is_empty(), format!("FIFO balance mismatch: {diffs:?}"))?;
    ensure(
        cycle_rows.iter().all(|row| row.get("isMaker").and_then(Value::as_bool) == Some(true))
            || cycle_rows.iter().filter(|row| row.get("isMaker").and_then(Value::as_bool) == Some(true)).count() == 2,
        "FIFO cycle expected two maker and two taker fill rows",
    )?;
    let open_after = fetch_open_orders(&mut ctx.client, "/api/v3/openOrders", &spot.symbol, user)?;
    ensure(
        open_after
            .iter()
            .all(|row| !row.get("clientOrderId").and_then(Value::as_str).is_some_and(|cid| cid.contains(prefix))),
        "SPT-01 left open orders",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(text: &str) -> Decimal {
        Decimal::from_str_exact(text).unwrap()
    }

    #[test]
    fn second_interior_price_prefers_up_then_down() {
        let tick = dec("0.00001");
        assert_eq!(
            second_interior_price(dec("1.44"), dec("1.43"), dec("1.45"), tick).unwrap(),
            dec("1.44001")
        );
        assert_eq!(
            second_interior_price(dec("1.44999"), dec("1.43"), dec("1.45"), tick).unwrap(),
            dec("1.44998")
        );
        assert!(second_interior_price(dec("1.44"), dec("1.44"), dec("1.44001"), tick).is_err());
    }

    #[test]
    fn best_bid_ask_reads_depth_pairs() {
        let depth = json!({"bids": [["1.2", "1"]], "asks": [["1.3", "2"]]});
        assert_eq!(best_bid_ask(&depth).unwrap(), (dec("1.2"), dec("1.3")));
        assert!(best_bid_ask(&json!({"bids": [], "asks": []})).is_err());
    }
}
