// API-DLV-03: Delivery mark-trigger conditionals, holds, cancels and validation gates.

use std::time::Duration;

use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::assertions::{
    Failure, TestResult, ensure, expect_legacy_error, poll_until, require_json_object,
    require_status,
};
use crate::delivery::{
    cancel_conditional, cleanup_delivery, conditionals, deposit_collateral, mark,
    shared_account_state, ticket, wait_order_status, withdraw_all_collateral,
};
use crate::fixtures::isolation_user;
use crate::flows::{place_native, value_decimal};
use crate::oracle::{
    decimal_text, delivery_fee_base, delivery_initial_margin, floor_multiple,
    parse_decimal_str,
};
use crate::stack::TestContext;
use crate::trading::{PerpAccountState, merge_fields, place_native_settle};

pub const CASE_ID: &str = "API-DLV-03";
pub const CASE_NAME: &str = "Conditional orders";
pub const SUITE: &str = "delivery";
pub const DESCRIPTION: &str =
    "Delivery mark-trigger limit/market TP/SL placement, listing, get, duplicate/conflict, exact non-reduce and fee-only reduce-only holds, cancel release, mark-health/band and trigger validation rejects, coexisting pending reduce-only TP/SL, crossed-trigger worker gap pin, and cleanup to flat.";

fn mark_price(ctx: &mut TestContext, symbol: &str) -> TestResult<Decimal> {
    let value = mark(&mut ctx.client, symbol)?;
    ensure(
        value.get("healthy").and_then(Value::as_bool) == Some(true)
            && value.get("live").and_then(Value::as_bool) == Some(true),
        format!("delivery mark not live/healthy: {value}"),
    )?;
    let price = value_decimal(&value, "mark")?;
    ensure(price > Decimal::ZERO, "delivery mark must be positive")?;
    Ok(price)
}

#[allow(clippy::too_many_arguments)]
fn conditional_ticket(
    target: &str,
    user: u64,
    side: &str,
    order_type: &str,
    price: Decimal,
    volume: &str,
    trigger_price: Decimal,
    trigger_kind: &str,
    reduce_only: bool,
    leverage: u32,
    client_id: &str,
) -> Value {
    json!({
        "target": target,
        "user_id": user,
        "side": side,
        "type": order_type,
        "price": decimal_text(price),
        "volume": volume,
        "trigger_price": decimal_text(trigger_price),
        "trigger_kind": trigger_kind,
        "reduce_only": reduce_only,
        "leverage": leverage,
        "maker_fee_rate": "0.0002",
        "taker_fee_rate": "0.0005",
        "client_order_id": client_id,
    })
}

fn place_conditional(ctx: &mut TestContext, payload: &Value) -> TestResult<(u16, Value)> {
    let response = ctx
        .client
        .post_json("/api/v1/perp/conditional", payload, true)?;
    let status = response.status;
    let body = if response.is_json() {
        response.body.clone()
    } else {
        Value::String(response.text())
    };
    Ok((status, body))
}

fn wait_account(
    ctx: &mut TestContext,
    target: &str,
    user: u64,
    expected: &PerpAccountState,
    timeout: Duration,
    interval: Duration,
    label: &str,
) -> TestResult<()> {
    poll_until(label, timeout, interval, || {
        let state = shared_account_state(&mut ctx.client, target, user)?;
        if state == *expected {
            Ok(Some(()))
        } else {
            Ok(None)
        }
    })
    .map_err(|error| Failure::new(format!("{label}: expected {expected:?}; {error}")))
}

