// API-PER-05: Perp mark, price-band and risk gates.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::assertions::{
    Failure, TestResult, ensure, expect_legacy_error, poll_until, require_json_object,
};
use crate::flows::value_decimal;
use crate::oracle::{decimal_text, floor_multiple, parse_decimal_str};
use crate::stack::TestContext;
use crate::trading::{
    cancel_compat_order, cleanup_open_orders_with_prefix, fetch_open_orders, parse_perp_account,
    perp_limit_ticket, place_native_settle,
};

pub const CASE_ID: &str = "API-PER-05";
pub const CASE_NAME: &str = "Mark, price-band and risk gates";
pub const SUITE: &str = "perp";
pub const DESCRIPTION: &str =
    "Live mark health/account risk projections, price-band rejection for new risk on both sides with no mutation, reduce-only far-price acceptance, and pinned mark-outage/band-sweep fixture gap.";

fn account(ctx: &mut TestContext, user: u64) -> TestResult<crate::trading::PerpAccountState> {
    let target = ctx.profile.symbols.perp.target.clone();
    let response = ctx.client.get(
        "/api/v1/perp/account",
        &[("target", target), ("user_id", user.to_string())],
    )?;
    let body = require_json_object(&response, Some(200))?.clone();
    parse_perp_account(&Value::Object(body))
}

