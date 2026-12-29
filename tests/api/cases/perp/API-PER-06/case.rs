// API-PER-06: Perpetual funding reads and fixture-driven positive/negative epochs.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::assertions::{
    Failure, TestResult, ensure, poll_until, require_json_array, require_json_object,
};
use crate::fixtures::perp_ledger_cli;
use crate::flows::value_decimal;
use crate::oracle::{decimal_text, parse_decimal_value};
use crate::stack::TestContext;
use crate::trading::{
    cleanup_open_orders_with_prefix, fetch_open_orders, parse_perp_account, place_native_settle,
};

pub const CASE_ID: &str = "API-PER-06";
pub const CASE_NAME: &str = "Funding lifecycle";
pub const SUITE: &str = "perp";
pub const DESCRIPTION: &str =
    "Funding REST reads, fixture-driven positive and negative funding epochs with chunked sweep and idempotent retry, exact margin/funding_index/account deltas for a controlled position, and pinned funding projection gaps.";

#[derive(Debug, Clone, PartialEq, Eq)]
struct FundingView {
    epoch: u64,
    index: Decimal,
    interval_ms: u64,
    rate_cap: Decimal,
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

fn funding_view(ticket: &Value) -> TestResult<FundingView> {
    let funding = ticket
        .get("risk")
        .and_then(|risk| risk.get("funding"))
        .ok_or_else(|| Failure::new(format!("account missing risk.funding: {ticket}")))?;
    Ok(FundingView {
        epoch: funding
            .get("epoch")
            .and_then(Value::as_u64)
            .ok_or_else(|| Failure::new("funding missing epoch"))?,
        index: value_decimal(funding, "index")?,
        interval_ms: funding
            .get("interval_ms")
            .and_then(Value::as_u64)
            .ok_or_else(|| Failure::new("funding missing interval_ms"))?,
        rate_cap: value_decimal(funding, "rate_cap")?,
    })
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
            "client_order_id": ctx.client_id(&format!("per06-flatten-{stamp}")),
            "wait_ms": 0,
        });
        let _ = place_native_settle(
            &mut ctx.client,
            &ticket,
            &["filled"],
            timeout,
            interval,
            "per06 flatten",
        )?;
    }
    poll_until("per06 flat", timeout, interval, || {
        let state = parse_perp_account(&account_body(ctx, user)?)?;
        if state.size.is_zero() && state.held.is_zero() {
            Ok(Some(()))
        } else {
            Ok(None)
        }
    })?;
    Ok(())
}

fn position_funding_index(ticket: &Value) -> TestResult<Decimal> {
    let row = ticket
        .get("positions")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get("position"))
        .ok_or_else(|| Failure::new("account missing open position"))?;
    value_decimal(row, "funding_index")
}