fn wait_open_long(
    ctx: &mut TestContext,
    target: &str,
    user: u64,
    expected_size: Decimal,
    timeout: Duration,
    interval: Duration,
    label: &str,
) -> TestResult<PerpAccountState> {
    poll_until(label, timeout, interval, || {
        let state = shared_account_state(&mut ctx.client, target, user)?;
        if state.size == expected_size && state.held == state.margin && state.margin > Decimal::ZERO
        {
            Ok(Some(state))
        } else {
            Ok(None)
        }
    })
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let user = ctx.user("perp_maker")?;
    let _other = isolation_user(ctx, &[("BTC", "100")])?;
    let profile = ctx.profile.symbols.delivery.clone();
    let target = profile.target.as_str();
    let symbol = profile.symbol.as_str();
    let tick = parse_decimal_str(&profile.price_tick, "delivery tick")?;
    let multiplier = parse_decimal_str(&profile.multiplier, "delivery multiplier")?;
    let leverage = 5u32;
    let taker_rate = parse_decimal_str(&profile.taker_fee_rate, "taker fee")?;
    let prefix = "-dlv03-";

    cleanup_delivery(
        ctx,
        target,
        symbol,
        user,
        prefix,
        order_timeout,
        poll_interval,
    )?;
    let _ = withdraw_all_collateral(
        ctx,
        user,
        &profile.symbol,
        target,
        order_timeout,
        poll_interval,
    )?;
    for gap in [
        "delivery-conditional-trigger-worker-missing",
        "delivery-mark-health-outage-fixture-required",
    ] {
        ensure(
            ctx.manifest.known_gaps.iter().any(|entry| entry.id == gap),
            format!("manifest missing pinned gap {gap}"),
        )?;
    }

    deposit_collateral(ctx, user, &profile.symbol, "0.02", "dlv03-deposit")?;
    let baseline = shared_account_state(&mut ctx.client, target, user)?;
    ensure(
        baseline.available == Decimal::from_str_exact("0.02").unwrap()
            && baseline.held.is_zero()
            && baseline.size.is_zero(),
        format!("delivery conditional baseline mismatch: {baseline:?}"),
    )?;
    let mark_now = mark_price(ctx, symbol)?;
    let pending_price = floor_multiple(
        mark_now * Decimal::from_str_exact("0.99").unwrap(),
        tick,
    )?;
    let trigger_above = floor_multiple(
        mark_now * Decimal::from_str_exact("1.03").unwrap(),
        tick,
    )?;
    let hold = delivery_initial_margin(Decimal::ONE, multiplier, pending_price, leverage)?
        + delivery_fee_base(Decimal::ONE, multiplier, pending_price, taker_rate)?;

    // ------------------------------------------------------------ pending non-reduce conditional
    let pending_cid = ctx.client_id("dlv03-pending");
    let pending_ticket = conditional_ticket(
        target,
        user,
        "Buy",
        "Limit",
        pending_price,
        "1",
        trigger_above,
        "stop_loss",
        false,
        leverage,
        &pending_cid,
    );
    let (status, body) = place_conditional(ctx, &pending_ticket)?;
    ensure(
        status == 202
            && body.get("order_id").and_then(Value::as_str).is_some()
            && body.get("state").and_then(Value::as_str) == Some("pending"),
        format!("delivery conditional placement mismatch: {status} {body}"),
    )?;
    let pending_id = body["order_id"]
        .as_str()
        .ok_or_else(|| Failure::new("delivery conditional missing order_id"))?
        .to_string();
    let expected_pending_hold = PerpAccountState {
        available: baseline.available - hold,
        held: baseline.held + hold,
        ..baseline
    };
    wait_account(
        ctx,
        target,
        user,
        &expected_pending_hold,
        order_timeout,
        poll_interval,
        "delivery conditional hold",
    )?;
    let (dup_status, dup_body) = place_conditional(ctx, &pending_ticket)?;
    ensure(
        dup_status == 202
            && dup_body.get("order_id").and_then(Value::as_str) == Some(pending_id.as_str()),
        format!("delivery conditional duplicate mismatch: {dup_status} {dup_body}"),
    )?;
    let mut changed = pending_ticket.clone();
    changed["volume"] = json!("2");
    let (conflict_status, conflict_body) = place_conditional(ctx, &changed)?;
    ensure(
        conflict_status == 409
            && conflict_body.get("kind").and_then(Value::as_str) == Some("delivery_conflict"),
        format!("delivery conditional conflict mismatch: {conflict_status} {conflict_body}"),
    )?;
    let fetched = crate::delivery::conditional(&mut ctx.client, target, &pending_id)?;
    ensure(
        fetched.get("id").and_then(Value::as_str) == Some(pending_id.as_str())
            && fetched.get("state").and_then(Value::as_str) == Some("pending")
            && fetched.get("side").and_then(Value::as_str) == Some("buy")
            && fetched.get("order_type").and_then(Value::as_str) == Some("limit")
            && fetched.get("trigger_source").and_then(Value::as_str) == Some("mark")
            && fetched.get("trigger_kind").and_then(Value::as_str) == Some("stop_loss")
            && fetched.get("reduce_only").and_then(Value::as_bool) == Some(false),
        format!("delivery conditional get mismatch: {fetched}"),
    )?;
    ensure(
        conditionals(&mut ctx.client, target, user)?
            .iter()
            .any(|row| row.get("id").and_then(Value::as_str) == Some(pending_id.as_str())),
        "delivery conditional list missing pending id",
    )?;

    // Validation and band gates leave the account untouched.
    let rejection_cases: Vec<(&str, Value, u16, &str, &str)> = vec![
        (
            "out-of-band",
            merge_fields(
                &pending_ticket,
                &[
                    ("price", json!(decimal_text(floor_multiple(mark_now * Decimal::from_str_exact("1.10").unwrap(), tick)?))),
                    ("client_order_id", json!(ctx.client_id("dlv03-oob"))),
                ],
            ),
            400,
            "delivery_price_band",
            "outside the 500 bps band",
        ),
        (
            "bad-trigger-kind",
            merge_fields(
                &pending_ticket,
                &[
                    ("trigger_kind", json!("bogus")),
                    ("client_order_id", json!(ctx.client_id("dlv03-bad-kind"))),
                ],
            ),
            400,
            "bad_request",
            "invalid trigger kind",
        ),
        (
            "zero-trigger",
            merge_fields(
                &pending_ticket,
                &[
                    ("trigger_price", json!("0")),
                    ("client_order_id", json!(ctx.client_id("dlv03-zero-trigger"))),
                ],
            ),
            400,
            "bad_request",
            "conditional trigger price must be positive",
        ),
        (
            "fractional-volume",
            merge_fields(
                &pending_ticket,
                &[
                    ("volume", json!("1.5")),
                    ("client_order_id", json!(ctx.client_id("dlv03-frac"))),
                ],
            ),
            400,
            "bad_request",
            "quantity step",
        ),
        (
            "leverage-cap",
            merge_fields(
                &pending_ticket,
                &[
                    ("leverage", json!(profile.max_leverage + 1)),
                    ("client_order_id", json!(ctx.client_id("dlv03-lev"))),
                ],
            ),
            400,
            "bad_request",
            "delivery leverage must be between",
        ),
    ];
    for (label, payload, status, kind, message) in rejection_cases {
        let response = ctx
            .client
            .post_json("/api/v1/perp/conditional", &payload, true)?;
        let code = if kind == "delivery_price_band" {
            -1013
        } else {
            -1100
        };
        expect_legacy_error(&response, status, code, kind, Some(message))?;
        ensure(
            shared_account_state(&mut ctx.client, target, user)? == expected_pending_hold,
            format!("delivery conditional rejection {label} mutated account"),
        )?;
    }
    // Pinned gap: the delivery ledger validates reduce-only reservations on
    // ordinary placements but not on conditional placement while flat; the
    // conditional is accepted with only a fee reserve and would fail at trigger.
    ensure(
        ctx.manifest
            .known_gaps
            .iter()
            .any(|entry| entry.id == "delivery-conditional-reduce-only-not-validated-at-placement"),
        "manifest missing conditional reduce-only placement gap",
    )?;
    let flat_reduce = conditional_ticket(
        target,
        user,
        "Sell",
        "Limit",
        pending_price,
        "1",
        trigger_above,
        "take_profit",
        true,
        leverage,
        &ctx.client_id("dlv03-reduce-flat"),
    );
    let (flat_status, flat_body) = place_conditional(ctx, &flat_reduce)?;
    ensure(
        flat_status == 202
            && flat_body.get("state").and_then(Value::as_str) == Some("pending"),
        format!("delivery flat reduce-only conditional acceptance changed: {flat_status} {flat_body}"),
    )?;
    let flat_id = flat_body["order_id"]
        .as_str()
        .ok_or_else(|| Failure::new("delivery flat reduce-only conditional missing order_id"))?
        .to_string();
    let flat_reserve = delivery_fee_base(Decimal::ONE, multiplier, pending_price, taker_rate)?;
    let expected_with_flat = PerpAccountState {
        available: expected_pending_hold.available - flat_reserve,
        held: expected_pending_hold.held + flat_reserve,
        ..expected_pending_hold
    };
    wait_account(
        ctx,
        target,
        user,
        &expected_with_flat,
        order_timeout,
        poll_interval,
        "delivery flat reduce-only conditional fee hold",
    )?;
    let _ = cancel_conditional(&mut ctx.client, target, user, &flat_id)?;
    wait_account(
        ctx,
        target,
        user,
        &expected_pending_hold,
        order_timeout,
        poll_interval,
        "delivery flat reduce-only conditional cancel release",
    )?;

    let cancelled = cancel_conditional(&mut ctx.client, target, user, &pending_id)?;
    ensure(
        cancelled.get("state").and_then(Value::as_str) == Some("cancelled"),
        format!("delivery conditional cancel mismatch: {cancelled}"),
    )?;
    wait_account(
        ctx,
        target,
        user,
        &baseline,
        order_timeout,
        poll_interval,
        "delivery conditional cancel releases hold",
    )?;

    // ------------------------------------------------------------ open long 2 + pending reduce-only TP/SL
    let open_cid = ctx.client_id("dlv03-open-long");
    let open_ticket = ticket(
        target,
        user,
        "Buy",
        "Market",
        "IOC",
        None,
        "2",
        leverage,
        false,
        &open_cid,
    );
    let _ = place_native_settle(
        &mut ctx.client,
        &open_ticket,
        &["open", "filled"],
        order_timeout,
        poll_interval,
        "delivery conditional long open",
    )?;
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        user,
        &open_cid,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "delivery conditional long filled",
    )?;
    let after_open = wait_open_long(
        ctx,
        target,
        user,
        Decimal::from(2),
        order_timeout,
        poll_interval,
        "delivery conditional long position",
    )?;
    let fresh_mark = mark_price(ctx, symbol)?;
    let tp_price = floor_multiple(
        fresh_mark * Decimal::from_str_exact("1.01").unwrap(),
        tick,
    )?;
    let tp_trigger = floor_multiple(
        fresh_mark * Decimal::from_str_exact("1.03").unwrap(),
        tick,
    )?;
    let sl_ref = floor_multiple(
        fresh_mark * Decimal::from_str_exact("0.99").unwrap(),
        tick,
    )?;
    let sl_trigger = floor_multiple(
        fresh_mark * Decimal::from_str_exact("0.97").unwrap(),
        tick,
    )?;
    let tp_reserve = delivery_fee_base(Decimal::ONE, multiplier, tp_price, taker_rate)?;
    let sl_reserve = delivery_fee_base(Decimal::ONE, multiplier, sl_ref, taker_rate)?;
    let tp_ticket = conditional_ticket(
        target,
        user,
        "Sell",
        "Limit",
        tp_price,
        "1",
        tp_trigger,
        "take_profit",
        true,
        leverage,
        &ctx.client_id("dlv03-tp"),
    );
    let (tp_status, tp_body) = place_conditional(ctx, &tp_ticket)?;
    ensure(
        tp_status == 202 && tp_body.get("state").and_then(Value::as_str) == Some("pending"),
        format!("delivery pending TP failed: {tp_status} {tp_body}"),
    )?;
    let tp_id = tp_body["order_id"]
        .as_str()
        .ok_or_else(|| Failure::new("delivery pending TP missing order_id"))?
        .to_string();
    let sl_ticket = conditional_ticket(
        target,
        user,
        "Sell",
        "Market",
        sl_ref,
        "1",
        sl_trigger,
        "stop_loss",
        true,
        leverage,
        &ctx.client_id("dlv03-sl"),
    );
    let (sl_status, sl_body) = place_conditional(ctx, &sl_ticket)?;
    ensure(
        sl_status == 202 && sl_body.get("state").and_then(Value::as_str) == Some("pending"),
        format!("delivery pending SL failed: {sl_status} {sl_body}"),
    )?;
    let sl_id = sl_body["order_id"]
        .as_str()
        .ok_or_else(|| Failure::new("delivery pending SL missing order_id"))?
        .to_string();
    let expected_two_holds = PerpAccountState {
        available: after_open.available - tp_reserve - sl_reserve,
        held: after_open.held + tp_reserve + sl_reserve,
        ..after_open
    };
    wait_account(
        ctx,
        target,
        user,
        &expected_two_holds,
        order_timeout,
        poll_interval,
        "delivery reduce-only conditional holds",
    )?;
    let listed = conditionals(&mut ctx.client, target, user)?;
    ensure(
        listed.iter().any(|row| {
            row.get("id").and_then(Value::as_str) == Some(tp_id.as_str())
                && row.get("order_type").and_then(Value::as_str) == Some("limit")
                && row.get("reduce_only").and_then(Value::as_bool) == Some(true)
        }) && listed.iter().any(|row| {
            row.get("id").and_then(Value::as_str) == Some(sl_id.as_str())
                && row.get("order_type").and_then(Value::as_str) == Some("market")
                && row.get("reduce_only").and_then(Value::as_bool) == Some(true)
                && row.get("trigger_kind").and_then(Value::as_str) == Some("stop_loss")
        }),
        format!("delivery reduce-only conditionals missing from list: {listed:?}"),
    )?;
    for id in [&tp_id, &sl_id] {
        let row = cancel_conditional(&mut ctx.client, target, user, id)?;
        ensure(
            row.get("state").and_then(Value::as_str) == Some("cancelled"),
            format!("delivery reduce-only conditional cancel mismatch: {row}"),
        )?;
    }
    wait_account(
        ctx,
        target,
        user,
        &after_open,
        order_timeout,
        poll_interval,
        "delivery reduce-only conditionals release holds",
    )?;

    // Pinned gap: crossed delivery conditionals stay pending because no worker
    // sweeps delivery conditionals (perp-mark only triggers perp conditionals).
    let crossed_ticket = conditional_ticket(
        target,
        user,
        "Buy",
        "Limit",
        pending_price,
        "1",
        floor_multiple(
            fresh_mark * Decimal::from_str_exact("0.97").unwrap(),
            tick,
        )?,
        "stop_loss",
        false,
        leverage,
        &ctx.client_id("dlv03-crossed"),
    );
    let (crossed_status, crossed_body) = place_conditional(ctx, &crossed_ticket)?;
    ensure(
        crossed_status == 202 && crossed_body.get("state").and_then(Value::as_str) == Some("pending"),
        format!("delivery crossed conditional placement mismatch: {crossed_status} {crossed_body}"),
    )?;
    let crossed_id = crossed_body["order_id"]
        .as_str()
        .ok_or_else(|| Failure::new("delivery crossed conditional missing order_id"))?
        .to_string();
    std::thread::sleep(Duration::from_millis(600));
    let crossed_view = crate::delivery::conditional(&mut ctx.client, target, &crossed_id)?;
    ensure(
        crossed_view.get("state").and_then(Value::as_str) == Some("pending")
            && ctx
                .manifest
                .known_gaps
                .iter()
                .any(|entry| entry.id == "delivery-conditional-trigger-worker-missing"),
        format!("delivery conditional trigger worker gap changed: {crossed_view}"),
    )?;
    let _ = cancel_conditional(&mut ctx.client, target, user, &crossed_id)?;

    // Close the long and leave flat with zero delivery collateral.
    let close_cid = ctx.client_id("dlv03-close-long");
    let close_ticket = ticket(
        target,
        user,
        "Sell",
        "Market",
        "IOC",
        None,
        "2",
        leverage,
        true,
        &close_cid,
    );
    let _ = place_native_settle(
        &mut ctx.client,
        &close_ticket,
        &["open", "filled"],
        order_timeout,
        poll_interval,
        "delivery conditional long close",
    )?;
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        user,
        &close_cid,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "delivery conditional long close filled",
    )?;
    poll_until(
        "delivery conditional flat",
        order_timeout,
        poll_interval,
        || {
            let state = shared_account_state(&mut ctx.client, target, user)?;
            if state.size.is_zero() && state.held.is_zero() && state.margin.is_zero() {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        },
    )?;
    let _ = withdraw_all_collateral(
        ctx,
        user,
        &profile.symbol,
        target,
        order_timeout,
        poll_interval,
    )?;
    let open = crate::trading::fetch_open_orders(&mut ctx.client, "/fapi/v1/openOrders", symbol, user)?;
    ensure(
        open.is_empty(),
        format!("PER/DLV-03 left open orders: {open:?}"),
    )?;
    let _ = place_native;
    let _ = require_json_object;
    let _ = require_status;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oracle::parse_decimal_str;

    #[test]
    fn ticket_builder_formats_exact_decimals() {
        let ticket = conditional_ticket(
            "btcusd-270326",
            7,
            "Sell",
            "Market",
            parse_decimal_str("48000.1", "p").unwrap(),
            "1",
            parse_decimal_str("47000.1", "t").unwrap(),
            "stop_loss",
            true,
            5,
            "cid",
        );
        assert_eq!(ticket["price"], "48000.1");
        assert_eq!(ticket["trigger_price"], "47000.1");
        assert_eq!(ticket["reduce_only"], true);
        assert_eq!(ticket["type"], "Market");
    }
}
