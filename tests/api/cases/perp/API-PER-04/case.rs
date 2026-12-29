// API-PER-04: Perp mark-trigger conditional orders.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::assertions::{
    Failure, TestResult, ensure, expect_legacy_error, poll_until, require_json_array,
    require_json_object,
};
use crate::flows::value_decimal;
use crate::oracle::{decimal_text, floor_multiple, parse_decimal_str};
use crate::stack::TestContext;
use crate::trading::{
    cleanup_open_orders_with_prefix, fetch_depth, fetch_open_orders, parse_perp_account,
    place_native_settle,
};

pub const CASE_ID: &str = "API-PER-04";
pub const CASE_NAME: &str = "Mark-trigger TP/SL conditionals";
pub const SUITE: &str = "perp";
pub const DESCRIPTION: &str =
    "Conditional placement/list/get/duplicate/conflict/cancel and hold release, price-band/validation rejects, pending reduce-only TP+SL coexistence, mark-crossed trigger into a resting reduce-only child, sibling reduce-only over-close rejection, and cleanup to flat.";

fn account(ctx: &mut TestContext, user: u64) -> TestResult<crate::trading::PerpAccountState> {
    let target = ctx.profile.symbols.perp.target.clone();
    let response = ctx.client.get(
        "/api/v1/perp/account",
        &[("target", target), ("user_id", user.to_string())],
    )?;
    let body = require_json_object(&response, Some(200))?.clone();
    parse_perp_account(&Value::Object(body))
}

fn mark_price(ctx: &mut TestContext, symbol: &str) -> TestResult<Decimal> {
    let response = ctx
        .client
        .get("/fapi/v1/premiumIndex", &[("symbol", symbol.to_string())])?;
    let body = require_json_object(&response, Some(200))?.clone();
    let value = Value::Object(body);
    ensure(
        value.get("healthy").and_then(Value::as_bool) == Some(true),
        format!("live perp mark is not healthy: {value}"),
    )?;
    value_decimal(&value, "markPrice")
}

fn list_conditionals(ctx: &mut TestContext, user: u64) -> TestResult<Vec<Value>> {
    let target = ctx.profile.symbols.perp.target.clone();
    let response = ctx.client.get(
        "/api/v1/perp/conditionals",
        &[
            ("target", target),
            ("user_id", user.to_string()),
            ("limit", "256".into()),
        ],
    )?;
    Ok(require_json_array(&response, Some(200))?.clone())
}

fn cancel_pending_conditionals(ctx: &mut TestContext, user: u64) -> TestResult<()> {
    let target = ctx.profile.symbols.perp.target.clone();
    for row in list_conditionals(ctx, user)? {
        if row.get("state").and_then(Value::as_str) == Some("pending")
            && let Some(id) = row.get("id").and_then(Value::as_str)
        {
            let path = format!(
                "/api/v1/perp/conditionals/{id}/cancel?target={target}&user_id={user}"
            );
            let _ = ctx.client.post_json(&path, &json!({}), true)?;
        }
    }
    Ok(())
}

fn cancel_conditional(
    ctx: &mut TestContext,
    target: &str,
    user: u64,
    id: &str,
) -> TestResult<Value> {
    let path = format!("/api/v1/perp/conditionals/{id}/cancel?target={target}&user_id={user}");
    let response = ctx.client.post_json(&path, &json!({}), true)?;
    let body = require_json_object(&response, Some(200))?.clone();
    Ok(Value::Object(body))
}

#[allow(clippy::too_many_arguments)]
fn conditional_ticket(
    target: &str,
    user: u64,
    side: &str,
    order_type: &str,
    price: &str,
    volume: &str,
    trigger_price: &str,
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
        "price": price,
        "volume": volume,
        "trigger_price": trigger_price,
        "trigger_kind": trigger_kind,
        "reduce_only": reduce_only,
        "leverage": leverage,
        "maker_fee_rate": "0",
        "taker_fee_rate": "0",
        "client_order_id": client_id,
    })
}

fn place_conditional(ctx: &mut TestContext, ticket: &Value) -> TestResult<(u16, Value)> {
    let response = ctx
        .client
        .post_json("/api/v1/perp/conditional", ticket, true)?;
    let status = response.status;
    let body = if response.is_json() {
        response.body.clone()
    } else {
        Value::String(response.text())
    };
    Ok((status, body))
}