fn flatten(
    ctx: &mut TestContext,
    user: u64,
    timeout: Duration,
    interval: Duration,
) -> TestResult<()> {
    let target = ctx.profile.symbols.perp.target.clone();
    let state = account(ctx, user)?;
    if !state.size.is_zero() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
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
            "client_order_id": ctx.client_id(&format!("per05-flatten-{stamp}")),
            "wait_ms": 0,
        });
        let _ = place_native_settle(
            &mut ctx.client,
            &ticket,
            &["filled"],
            timeout,
            interval,
            "per05 flatten",
        )?;
    }
    poll_until("per05 flat", timeout, interval, || {
        let state = account(ctx, user)?;
        if state.size.is_zero() && state.held.is_zero() {
            Ok(Some(()))
        } else {
            Ok(None)
        }
    })?;
    Ok(())
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let user = ctx.user("perp_taker")?;
    let perp = ctx.profile.symbols.perp.clone();
    let tick = parse_decimal_str(&perp.price_tick, "perp tick")?;
    let leverage = perp.default_test_leverage;
    let prefix = "-per05-";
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

    ensure(
        ctx.manifest
            .known_gaps
            .iter()
            .any(|gap| gap.id == "perp-mark-health-outage-fixture-required"),
        "manifest must pin perp mark outage/band-sweep fixture gap",
    )?;

    // ------------------------------------------------------------ live mark/risk reads
    let premium_response = ctx
        .client
        .get("/fapi/v1/premiumIndex", &[("symbol", perp.symbol.clone())])?;
    let premium = require_json_object(&premium_response, Some(200))?.clone();
    let premium_value = Value::Object(premium);
    let mark = value_decimal(&premium_value, "markPrice")?;
    let index = value_decimal(&premium_value, "indexPrice")?;
    ensure(
        mark > Decimal::ZERO && index > Decimal::ZERO && premium_value["healthy"].as_bool() == Some(true),
        format!("live premiumIndex not healthy: {premium_value}"),
    )?;
    ensure(
        premium_value
            .get("sources")
            .and_then(Value::as_array)
            .is_some_and(|rows| !rows.is_empty()),
        "premiumIndex sources must be present",
    )?;

    // ------------------------------------------------------------ price band rejects new risk
    let band_bps = Decimal::from(perp.price_band_bps) + Decimal::from(200);
    let too_high = floor_multiple(
        mark * (Decimal::ONE + band_bps / Decimal::from(10_000)),
        tick,
    )?;
    let too_low = floor_multiple(
        mark * (Decimal::ONE - band_bps / Decimal::from(10_000)),
        tick,
    )?;
    let baseline = account(ctx, user)?;
    for (label, side, price) in [
        ("high-buy", "Buy", too_high),
        ("low-sell", "Sell", too_low),
    ] {
        let ticket = perp_limit_ticket(
            &perp.target,
            user,
            side,
            &decimal_text(price),
            "0.0001",
            leverage,
            &ctx.client_id(&format!("per05-band-{label}")),
        );
        let response = crate::flows::place_native(&mut ctx.client, &ticket)?;
        expect_legacy_error(
            &response,
            400,
            -1013,
            "perp_price_band",
            Some("band"),
        )?;
    }
    ensure(
        account(ctx, user)? == baseline,
        "price-band rejections mutated account",
    )?;
    let open = fetch_open_orders(&mut ctx.client, "/fapi/v1/openOrders", &perp.symbol, user)?;
    ensure(
        open.iter().all(|row| {
            !row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_some_and(|cid| cid.contains(prefix))
        }),
        "price-band rejection left an open order",
    )?;

    // ------------------------------------------------------------ open long and risk read-back
    let open_ticket = json!({
        "target": perp.target,
        "user_id": user,
        "side": "Buy",
        "type": "Market",
        "tif": "IOC",
        "volume": "0.0005",
        "volume_unit": "base",
        "leverage": leverage,
        "maker_fee_rate": "0",
        "taker_fee_rate": "0",
        "client_order_id": ctx.client_id("per05-open"),
        "wait_ms": 0,
    });
    let _ = place_native_settle(
        &mut ctx.client,
        &open_ticket,
        &["filled"],
        order_timeout,
        poll_interval,
        "per05 open long",
    )?;
    let account_response = ctx.client.get(
        "/api/v1/perp/account",
        &[("target", perp.target.clone()), ("user_id", user.to_string())],
    )?;
    let account_body = require_json_object(&account_response, Some(200))?.clone();
    let account_value = Value::Object(account_body);
    let risk = account_value
        .get("account_risk")
        .ok_or_else(|| Failure::new("account missing account_risk"))?;
    ensure(
        value_decimal(risk, "size")? == Decimal::from_str_exact("0.0005").unwrap()
            && value_decimal(risk, "mark")? > Decimal::ZERO
            && value_decimal(risk, "maintenance_margin")? > Decimal::ZERO
            && value_decimal(risk, "health")? > Decimal::ZERO
            && value_decimal(risk, "liquidation_price")? > Decimal::ZERO,
        format!("account_risk projection mismatch: {risk}"),
    )?;
    let risk_response = ctx.client.get(
        "/fapi/v1/positionRisk",
        &[
            ("symbol", perp.symbol.clone()),
            ("userId", user.to_string()),
        ],
    )?;
    let risk_rows = crate::assertions::require_json_array(&risk_response, Some(200))?;
    let position_risk = risk_rows
        .iter()
        .find(|row| {
            row.get("positionAmt")
                .and_then(|value| value.as_str())
                .is_some_and(|value| value.starts_with("0.0005"))
        })
        .ok_or_else(|| Failure::new(format!("positionRisk missing 0.0005 row: {risk_rows:?}")))?;
    for key in [
        "symbol",
        "positionSide",
        "positionAmt",
        "entryPrice",
        "markPrice",
        "unRealizedProfit",
        "liquidationPrice",
        "notional",
        "marginAsset",
        "maintenanceMargin",
        "health",
        "adlRank",
    ] {
        ensure(
            position_risk.get(key).is_some(),
            format!("positionRisk missing {key}: {position_risk}"),
        )?;
    }
    ensure(
        value_decimal(position_risk, "markPrice")? > Decimal::ZERO
            && value_decimal(position_risk, "maintenanceMargin")? > Decimal::ZERO,
        "positionRisk values invalid",
    )?;

    // ------------------------------------------------------------ reduce-only bypasses band guard
    let reduce_ticket = crate::trading::merge_fields(
        &perp_limit_ticket(
            &perp.target,
            user,
            "Sell",
            &decimal_text(too_high),
            "0.0005",
            leverage,
            &ctx.client_id("per05-reduce-band"),
        ),
        &[("reduce_only", json!(true))],
    );
    let reduce = place_native_settle(
        &mut ctx.client,
        &reduce_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "reduce-only far-price rest",
    )?;
    let reduce_seq = reduce.sequence()?;
    let _ = cancel_compat_order(
        &mut ctx.client,
        "/fapi/v1/order",
        &perp.symbol,
        user,
        Some(reduce_seq),
        None,
        order_timeout,
        poll_interval,
        "reduce-only far-price cancel",
    )?;
    flatten(ctx, user, order_timeout, poll_interval)?;
    let open = fetch_open_orders(&mut ctx.client, "/fapi/v1/openOrders", &perp.symbol, user)?;
    ensure(
        open.iter().all(|row| {
            !row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_some_and(|cid| cid.contains(prefix))
        }),
        "PER-05 left open orders",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_account_helper_parses_empty_positions() {
        let state = parse_perp_account(&json!({"account": {"available": "1", "held": "0"}, "positions": []})).unwrap();
        assert!(state.size.is_zero());
        assert_eq!(state.available, Decimal::from(1));
        assert!(parse_perp_account(&json!({})).is_err());
    }
}
