// API-PER-07: Perpetual partial/full liquidation, insurance surplus and read projections.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::assertions::{
    Failure, TestResult, ensure, poll_until, require_json_array, require_json_object,
};
use crate::fixtures::perp_ledger_cli;
use crate::flows::value_decimal;
use crate::oracle::{decimal_text, parse_decimal_str};
use crate::stack::TestContext;
use crate::trading::{
    cleanup_open_orders_with_prefix, fetch_open_orders, parse_perp_account, place_native_settle,
};

pub const CASE_ID: &str = "API-PER-07";
pub const CASE_NAME: &str = "Liquidation and ADL/insurance";
pub const SUITE: &str = "perp";
pub const DESCRIPTION: &str =
    "Fixture-driven mark-price partial then full liquidation of a controlled long, exact released margin/realized/held accounting, insurance surplus, idempotent duplicate decision, position/positionRisk projections and pinned forceOrders/ADL fixture and userTrades projection gaps.";

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn decision_id(seed: u128) -> u128 {
    let now = now_ms() as u128;
    (now << 64 | (seed & 0xFFFF_FFFF_FFFF_FFFF)).max(1)
}

fn account_body(ctx: &mut TestContext, user: u64) -> TestResult<Value> {
    let target = ctx.profile.symbols.perp.target.clone();
    let response = ctx.client.get(
        "/api/v1/perp/account",
        &[("target", target), ("user_id", user.to_string())],
    )?;
    Ok(Value::Object(
        require_json_object(&response, Some(200))?.clone(),
    ))
}

fn insurance_balance(body: &Value) -> TestResult<Decimal> {
    let insurance = body
        .get("risk")
        .and_then(|risk| risk.get("insurance"))
        .ok_or_else(|| Failure::new("account missing risk.insurance"))?;
    value_decimal(insurance, "balance")
}

fn position_row(body: &Value) -> TestResult<&Value> {
    body.get("positions")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get("position"))
        .ok_or_else(|| Failure::new("account missing position row"))
}

fn flatten(
    ctx: &mut TestContext,
    user: u64,
    timeout: Duration,
    interval: Duration,
) -> TestResult<()> {
    let target = ctx.profile.symbols.perp.target.clone();
    let state = parse_perp_account(&account_body(ctx, user)?)?;
    if !state.size.is_zero() {
        let stamp = now_ms();
        let side = if state.size > Decimal::ZERO { "Sell" } else { "Buy" };
        let ticket = json!({
            "target": target,
            "user_id": user,
            "side": side,
            "type": "Market",
            "tif": "IOC",
            "volume": decimal_text(state.size.abs()),
            "volume_unit": "base",
            "leverage": 5,
            "reduce_only": true,
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": ctx.client_id(&format!("per07-flatten-{stamp}")),
            "wait_ms": 0,
        });
        let _ = place_native_settle(
            &mut ctx.client,
            &ticket,
            &["filled"],
            timeout,
            interval,
            "per07 flatten",
        )?;
    }
    poll_until("per07 flat", timeout, interval, || {
        let state = parse_perp_account(&account_body(ctx, user)?)?;
        if state.size.is_zero() && state.held.is_zero() {
            Ok(Some(()))
        } else {
            Ok(None)
        }
    })?;
    Ok(())
}