fn flatten(ctx: &mut TestContext, user: u64, timeout: Duration, interval: Duration) -> TestResult<()> {
    let perp = ctx.profile.symbols.perp.target.clone();
    let current = account(ctx, user)?;
    if !current.size.is_zero() {
        let side = if current.size > Decimal::ZERO { "Sell" } else { "Buy" };
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let ticket = json!({
            "target": perp,
            "user_id": user,
            "side": side,
            "type": "Market",
            "tif": "IOC",
            "volume": decimal_text(current.size.abs()),
            "volume_unit": "base",
            "leverage": 5,
            "reduce_only": true,
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": ctx.client_id(&format!("per04-flatten-{stamp}")),
            "wait_ms": 0,
        });
        let _ = place_native_settle(
            &mut ctx.client,
            &ticket,
            &["filled"],
            timeout,
            interval,
            "flatten perp position",
        )?;
    }
    poll_until(
        "perp flat",
        timeout,
        interval,
        || {
            let state = account(ctx, user)?;
            if state.size.is_zero() && state.held.is_zero() {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        },
    )?;
    Ok(())
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let user = ctx.user("perp_taker")?;
    let perp = ctx.profile.symbols.perp.clone();
    let tick = parse_decimal_str(&perp.price_tick, "perp tick")?;
    let leverage = perp.default_test_leverage;
    let prefix = "-per04-";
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
    cancel_pending_conditionals(ctx, user)?;
    flatten(ctx, user, order_timeout, poll_interval)?;

    // Open a controlled long position for reduce-only conditional tests.
    let open_ticket = json!({
        "target": perp.target,
        "user_id": user,
        "side": "Buy",
        "type": "Market",
        "tif": "IOC",
        "volume": "0.0006",
        "volume_unit": "base",
        "leverage": leverage,
        "maker_fee_rate": "0",
        "taker_fee_rate": "0",
        "client_order_id": ctx.client_id("per04-open-long"),
        "wait_ms": 0,
    });
    let _ = place_native_settle(
        &mut ctx.client,
        &open_ticket,
        &["filled"],
        order_timeout,
        poll_interval,
        "conditional test long open",
    )?;
    let long_state = account(ctx, user)?;
    ensure(
        long_state.size == Decimal::from_str_exact("0.0006").unwrap(),
        format!("conditional long open mismatch: {long_state:?}"),
    )?;

    let mark = mark_price(ctx, &perp.symbol)?;
    let mark_floor = floor_multiple(mark, tick)?;
    let mark_text = decimal_text(mark_floor);

    // ------------------------------------------------------------ pending non-reduce conditional + hold
    let before_cond = account(ctx, user)?;
    let pending_trigger = decimal_text(floor_multiple(mark + Decimal::from(50_000), tick)?);
    let pending_cid = ctx.client_id("per04-pending");
    let pending_ticket = conditional_ticket(
        &perp.target,
        user,
        "Buy",
        "Limit",
        &mark_text,
        "0.0001",
        &pending_trigger,
        "stop_loss",
        false,
        leverage,
        &pending_cid,
    );
    let (status, body) = place_conditional(ctx, &pending_ticket)?;
    ensure(
        status == 202 && body.get("order_id").and_then(Value::as_str).is_some(),
        format!("conditional placement mismatch: {status} {body}"),
    )?;
    let pending_id = body["order_id"]
        .as_str()
        .ok_or_else(|| Failure::new("conditional missing order_id"))?
        .to_string();
    let (dup_status, dup_body) = place_conditional(ctx, &pending_ticket)?;
    ensure(
        dup_status == 202 && dup_body.get("order_id").and_then(Value::as_str) == Some(pending_id.as_str()),
        format!("conditional duplicate mismatch: {dup_status} {dup_body}"),
    )?;
    let get_response = ctx.client.get(
        &format!("/api/v1/perp/conditionals/{pending_id}"),
        &[("target", perp.target.clone())],
    )?;
    let get_body = require_json_object(&get_response, Some(200))?.clone();
    ensure(
        get_body.get("id").and_then(Value::as_str) == Some(pending_id.as_str())
            && get_body.get("state").and_then(Value::as_str) == Some("pending")
            && get_body.get("trigger_source").and_then(Value::as_str) == Some("mark")
            && get_body.get("trigger_kind").and_then(Value::as_str) == Some("stop_loss")
            && get_body.get("trigger_price").and_then(Value::as_str) == Some(pending_trigger.as_str())
            && get_body.get("order_type").and_then(Value::as_str) == Some("limit")
            && get_body.get("volume").and_then(Value::as_str) == Some("0.0001"),
        format!("conditional get mismatch: {get_body:?}"),
    )?;
    ensure(
        list_conditionals(ctx, user)?
            .iter()
            .any(|row| row.get("id").and_then(Value::as_str) == Some(pending_id.as_str())),
        "conditional list missing pending id",
    )?;
    let after_cond = account(ctx, user)?;
    ensure(
        after_cond.held > before_cond.held && after_cond.available < before_cond.available,
        format!("non-reduce conditional did not reserve hold: before={before_cond:?} after={after_cond:?}"),
    )?;
    let mut changed = pending_ticket.clone();
    changed["volume"] = json!("0.0002");
    let (conflict_status, conflict_body) = place_conditional(ctx, &changed)?;
    ensure(
        conflict_status == 409
            && conflict_body.get("kind").and_then(Value::as_str) == Some("perp_conflict"),
        format!("conditional conflict mismatch: {conflict_status} {conflict_body}"),
    )?;
    let cancelled = cancel_conditional(ctx, &perp.target, user, &pending_id)?;
    ensure(
        cancelled.get("state").and_then(Value::as_str) == Some("cancelled"),
        format!("conditional cancel state mismatch: {cancelled}"),
    )?;
    poll_until(
        "conditional cancel releases hold",
        order_timeout,
        poll_interval,
        || {
            if account(ctx, user)? == before_cond {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        },
    )?;

    // ------------------------------------------------------------ validation and band gates
    let before_reject = account(ctx, user)?;
    let mut out_of_band = pending_ticket.clone();
    out_of_band["price"] = json!(decimal_text(floor_multiple(mark * Decimal::from_str_exact("1.1").unwrap(), tick)?));
    let out_of_band = place_conditional(ctx, &out_of_band)?;
    ensure(
        out_of_band.0 == 400,
        format!("out-of-band conditional accepted: {:?}", out_of_band),
    )?;
    let oob_body = out_of_band.1.as_object().ok_or_else(|| Failure::new("oob body not object"))?;
    ensure(
        oob_body.get("code").and_then(Value::as_i64) == Some(-1013)
            && oob_body.get("kind").and_then(Value::as_str) == Some("perp_price_band"),
        format!("out-of-band conditional envelope mismatch: {oob_body:?}"),
    )?;
    let mut bad_kind = pending_ticket.clone();
    bad_kind["trigger_kind"] = json!("bogus");
    bad_kind["client_order_id"] = json!(ctx.client_id("per04-bad-kind"));
    let bad_kind = place_conditional(ctx, &bad_kind)?;
    ensure(bad_kind.0 == 400, "invalid trigger kind accepted")?;
    let mut zero_trigger = pending_ticket.clone();
    zero_trigger["trigger_price"] = json!("0");
    zero_trigger["client_order_id"] = json!(ctx.client_id("per04-zero-trigger"));
    let zero_trigger = place_conditional(ctx, &zero_trigger)?;
    ensure(zero_trigger.0 == 400, "zero trigger accepted")?;
    ensure(
        account(ctx, user)? == before_reject,
        "conditional validation rejects mutated account",
    )?;
    ensure(
        ctx.manifest
            .known_gaps
            .iter()
            .any(|gap| gap.id == "perp-mark-health-outage-fixture-required"),
        "manifest must pin perp mark outage fixture gap",
    )?;

    // ------------------------------------------------------------ pending reduce-only TP and SL coexist
    let tp_id = ctx.client_id("per04-tp-pending");
    let band_offset = (mark * Decimal::from_str_exact("0.04").unwrap()).max(Decimal::from(2000));
    let tp_trigger = decimal_text(floor_multiple(mark + band_offset, tick)?);
    let sl_id = ctx.client_id("per04-sl-pending");
    let sl_trigger = decimal_text(floor_multiple((mark - band_offset).max(tick), tick)?);
    let tp_price = decimal_text(floor_multiple(mark + Decimal::from(500), tick)?);
    let sl_price = decimal_text(floor_multiple(mark - Decimal::from(500), tick)?);
    let mut pending_ids = Vec::new();
    for (side, trigger, price, cid, kind) in [
        ("Sell", tp_trigger, tp_price, tp_id, "take_profit"),
        ("Sell", sl_trigger, sl_price, sl_id, "stop_loss"),
    ] {
        let ticket = conditional_ticket(
            &perp.target,
            user,
            side,
            "Limit",
            &price,
            "0.0006",
            &trigger,
            kind,
            true,
            leverage,
            &cid,
        );
        let (status, body) = place_conditional(ctx, &ticket)?;
        ensure(
            status == 202,
            format!("pending reduce-only {kind} failed: {status} {body}"),
        )?;
        pending_ids.push(body["order_id"].as_str().unwrap().to_string());
    }
    for id in &pending_ids {
        let row = cancel_conditional(ctx, &perp.target, user, id)?;
        ensure(
            row.get("state").and_then(Value::as_str) == Some("cancelled"),
            format!("pending reduce-only cancel mismatch: {row}"),
        )?;
    }

    // ------------------------------------------------------------ mark trigger -> resting child + sibling cap
    let before_trigger_orders = fetch_open_orders(&mut ctx.client, "/fapi/v1/openOrders", &perp.symbol, user)?;
    let before_trigger_ids: Vec<u64> = before_trigger_orders
        .iter()
        .filter_map(|row| row.get("orderId").and_then(Value::as_u64))
        .collect();
    let depth = fetch_depth(&mut ctx.client, "/fapi/v1/depth", &perp.symbol, 5)?;
    let best_ask = crate::oracle::parse_decimal_value(&depth["asks"][0][0], "ask")?;
    let mut child_price = floor_multiple(mark * Decimal::from_str_exact("1.10").unwrap(), tick)?;
    if child_price <= best_ask {
        child_price = floor_multiple(best_ask + tick * Decimal::from(100), tick)?;
    }
    let child_price_text = decimal_text(child_price);
    let crossed_trigger = decimal_text(floor_multiple(mark - Decimal::from(1000), tick)?);
    let trigger_cid = ctx.client_id("per04-trigger");
    let trigger_ticket = conditional_ticket(
        &perp.target,
        user,
        "Sell",
        "Limit",
        &child_price_text,
        "0.0004",
        &crossed_trigger,
        "take_profit",
        true,
        leverage,
        &trigger_cid,
    );
    let (status, trigger_body) = place_conditional(ctx, &trigger_ticket)?;
    ensure(status == 202, format!("trigger conditional failed: {status} {trigger_body}"))?;
    let trigger_id = trigger_body["order_id"]
        .as_str()
        .ok_or_else(|| Failure::new("trigger conditional missing order_id"))?
        .to_string();
    let triggered = poll_until(
        "mark-crossed conditional triggers",
        Duration::from_secs(12),
        poll_interval,
        || {
            let response = ctx.client.get(
                &format!("/api/v1/perp/conditionals/{trigger_id}"),
                &[("target", perp.target.clone())],
            )?;
            if response.status == 200
                && response.is_json()
                && response.body.get("state").and_then(Value::as_str) == Some("triggered")
            {
                Ok(Some(response.body.clone()))
            } else {
                Ok(None)
            }
        },
    )?;
    ensure(
        triggered.get("decision_id").is_some_and(|value| !value.is_null()),
        format!("triggered conditional missing decision_id: {triggered}"),
    )?;
    let child = poll_until(
        "triggered conditional child order rests",
        order_timeout,
        poll_interval,
        || {
            let rows = fetch_open_orders(&mut ctx.client, "/fapi/v1/openOrders", &perp.symbol, user)?;
            let found = rows.into_iter().find(|row| {
                let id = row.get("orderId").and_then(Value::as_u64).unwrap_or(0);
                !before_trigger_ids.contains(&id)
                    && row.get("side").and_then(Value::as_str) == Some("SELL")
                    && row.get("price").and_then(Value::as_str) == Some(child_price_text.as_str())
                    && row.get("origQty").and_then(Value::as_str) == Some("0.0004")
                    && row.get("status").and_then(Value::as_str) == Some("NEW")
            });
            Ok(found)
        },
    )?;
    let child_id = child
        .get("orderId")
        .and_then(Value::as_u64)
        .ok_or_else(|| Failure::new("child order missing orderId"))?;

    // Sibling reduce-only volume cannot over-close (triggered child reserves 0.0004 of 0.0006).
    let before_sibling = account(ctx, user)?;
    let over_ticket = json!({
        "target": perp.target,
        "user_id": user,
        "side": "Sell",
        "type": "Limit",
        "tif": "GTC",
        "price": child_price_text,
        "volume": "0.0003",
        "volume_unit": "base",
        "leverage": leverage,
        "reduce_only": true,
        "maker_fee_rate": "0",
        "taker_fee_rate": "0",
        "client_order_id": ctx.client_id("per04-sibling-over"),
        "wait_ms": 0,
    });
    let over = crate::flows::place_native(&mut ctx.client, &over_ticket)?;
    expect_legacy_error(&over, 400, -1100, "bad_request", Some("invalid_order"))?;
    ensure(
        account(ctx, user)? == before_sibling,
        "over-close sibling rejection mutated account",
    )?;
    let tiny_ticket = merge_json(
        &over_ticket,
        &[
            ("volume", json!("0.0002")),
            ("price", json!(decimal_text(floor_multiple(child_price + tick, tick)?))),
            ("client_order_id", json!(ctx.client_id("per04-sibling-ok"))),
        ],
    );
    let tiny = place_native_settle(
        &mut ctx.client,
        &tiny_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "sibling reduce-only order rest",
    )?;
    let tiny_seq = tiny.sequence()?;
    let _ = crate::trading::cancel_compat_order(
        &mut ctx.client,
        "/fapi/v1/order",
        &perp.symbol,
        user,
        Some(tiny_seq),
        None,
        order_timeout,
        poll_interval,
        "sibling reduce-only cancel",
    )?;
    let child_cancel = ctx.client.delete(
        "/fapi/v1/order",
        &[
            ("symbol", perp.symbol.clone()),
            ("orderId", child_id.to_string()),
            ("userId", user.to_string()),
        ],
    )?;
    ensure(
        child_cancel.status == 200 || child_cancel.status == 202,
        format!("child cancel failed: {}", child_cancel.summary()),
    )?;
    let _ = crate::trading::wait_compat_order(
        &mut ctx.client,
        "/fapi/v1/order",
        &perp.symbol,
        user,
        Some(child_id),
        None,
        &["CANCELED"],
        order_timeout,
        poll_interval,
        "triggered child cancel",
    )?;

    // Close the long position and leave no pending conditionals/open orders.
    flatten(ctx, user, order_timeout, poll_interval)?;
    ensure(
        list_conditionals(ctx, user)?
            .iter()
            .all(|row| row.get("state").and_then(Value::as_str) != Some("pending")),
        "PER-04 left pending conditionals",
    )?;
    let open = fetch_open_orders(&mut ctx.client, "/fapi/v1/openOrders", &perp.symbol, user)?;
    ensure(
        open.iter().all(|row| {
            !row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_some_and(|cid| cid.contains(prefix) || cid.starts_with("seq-"))
        }),
        "PER-04 left open orders",
    )?;
    let _ = Instant::now();
    let _ = parse_decimal_str;
    let _ = require_json_array;
    Ok(())
}

fn merge_json(base: &Value, overrides: &[(&str, Value)]) -> Value {
    let mut object = base.as_object().cloned().unwrap_or_default();
    for (key, value) in overrides {
        object.insert((*key).to_string(), value.clone());
    }
    Value::Object(object)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_builder_and_merge_shape() {
        let ticket = conditional_ticket(
            "btcusdt-perp",
            7,
            "Sell",
            "Limit",
            "48000",
            "0.0001",
            "47000",
            "stop_loss",
            true,
            5,
            "cid",
        );
        assert_eq!(ticket["reduce_only"], true);
        assert_eq!(ticket["trigger_kind"], "stop_loss");
        let merged = merge_json(&ticket, &[("volume", json!("0.0002"))]);
        assert_eq!(merged["volume"], "0.0002");
        assert_eq!(merged["trigger_kind"], "stop_loss");
    }
}
