// API-SPT-09: Spot market-hours session gates and operator close-only overlay.

use serde_json::{json, Value};

use crate::assertions::{
    Failure, TestResult, ensure, expect_legacy_error, expect_shared_error, poll_until,
    require_json_object,
};
use crate::fixtures::set_spot_target_close_only;
use crate::flows::{amend_native, get_assets, place_native};
use crate::oracle::{balance_differences, decimal_text, parse_decimal_str};
use crate::stack::TestContext;
use crate::trading::{
    cancel_compat_order, cleanup_open_orders_with_prefix, fetch_compat_order, fetch_depth,
    fetch_open_orders, merge_fields, place_native_settle, spot_limit_ticket, wait_compat_order,
};

pub const CASE_ID: &str = "API-SPT-09";
pub const CASE_NAME: &str = "Market hours and target phase";
pub const SUITE: &str = "spot";
pub const DESCRIPTION: &str =
    "Closed-session discovery and placement/freeze rejection with no mutation, plus an operator close-only fixture proving new risk/amend rejection, cancel allowance and reopen recovery.";

fn exchange_symbol<'a>(info: &'a Value, symbol: &str) -> TestResult<&'a Value> {
    info.get("symbols")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter()
                .find(|row| row.get("symbol").and_then(Value::as_str) == Some(symbol))
        })
        .ok_or_else(|| Failure::new(format!("exchangeInfo missing {symbol}")))
}

fn backend_target<'a>(backends: &'a Value, symbol: &str) -> TestResult<&'a Value> {
    backends
        .get("targets")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter().find(|row| {
                row.get("symbol")
                    .and_then(Value::as_str)
                    .is_some_and(|value| value.eq_ignore_ascii_case(symbol))
            })
        })
        .ok_or_else(|| Failure::new(format!("backends missing {symbol}")))
}