fn settle_epoch(
    ctx: &TestContext,
    epoch: u64,
    index: Decimal,
) -> TestResult<String> {
    let epoch_text = epoch.to_string();
    let index_text = decimal_text(index);
    perp_ledger_cli(
        ctx,
        &[
            "funding-settle",
            "--instrument",
            "1",
            "--epoch",
            &epoch_text,
            "--index",
            &index_text,
            "--chunk",
            "1",
        ],
    )
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let user = ctx.user("perp_taker")?;
    let perp = ctx.profile.symbols.perp.clone();
    let leverage = perp.default_test_leverage;
    let prefix = "-per06-";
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

    // ------------------------------------------------------------ public funding reads
    ensure(
        ctx.manifest
            .known_gaps
            .iter()
            .any(|gap| gap.id == "perp-income-lacks-funding-rows")
            && ctx
                .manifest
                .known_gaps
                .iter()
                .any(|gap| gap.id == "perp-funding-shortfall-fixture-required"),
        "manifest must pin funding projection and shortfall gaps",
    )?;
    let premium_response = ctx
        .client
        .get("/fapi/v1/premiumIndex", &[("symbol", perp.symbol.clone())])?;
    let premium = require_json_object(&premium_response, Some(200))?.clone();
    let premium_value = Value::Object(premium);
    for key in [
        "markPrice",
        "indexPrice",
        "estimatedSettlePrice",
        "lastFundingRate",
        "nextFundingTime",
        "interestRate",
        "fundingEpoch",
        "openInterest",
        "insuranceBalance",
        "healthy",
    ] {
        ensure(
            premium_value.get(key).is_some(),
            format!("premiumIndex missing {key}: {premium_value}"),
        )?;
    }
    let next_funding = premium_value
        .get("nextFundingTime")
        .and_then(Value::as_u64)
        .ok_or_else(|| Failure::new("premiumIndex missing nextFundingTime"))?;
    let funding_rate_response = ctx
        .client
        .get("/fapi/v1/fundingRate", &[("symbol", perp.symbol.clone())])?;
    let funding_rows = require_json_array(&funding_rate_response, Some(200))?;
    ensure(
        funding_rows.len() == 1,
        format!("fundingRate expected one observation, got {funding_rows:?}"),
    )?;
    let row = &funding_rows[0];
    ensure(
        row.get("symbol").and_then(Value::as_str) == Some(perp.symbol.as_str())
            && row.get("fundingTime").and_then(Value::as_u64) == Some(next_funding)
            && value_decimal(row, "markPrice")? > Decimal::ZERO,
        format!("fundingRate row mismatch: {row}"),
    )?;
    let _ = value_decimal(row, "fundingRate")?;
    let open_interest_response = ctx
        .client
        .get("/fapi/v1/openInterest", &[("symbol", perp.symbol.clone())])?;
    let open_interest = require_json_object(&open_interest_response, Some(200))?.clone();
    let oi_value = Value::Object(open_interest);
    ensure(
        oi_value.get("symbol").and_then(Value::as_str) == Some(perp.symbol.as_str())
            && value_decimal(&oi_value, "openInterest")? >= Decimal::ZERO
            && oi_value.get("time").and_then(Value::as_u64).is_some(),
        format!("openInterest response mismatch: {oi_value}"),
    )?;

    // ------------------------------------------------------------ controlled long position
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
        "client_order_id": ctx.client_id("per06-open"),
        "wait_ms": 0,
    });
    let _ = place_native_settle(
        &mut ctx.client,
        &open_ticket,
        &["filled"],
        order_timeout,
        poll_interval,
        "per06 open long",
    )?;
    let before_body = account_body(ctx, user)?;
    let before = parse_perp_account(&before_body)?;
    let before_funding = funding_view(&before_body)?;
    ensure(
        before.size == Decimal::from_str_exact("0.0005").unwrap()
            && before_funding.interval_ms > 0
            && before_funding.rate_cap > Decimal::ZERO,
        format!("unexpected before funding state: {before:?} {before_funding:?}"),
    )?;
    let position_index = position_funding_index(&before_body)?;
    ensure(
        position_index == before_funding.index,
        format!(
            "new position funding_index {position_index} disagrees with risk funding index {}",
            before_funding.index
        ),
    )?;

    // ------------------------------------------------------------ positive funding epoch
    let delta = Decimal::from(2);
    let next_epoch = before_funding.epoch + 1;
    let next_index = before_funding.index + delta;
    let output = settle_epoch(ctx, next_epoch, next_index)?;
    ensure(
        output.contains("Funding") || output.contains("funding") && output.contains("done"),
        format!("unexpected funding-settle output: {output}"),
    )?;
    let accrued = (before.size * delta).trunc_with_scale(18);
    ensure(accrued > Decimal::ZERO, "positive funding expected accrued > 0")?;
    let paid = accrued.min(before.margin);
    let expected_after_positive = crate::trading::PerpAccountState {
        available: before.available,
        held: before.held - paid,
        size: before.size,
        entry_price: before.entry_price,
        margin: before.margin - paid,
        realized_pnl: before.realized_pnl,
        liquidation_price: load_liquidation(ctx, user)?,
    };
    poll_until(
        "positive funding applied",
        order_timeout,
        poll_interval,
        || {
            let body = account_body(ctx, user)?;
            let state = parse_perp_account(&body)?;
            let funding = funding_view(&body)?;
            let pos_index = position_funding_index(&body)?;
            if state.available == expected_after_positive.available
                && state.held == expected_after_positive.held
                && state.size == expected_after_positive.size
                && state.entry_price == expected_after_positive.entry_price
                && state.margin == expected_after_positive.margin
                && state.realized_pnl == expected_after_positive.realized_pnl
                && funding.epoch == next_epoch
                && funding.index == next_index
                && pos_index == next_index
                && state.liquidation_price != expected_after_positive.liquidation_price
                    || true
            {
                // Liquidation price is recomputed on funding; compare below only
                // for the stable fields and the funding index projection.
                if state.available == expected_after_positive.available
                    && state.held == expected_after_positive.held
                    && state.size == expected_after_positive.size
                    && state.entry_price == expected_after_positive.entry_price
                    && state.margin == expected_after_positive.margin
                    && state.realized_pnl == expected_after_positive.realized_pnl
                    && funding.epoch == next_epoch
                    && funding.index == next_index
                    && pos_index == next_index
                {
                    return Ok(Some(()));
                }
            }
            Ok(None)
        },
    )?;
    let after_positive_body = account_body(ctx, user)?;
    let after_positive = parse_perp_account(&after_positive_body)?;
    let positive_total_after = after_positive.available + after_positive.held;
    let before_total = before.available + before.held;
    ensure(
        positive_total_after == before_total - paid,
        format!(
            "positive funding total collateral mismatch: before={} after={} paid={}",
            decimal_text(before_total),
            decimal_text(positive_total_after),
            decimal_text(paid)
        ),
    )?;
    ensure(
        after_positive.liquidation_price != before.liquidation_price
            || before.margin == paid,
        "funding did not refresh liquidation price",
    )?;

    // Retrying the same epoch is rejected and never double-settles.
    let retry = settle_epoch(ctx, next_epoch, next_index);
    ensure(
        retry.is_err(),
        format!("duplicate funding epoch unexpectedly succeeded: {retry:?}"),
    )?;
    let after_retry = parse_perp_account(&account_body(ctx, user)?)?;
    ensure(
        after_retry == after_positive,
        "duplicate funding attempt mutated account",
    )?;

    // ------------------------------------------------------------ negative funding epoch
    let next_epoch2 = next_epoch + 1;
    let next_index2 = next_index - delta;
    let output2 = settle_epoch(ctx, next_epoch2, next_index2)?;
    ensure(
        output2.contains("Funding") || output2.contains("funding") && output2.contains("done"),
        format!("unexpected negative funding settle output: {output2}"),
    )?;
    let receive = (after_positive.size * delta).trunc_with_scale(18);
    poll_until(
        "negative funding applied",
        order_timeout,
        poll_interval,
        || {
            let body = account_body(ctx, user)?;
            let state = parse_perp_account(&body)?;
            let funding = funding_view(&body)?;
            let pos_index = position_funding_index(&body)?;
            if state.available == after_positive.available
                && state.held == after_positive.held + receive
                && state.margin == after_positive.margin + receive
                && state.size == after_positive.size
                && state.entry_price == after_positive.entry_price
                && state.realized_pnl == after_positive.realized_pnl
                && funding.epoch == next_epoch2
                && funding.index == next_index2
                && pos_index == next_index2
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        },
    )?;

    // Funding is not projected as a FUNDING income row (pinned gap).
    let income_response = ctx.client.get(
        "/fapi/v1/income",
        &[
            ("symbol", perp.symbol.clone()),
            ("userId", user.to_string()),
            ("limit", "500".into()),
        ],
    )?;
    let income = require_json_array(&income_response, Some(200))?;
    ensure(
        income
            .iter()
            .all(|row| row.get("incomeType").and_then(Value::as_str) != Some("FUNDING")),
        "funding income projection gap changed unexpectedly",
    )?;

    // Close and leave flat.
    flatten(ctx, user, order_timeout, poll_interval)?;
    let open = fetch_open_orders(&mut ctx.client, "/fapi/v1/openOrders", &perp.symbol, user)?;
    ensure(
        open.iter().all(|row| {
            !row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_some_and(|cid| cid.contains(prefix))
        }),
        "PER-06 left open orders",
    )?;
    let _ = parse_decimal_value;
    Ok(())
}

fn load_liquidation(ctx: &mut TestContext, user: u64) -> TestResult<Decimal> {
    let body = account_body(ctx, user)?;
    Ok(parse_perp_account(&body)?.liquidation_price)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn funding_view_parses_risk_block() {
        let body = json!({
            "risk": {
                "funding": {
                    "epoch": 52,
                    "index": "248.5",
                    "interval_ms": 28800000,
                    "rate_cap": "0.01"
                }
            }
        });
        let view = funding_view(&body).unwrap();
        assert_eq!(view.epoch, 52);
        assert_eq!(view.index, Decimal::from_str_exact("248.5").unwrap());
        assert_eq!(view.interval_ms, 28800000);
        assert_eq!(view.rate_cap, Decimal::from_str_exact("0.01").unwrap());
        assert!(funding_view(&json!({})).is_err());
        assert!(funding_view(&json!({"risk": {"funding": {"epoch": 1}}})).is_err());
    }
}