fn liquidate(
    ctx: &mut TestContext,
    decision: u128,
    user: u64,
    position_seq: u64,
    volume: &str,
    mark: &str,
) -> TestResult<String> {
    for attempt in 0..6 {
        let epoch = now_ms() + attempt * 5;
        let output = perp_ledger_cli(
            ctx,
            &[
                "liquidate",
                "--decision-id",
                &decision.to_string(),
                "--user",
                &user.to_string(),
                "--instrument",
                "1",
                "--position-seq",
                &position_seq.to_string(),
                "--volume",
                volume,
                "--mark-epoch",
                &epoch.to_string(),
                "--mark",
                mark,
            ],
        )?;
        if output.contains("Liquidation") {
            return Ok(output);
        }
        if output.contains("StaleMark") || output.contains("StalePosition") {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        return Err(Failure::new(format!(
            "liquidation fixture rejected: {output}"
        )));
    }
    Err(Failure::new("liquidation fixture stayed stale after retries"))
}

fn fixed_mul(left: Decimal, right: Decimal) -> Decimal {
    (left * right).trunc_with_scale(18)
}

fn fixed_div(left: Decimal, right: Decimal) -> TestResult<Decimal> {
    if right.is_zero() {
        return Err(Failure::new("division by zero"));
    }
    Ok((left / right).trunc_with_scale(18))
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let user = ctx.user("perp_taker")?;
    let perp = ctx.profile.symbols.perp.clone();
    let leverage = perp.max_leverage;
    let prefix = "-per07-";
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
    flatten(ctx, user, order_timeout, poll_interval)?;

    for gap in [
        "fapi-liquidation-userTrades-empty-client-order-id",
        "perp-no-force-orders-read-route",
        "perp-adl-auction-fixture-required",
        "perp-mark-health-outage-fixture-required",
    ] {
        ensure(
            ctx.manifest.known_gaps.iter().any(|entry| entry.id == gap),
            format!("manifest missing pinned gap {gap}"),
        )?;
    }
    let force_orders = ctx
        .client
        .get("/fapi/v1/forceOrders", &[("symbol", perp.symbol.clone())])?;
    ensure(
        force_orders.status == 404,
        format!("unexpected forceOrders route status: {}", force_orders.summary()),
    )?;

    // ------------------------------------------------------------ open controlled long at max leverage
    let before_open_body = account_body(ctx, user)?;
    let insurance_before = insurance_balance(&before_open_body)?;
    let open_ticket = json!({
        "target": perp.target,
        "user_id": user,
        "side": "Buy",
        "type": "Market",
        "tif": "IOC",
        "volume": "0.0004",
        "volume_unit": "base",
        "leverage": leverage,
        "maker_fee_rate": "0",
        "taker_fee_rate": "0",
        "client_order_id": ctx.client_id("per07-open"),
        "wait_ms": 0,
    });
    let open_result = place_native_settle(
        &mut ctx.client,
        &open_ticket,
        &["filled"],
        order_timeout,
        poll_interval,
        "per07 open long",
    )?;
    let open_seq = open_result.sequence()?;
    let opened_body = account_body(ctx, user)?;
    let opened = parse_perp_account(&opened_body)?;
    let opened_pos = position_row(&opened_body)?;
    ensure(
        opened.size == Decimal::from_str_exact("0.0004").unwrap()
            && opened.margin > Decimal::ZERO,
        format!("opened liquidation position mismatch: {opened:?}"),
    )?;
    let entry = opened.entry_price;
    let mark_low = parse_decimal_str(&decimal_text((entry / Decimal::from(2)).trunc_with_scale(2)), "mark low")?;
    let mark_low_text = decimal_text(mark_low);
    let position_seq = opened_pos
        .get("updated_seq")
        .and_then(Value::as_u64)
        .ok_or_else(|| Failure::new("opened position missing updated_seq"))?;
    let decision_one = decision_id(101);

    // ------------------------------------------------------------ partial liquidation (0.0002)
    let output = liquidate(ctx, decision_one, user, position_seq, "0.0002", &mark_low_text)?;
    ensure(output.contains("PendingSubmit") || output.contains("Filled"), "unexpected liquidation outcome")?;
    let partial_size = Decimal::from_str_exact("0.0002").unwrap();
    let old_abs = Decimal::from_str_exact("0.0004").unwrap();
    let released_one = fixed_div(fixed_mul(opened.margin, partial_size), old_abs)?;
    let expected_margin_one = opened.margin - released_one;
    let expected_realized_one = opened.realized_pnl - released_one;
    poll_until(
        "partial liquidation applied",
        order_timeout,
        poll_interval,
        || {
            let body = account_body(ctx, user)?;
            let state = parse_perp_account(&body)?;
            if state.size == partial_size
                && state.entry_price == opened.entry_price
                && state.margin == expected_margin_one
                && state.realized_pnl == expected_realized_one
                && state.held == expected_margin_one
                && state.available == opened.available
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        },
    )?;
    let after_partial_body = account_body(ctx, user)?;
    let after_partial = parse_perp_account(&after_partial_body)?;
    let insurance_after_partial = insurance_balance(&after_partial_body)?;
    ensure(
        insurance_after_partial > insurance_before,
        format!(
            "liquidation surplus did not credit insurance: before={insurance_before} after={insurance_after_partial}"
        ),
    )?;
    let surplus_one = insurance_after_partial - insurance_before;
    ensure(
        surplus_one > Decimal::ZERO && surplus_one <= released_one + opened.margin,
        format!("liquidation surplus out of range: {surplus_one} (released {released_one})"),
    )?;
    let partial_pos = position_row(&after_partial_body)?;
    ensure(
        partial_pos.get("size").and_then(Value::as_str) == Some("0.0002")
            && partial_pos.get("state").and_then(Value::as_str) == Some("Open"),
        format!("partial liquidation position view mismatch: {partial_pos}"),
    )?;
    let risk_response = ctx.client.get(
        "/fapi/v1/positionRisk",
        &[
            ("symbol", perp.symbol.clone()),
            ("userId", user.to_string()),
        ],
    )?;
    let risk_rows = require_json_array(&risk_response, Some(200))?;
    ensure(
        risk_rows.iter().any(|row| {
            row.get("positionAmt").and_then(Value::as_str) == Some("0.0002")
        }),
        format!("positionRisk did not project partial liquidation: {risk_rows:?}"),
    )?;

    // Duplicate decision is idempotent (no further economic effect).
    let duplicate = liquidate(ctx, decision_one, user, position_seq, "0.0002", &mark_low_text)?;
    ensure(
        duplicate.contains("Filled") || duplicate.contains("Liquidation"),
        "duplicate liquidation did not return existing decision",
    )?;
    let after_duplicate_body = account_body(ctx, user)?;
    ensure(
        parse_perp_account(&after_duplicate_body)? == after_partial
            && insurance_balance(&after_duplicate_body)? == insurance_after_partial,
        "duplicate liquidation mutated state",
    )?;

    // ------------------------------------------------------------ full liquidation of remainder
    let position_seq_two = partial_pos
        .get("updated_seq")
        .and_then(Value::as_u64)
        .ok_or_else(|| Failure::new("partial position missing updated_seq"))?;
    let decision_two = decision_id(202);
    let _ = liquidate(
        ctx,
        decision_two,
        user,
        position_seq_two,
        "0.0002",
        &mark_low_text,
    )?;
    poll_until(
        "full liquidation applied",
        order_timeout,
        poll_interval,
        || {
            let body = account_body(ctx, user)?;
            let state = parse_perp_account(&body)?;
            if state.size.is_zero()
                && state.entry_price.is_zero()
                && state.margin.is_zero()
                && state.held.is_zero()
                && state.realized_pnl == expected_realized_one - expected_margin_one
                && state.available == opened.available
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        },
    )?;
    let final_body = account_body(ctx, user)?;
    let final_state = parse_perp_account(&final_body)?;
    let insurance_after = insurance_balance(&final_body)?;
    ensure(
        insurance_after > insurance_after_partial,
        "second liquidation did not add insurance surplus",
    )?;
    let total_surplus = insurance_after - insurance_before;
    ensure(
        total_surplus > surplus_one
            && total_surplus <= released_one + expected_margin_one + opened.margin,
        "total liquidation surplus out of range",
    )?;

    // Liquidation orders carry generated seq- ids in allOrders; userTrades fills
    // for them have an empty clientOrderId and are linked only by orderId.
    let all_response = ctx.client.get(
        "/fapi/v1/allOrders",
        &[
            ("symbol", perp.symbol.clone()),
            ("userId", user.to_string()),
            ("limit", "20".into()),
        ],
    )?;
    let all_rows = require_json_array(&all_response, Some(200))?;
    let liquidation_orders: Vec<u64> = all_rows
        .iter()
        .filter(|row| {
            row.get("orderId")
                .and_then(Value::as_u64)
                .is_some_and(|id| id > open_seq)
                && row
                    .get("clientOrderId")
                    .and_then(Value::as_str)
                    .is_some_and(|cid| cid.starts_with("seq-"))
                && row.get("type").and_then(Value::as_str) == Some("LIMIT")
                && row.get("status").and_then(Value::as_str) == Some("FILLED")
        })
        .filter_map(|row| row.get("orderId").and_then(Value::as_u64))
        .collect();
    ensure(
        liquidation_orders.len() >= 2,
        format!("liquidation orders missing from allOrders: {all_rows:?}"),
    )?;
    let trades_response = ctx.client.get(
        "/fapi/v1/userTrades",
        &[
            ("symbol", perp.symbol.clone()),
            ("userId", user.to_string()),
            ("limit", "1000".into()),
        ],
    )?;
    let trade_rows = require_json_array(&trades_response, Some(200))?;
    for order_id in &liquidation_orders {
        let fills: Vec<&Value> = trade_rows
            .iter()
            .filter(|row| row.get("orderId").and_then(Value::as_u64) == Some(*order_id))
            .collect();
        ensure(
            !fills.is_empty(),
            format!("liquidation order {order_id} missing from userTrades"),
        )?;
        let mut qty_total = Decimal::ZERO;
        for fill in fills {
            ensure(
                fill.get("clientOrderId").and_then(Value::as_str) == Some("")
                    && fill.get("side").and_then(Value::as_str) == Some("SELL"),
                format!("liquidation fill projection mismatch for {order_id}: {fill}"),
            )?;
            qty_total += value_decimal(fill, "qty")?;
        }
        ensure(
            qty_total == Decimal::from_str_exact("0.0002").unwrap(),
            format!("liquidation fill qty mismatch for {order_id}: {qty_total}"),
        )?;
    }
    ensure(
        final_state.liquidation_price.is_zero() || final_state.size.is_zero(),
        "final liquidated position not flat",
    )?;
    let open = fetch_open_orders(&mut ctx.client, "/fapi/v1/openOrders", &perp.symbol, user)?;
    ensure(
        open.iter().all(|row| {
            !row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_some_and(|cid| cid.contains(prefix))
        }),
        "PER-07 left open orders",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insurance_and_position_parsers_work() {
        let body = json!({
            "risk": {"insurance": {"pool": 1, "balance": "0.25"}},
            "positions": [{"position": {"size": "0", "updated_seq": 9}}]
        });
        assert_eq!(insurance_balance(&body).unwrap(), Decimal::from_str_exact("0.25").unwrap());
        assert_eq!(
            position_row(&body).unwrap().get("updated_seq").and_then(Value::as_u64),
            Some(9)
        );
        assert!(insurance_balance(&json!({})).is_err());
        assert!(position_row(&json!({"positions": []})).is_err());
        assert!(decision_id(1) > 0);
    }

    #[test]
    fn fixed_helpers_truncate_and_reject_zero() {
        assert_eq!(
            fixed_mul(Decimal::from_str_exact("0.9656604").unwrap(), Decimal::from_str_exact("0.5").unwrap()),
            Decimal::from_str_exact("0.4828302").unwrap()
        );
        assert_eq!(fixed_div(Decimal::from(1), Decimal::from(3)).unwrap(), Decimal::from_str_exact("0.333333333333333333").unwrap());
        assert!(fixed_div(Decimal::from(1), Decimal::ZERO).is_err());
    }
}