fn session_status(entry: &Value) -> (&str, &str) {
    let trading = entry
        .get("tradingStatus")
        .and_then(Value::as_str)
        .unwrap_or("");
    let phase = entry.get("phase").and_then(Value::as_str).unwrap_or("");
    (trading, phase)
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let user = ctx.user("spot_maker")?;
    let spot = ctx.profile.symbols.spot.clone();
    let closed = spot.closed_symbol.clone();
    let tick = parse_decimal_str(&spot.price_tick, "spot tick")?;
    let prefix = "-spt09-";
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

    // ------------------------------------------------------------ market-hours metadata and closed gate
    let info_response = ctx.client.get("/api/v3/exchangeInfo", &[])?;
    let info = require_json_object(&info_response, Some(200))?.clone();
    let info_value = Value::Object(info);
    let exchange = exchange_symbol(&info_value, &closed.symbol)?;
    let backends_response = ctx.client.get("/api/v1/backends", &[])?;
    let backends = require_json_object(&backends_response, Some(200))?.clone();
    let backends_value = Value::Object(backends);
    let backend = backend_target(&backends_value, &closed.symbol)?;
    let ex_trading = exchange
        .get("tradingStatus")
        .and_then(Value::as_str)
        .unwrap_or("");
    let ex_phase = exchange.get("phase").and_then(Value::as_str).unwrap_or("");
    let bg_trading = backend
        .get("tradingStatus")
        .and_then(Value::as_str)
        .unwrap_or("");
    let bg_phase = backend.get("phase").and_then(Value::as_str).unwrap_or("");
    ensure(
        ex_trading == bg_trading && ex_phase == bg_phase,
        format!(
            "exchangeInfo/backends phase disagreement: {ex_trading}/{ex_phase} vs {bg_trading}/{bg_phase}"
        ),
    )?;
    let hours = exchange
        .get("marketHours")
        .ok_or_else(|| Failure::new("SPYIUSD exchangeInfo missing marketHours"))?;
    ensure(
        hours.get("timezone").and_then(Value::as_str) == Some("America/New_York")
            && hours.get("openTime").and_then(Value::as_str) == Some("09:30")
            && hours.get("closeTime").and_then(Value::as_str) == Some("16:00")
            && hours
                .get("weekdays")
                .and_then(Value::as_array)
                .is_some_and(|days| days.iter().any(|day| day.as_str() == Some("Mon"))),
        format!("marketHours metadata mismatch: {hours}"),
    )?;
    let next_open = hours
        .get("nextOpenTs")
        .and_then(Value::as_u64)
        .ok_or_else(|| Failure::new("marketHours missing nextOpenTs"))?;
    let next_close = hours
        .get("nextCloseTs")
        .and_then(Value::as_u64)
        .ok_or_else(|| Failure::new("marketHours missing nextCloseTs"))?;
    ensure(
        next_open > 0 && next_close > next_open,
        format!("marketHours next open/close invalid: {next_open}/{next_close}"),
    )?;
    let session = hours
        .get("sessionPhase")
        .and_then(Value::as_str)
        .unwrap_or("");
    ensure(!session.is_empty(), "marketHours sessionPhase must be present")?;

    let closed_assets_before = get_assets(&mut ctx.client, &closed.target, user)?;
    if ex_trading == "CLOSED" && ex_phase == "closed" {
        ensure(
            hours.get("status").and_then(Value::as_str) == Some("closed"),
            format!("closed exchangeInfo must carry marketHours status closed: {hours}"),
        )?;
        let closed_ticket = json!({
            "target": closed.target,
            "user_id": user,
            "side": "Buy",
            "type": "Limit",
            "tif": "GTC",
            "price": "100",
            "volume": "1",
            "volume_unit": "base",
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": ctx.client_id("spt09-closed-place"),
            "wait_ms": 0,
        });
        let place = place_native(&mut ctx.client, &closed_ticket)?;
        expect_legacy_error(&place, 400, -2010, "target_closed", Some("closed"))?;
        let freeze = ctx.client.post_json("/api/v1/freeze", &closed_ticket, true)?;
        expect_legacy_error(&freeze, 400, -2010, "target_closed", Some("closed"))?;
        let v3 = ctx.client.post_form(
            "/api/v3/order",
            &[
                ("symbol", closed.symbol.clone()),
                ("side", "BUY".into()),
                ("type", "LIMIT".into()),
                ("timeInForce", "GTC".into()),
                ("quantity", "1".into()),
                ("price", "100".into()),
                ("userId", user.to_string()),
                ("newClientOrderId", ctx.client_id("spt09-closed-v3")),
                ("newOrderRespType", "RESULT".into()),
            ],
        )?;
        expect_shared_error(&v3, 400, -2010, "target_closed", Some("closed"))?;
        let closed_assets_after = get_assets(&mut ctx.client, &closed.target, user)?;
        let diffs = balance_differences(&closed_assets_before, &closed_assets_after);
        ensure(
            diffs.is_empty(),
            format!("closed-market rejection mutated balances: {diffs:?}"),
        )?;
        let open = fetch_open_orders(&mut ctx.client, "/api/v3/openOrders", &closed.symbol, user)?;
        ensure(
            open.iter().all(|row| {
                row.get("clientOrderId")
                    .and_then(Value::as_str)
                    .is_none_or(|cid| !cid.contains(prefix))
            }),
            "closed-market rejection left an open order",
        )?;
    } else {
        ensure(
            ex_trading == "TRADING" && ex_phase == "trading",
            format!("unexpected SPYIUSD session {ex_trading}/{ex_phase}"),
        )?;
        let freeze_ticket = json!({
            "target": closed.target,
            "user_id": user,
            "side": "Buy",
            "type": "Limit",
            "tif": "GTC",
            "price": "100",
            "volume": "1",
            "volume_unit": "base",
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": ctx.client_id("spt09-open-freeze"),
            "wait_ms": 0,
        });
        let freeze = ctx.client.post_json("/api/v1/freeze", &freeze_ticket, true)?;
        require_json_object(&freeze, Some(200))?;
    }

    // ------------------------------------------------------------ operator close-only overlay
    let depth = fetch_depth(&mut ctx.client, "/api/v3/depth", &spot.symbol, 5)?;
    let bid = depth
        .get("bids")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get(0))
        .ok_or_else(|| Failure::new("spt09 depth missing best bid"))
        .and_then(|value| crate::oracle::parse_decimal_value(value, "spt09 best bid"))?;
    let resting_price = crate::oracle::floor_multiple(
        bid - rust_decimal::Decimal::from_str_exact("0.05").unwrap(),
        tick,
    )?;
    ensure(
        resting_price > rust_decimal::Decimal::ZERO,
        "spt09 resting price not positive",
    )?;
    let mid_text = decimal_text(resting_price);
    let baseline = get_assets(&mut ctx.client, &spot.target, user)?;
    let resting_id = ctx.client_id("spt09-resting");
    let resting_ticket = spot_limit_ticket(
        &spot.target,
        user,
        "Buy",
        &mid_text,
        "0.01",
        &resting_id,
    );
    let resting = place_native_settle(
        &mut ctx.client,
        &resting_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "close-only resting order",
    )?;
    let resting_seq = resting.sequence()?;
    let ledger_target = spot.ledger_target.to_string();
    let close_section = (|| -> TestResult<()> {
        set_spot_target_close_only(ctx, &ledger_target, true, "functional-test-close-only")?;
        let target = poll_until(
            "GBPUSD reports close_only",
            order_timeout,
            poll_interval,
            || {
                let info_response = ctx.client.get("/api/v3/exchangeInfo", &[])?;
                if info_response.status != 200 || !info_response.is_json() {
                    return Ok(None);
                }
                let row = exchange_symbol(&info_response.body, &spot.symbol)?;
                let (trading, phase) = session_status(row);
                if trading == "CLOSE_ONLY" && phase == "close_only" {
                    Ok(Some(row.clone()))
                } else {
                    Ok(None)
                }
            },
        )?;
        ensure(
            target.get("status").and_then(Value::as_str) != Some("TRADING"),
            format!("exchangeInfo status still TRADING in close-only: {target}"),
        )?;
        let backend = poll_until(
            "GBPUSD backends report close_only",
            order_timeout,
            poll_interval,
            || {
                let response = ctx.client.get("/api/v1/backends", &[])?;
                if response.status != 200 || !response.is_json() {
                    return Ok(None);
                }
                let value = response.body.clone();
                let row = backend_target(&value, &spot.symbol)?;
                if row.get("phase").and_then(Value::as_str) == Some("close_only")
                    && row.get("tradingStatus").and_then(Value::as_str) == Some("CLOSE_ONLY")
                {
                    Ok(Some(row.clone()))
                } else {
                    Ok(None)
                }
            },
        )?;
        ensure(
            backend.get("phase").and_then(Value::as_str) == Some("close_only"),
            format!("backends close-only projection mismatch: {backend}"),
        )?;
        let new_id = ctx.client_id("spt09-closeonly-new");
        let new_ticket =
            spot_limit_ticket(&spot.target, user, "Buy", &mid_text, "0.01", &new_id);
        let rejected = place_native(&mut ctx.client, &new_ticket)?;
        expect_legacy_error(&rejected, 409, -2010, "target_closed", Some("target_closed"))?;
        let amended = amend_native(
            &mut ctx.client,
            &spot.target,
            user,
            "Buy",
            &mid_text,
            resting_seq,
            Some(&mid_text),
            Some("0.02"),
            0,
        )?;
        expect_legacy_error(&amended, 409, -2010, "target_closed", Some("target_closed"))?;
        let v3 = ctx.client.post_form(
            "/api/v3/order",
            &[
                ("symbol", spot.symbol.clone()),
                ("side", "BUY".into()),
                ("type", "LIMIT".into()),
                ("timeInForce", "GTC".into()),
                ("quantity", "0.01".into()),
                ("price", mid_text.clone()),
                ("userId", user.to_string()),
                ("newClientOrderId", ctx.client_id("spt09-closeonly-v3")),
                ("newOrderRespType", "RESULT".into()),
            ],
        )?;
        expect_shared_error(&v3, 400, -2010, "target_closed", None)?;
        let cancelled = cancel_compat_order(
            &mut ctx.client,
            "/api/v3/order",
            &spot.symbol,
            user,
            Some(resting_seq),
            None,
            order_timeout,
            poll_interval,
            "close-only cancel allowed",
        )?;
        ensure(
            cancelled.get("status").and_then(Value::as_str) == Some("CANCELED"),
            "close-only cancel did not reach CANCELED",
        )?;
        let after_cancel = get_assets(&mut ctx.client, &spot.target, user)?;
        let diffs = balance_differences(&baseline, &after_cancel);
        ensure(
            diffs.is_empty(),
            format!("close-only cancel hold mismatch: {diffs:?}"),
        )?;
        Ok(())
    })();
    let reopen = set_spot_target_close_only(ctx, &ledger_target, false, "functional-test");
    close_section?;
    reopen?;
    poll_until(
        "GBPUSD returns to trading",
        order_timeout,
        poll_interval,
        || {
            let info_response = ctx.client.get("/api/v3/exchangeInfo", &[])?;
            if info_response.status != 200 || !info_response.is_json() {
                return Ok(None);
            }
            let row = exchange_symbol(&info_response.body, &spot.symbol)?;
            let (trading, phase) = session_status(row);
            if trading == "TRADING" && phase == "trading" {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        },
    )?;
    let reopen_id = ctx.client_id("spt09-reopen");
    let reopen_order = place_native_settle(
        &mut ctx.client,
        &spot_limit_ticket(&spot.target, user, "Buy", &mid_text, "0.01", &reopen_id),
        &["open"],
        order_timeout,
        poll_interval,
        "reopened target accepts order",
    )?;
    let reopen_seq = reopen_order.sequence()?;
    let _ = wait_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(reopen_seq),
        None,
        &["NEW"],
        order_timeout,
        poll_interval,
        "reopened order visible",
    )?;
    let _ = cancel_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(reopen_seq),
        None,
        order_timeout,
        poll_interval,
        "reopened order cancel",
    )?;
    let _ = fetch_compat_order;
    let _ = merge_fields;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exchange_and_backend_lookup_helpers_reject_missing_symbols() {
        let info = json!({"symbols": [{"symbol": "GBPUSD", "tradingStatus": "TRADING", "phase": "trading"}]});
        let row = exchange_symbol(&info, "GBPUSD").unwrap();
        assert_eq!(session_status(row), ("TRADING", "trading"));
        assert!(exchange_symbol(&info, "SPYIUSD").is_err());
        let backends = json!({"targets": [{"symbol": "spyiusd", "phase": "closed", "tradingStatus": "CLOSED"}]});
        let b = backend_target(&backends, "SPYIUSD").unwrap();
        assert_eq!(session_status(b), ("CLOSED", "closed"));
        assert!(backend_target(&backends, "GBPUSD").is_err());
    }
}
