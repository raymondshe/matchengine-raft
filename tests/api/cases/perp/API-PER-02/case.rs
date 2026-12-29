// API-PER-02: Perpetual position lifecycle with exact oracle accounting.

use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::assertions::{
    Failure, TestResult, ensure, expect_legacy_error, poll_until, require_json_array,
    require_json_object,
};
use crate::flows::value_decimal;
use crate::oracle::{PerpPosition, apply_perp_fill, decimal_text, parse_decimal_value};
use crate::stack::TestContext;
use crate::trading::{
    cleanup_open_orders_with_prefix, fetch_user_trades, parse_perp_account, place_native_settle,
    sorted_trades_for_order, trade_total,
};

pub const CASE_ID: &str = "API-PER-02";
pub const CASE_NAME: &str = "Position lifecycle";
pub const SUITE: &str = "perp";
pub const DESCRIPTION: &str =
    "Open/add long, partial reduce, full close, open short, reduce-only over-close/flip rejection, non-reduce-only flip and final close with exact entry, margin, realized PnL, fees and account totals.";

fn fee_rate_default() -> Decimal {
    Decimal::from_str_exact("0.0005").unwrap()
}

fn perp_account(ctx: &mut TestContext, user: u64) -> TestResult<crate::trading::PerpAccountState> {
    let target = ctx.profile.symbols.perp.target.clone();
    let response = ctx.client.get(
        "/api/v1/perp/account",
        &[("target", target), ("user_id", user.to_string())],
    )?;
    let body = require_json_object(&response, Some(200))?.clone();
    parse_perp_account(&Value::Object(body))
}

fn wait_account_matches(
    ctx: &mut TestContext,
    user: u64,
    expected: &PerpPosition,
    total: Decimal,
    timeout: std::time::Duration,
    interval: std::time::Duration,
    label: &str,
) -> TestResult<()> {
    let expected_held = expected.margin;
    let expected_available = total - expected_held;
    poll_until(
        label,
        timeout,
        interval,
        || {
            let account = perp_account(ctx, user)?;
            if account.size == expected.size
                && account.entry_price == expected.entry_price
                && account.margin == expected.margin
                && account.realized_pnl == expected.realized_pnl
                && account.held == expected_held
                && account.available == expected_available
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        },
    )
    .map_err(|error| {
        Failure::new(format!(
            "{label}: expected position {expected:?} total={} available={} held={}; {error}",
            decimal_text(total),
            decimal_text(expected_available),
            decimal_text(expected_held)
        ))
    })
}

struct Tracker {
    state: PerpPosition,
    total: Decimal,
    leverage: u32,
}

impl Tracker {
    #[allow(clippy::too_many_arguments)]
    fn execute_market(
        &mut self,
        ctx: &mut TestContext,
        user: u64,
        side: &str,
        volume: Decimal,
        reduce_only: bool,
        fee_rate: Decimal,
        client_id: &str,
        timeout: std::time::Duration,
        interval: std::time::Duration,
        label: &str,
    ) -> TestResult<()> {
        let perp = ctx.profile.symbols.perp.clone();
        let ticket = json!({
            "target": perp.target,
            "user_id": user,
            "side": side,
            "type": "Market",
            "tif": "IOC",
            "volume": decimal_text(volume),
            "volume_unit": "base",
            "leverage": self.leverage,
            "reduce_only": reduce_only,
            "maker_fee_rate": "0.0002",
            "taker_fee_rate": decimal_text(fee_rate),
            "client_order_id": client_id,
            "wait_ms": 0,
        });
        let outcome = place_native_settle(
            &mut ctx.client,
            &ticket,
            &["filled"],
            timeout,
            interval,
            label,
        )?;
        let seq = outcome.sequence()?;
        let trades = fetch_user_trades(
            &mut ctx.client,
            "/fapi/v1/userTrades",
            &perp.symbol,
            user,
            1000,
        )?;
        let fills = sorted_trades_for_order(&trades, seq);
        ensure(!fills.is_empty(), format!("{label}: no fills"))?;
        let filled = trade_total(&fills, "qty")?;
        ensure(
            filled == volume,
            format!("{label}: expected filled {volume}, got {filled}"),
        )?;
        let sign = if side.eq_ignore_ascii_case("Buy") {
            Decimal::ONE
        } else {
            -Decimal::ONE
        };
        for row in &fills {
            let qty = value_decimal(row, "qty")?;
            let price = value_decimal(row, "price")?;
            let quote = value_decimal(row, "quoteQty")?;
            let commission = value_decimal(row, "commission")?;
            ensure(
                row.get("maker").and_then(Value::as_bool) == Some(false),
                format!("{label}: expected taker fill: {row}"),
            )?;
            let expected_fee = (quote * fee_rate).trunc_with_scale(18);
            ensure(
                commission == expected_fee,
                format!(
                    "{label}: commission expected {} got {} in {row}",
                    decimal_text(expected_fee),
                    decimal_text(commission)
                ),
            )?;
            let previous_realized = self.state.realized_pnl;
            self.state = apply_perp_fill(self.state, sign * qty, price, self.leverage)?;
            let realized_delta = self.state.realized_pnl - previous_realized;
            self.total = self.total + realized_delta - commission;
        }
        wait_account_matches(
            ctx,
            user,
            &self.state,
            self.total,
            timeout,
            interval,
            label,
        )?;
        Ok(())
    }
}

fn assert_position_views(
    ctx: &mut TestContext,
    user: u64,
    expected: &PerpPosition,
    timeout: std::time::Duration,
    interval: std::time::Duration,
) -> TestResult<()> {
    let perp = ctx.profile.symbols.perp.clone();
    poll_until(
        "native positions agree",
        timeout,
        interval,
        || {
            let response = ctx.client.get(
                "/api/v1/perp/positions",
                &[("target", perp.target.clone()), ("user_id", user.to_string())],
            )?;
            if response.status != 200 || !response.is_json() {
                return Ok(None);
            }
            let ok = if let Some(rows) = response.body.as_array() {
                if expected.size.is_zero() {
                    rows.iter().all(|row| {
                        row.get("position")
                            .and_then(|position| position.get("size"))
                            .and_then(|size| parse_decimal_value(size, "size").ok())
                            .is_some_and(|size| size.is_zero())
                    })
                } else {
                    rows.iter().any(|row| {
                        row.get("position").is_some_and(|position| {
                            position.get("size").and_then(|v| parse_decimal_value(v, "size").ok())
                                == Some(expected.size)
                                && position.get("entry_price").and_then(|v| parse_decimal_value(v, "entry_price").ok())
                                    == Some(expected.entry_price)
                                && position.get("margin").and_then(|v| parse_decimal_value(v, "margin").ok())
                                    == Some(expected.margin)
                                && position.get("realized_pnl").and_then(|v| parse_decimal_value(v, "realized_pnl").ok())
                                    == Some(expected.realized_pnl)
                        })
                    })
                }
            } else {
                false
            };
            if ok { Ok(Some(())) } else { Ok(None) }
        },
    )?;
    poll_until(
        "positionRisk agrees",
        timeout,
        interval,
        || {
            let response = ctx.client.get(
                "/fapi/v1/positionRisk",
                &[("symbol", perp.symbol.clone()), ("userId", user.to_string())],
            )?;
            if response.status != 200 || !response.is_json() {
                return Ok(None);
            }
            let ok = if let Some(rows) = response.body.as_array() {
                if expected.size.is_zero() {
                    rows.iter().all(|row| {
                        row.get("positionAmt")
                            .and_then(|v| parse_decimal_value(v, "positionAmt").ok())
                            .is_some_and(|size| size.is_zero())
                    })
                } else {
                    rows.iter().any(|row| {
                        row.get("positionAmt").and_then(|v| parse_decimal_value(v, "positionAmt").ok())
                            == Some(expected.size)
                            && row.get("entryPrice").and_then(|v| parse_decimal_value(v, "entryPrice").ok())
                                == Some(expected.entry_price)
                    })
                }
            } else {
                false
            };
            if ok { Ok(Some(())) } else { Ok(None) }
        },
    )?;
    Ok(())
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let user = ctx.user("perp_taker")?;
    let perp = ctx.profile.symbols.perp.clone();
    let leverage = perp.default_test_leverage;
    let prefix = "-per02-";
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
    // Clear any stale fixed-user perp orders from earlier runs so exact
    // account/hold assertions start from a clean book.
    cleanup_open_orders_with_prefix(
        &mut ctx.client,
        "/fapi/v1/openOrders",
        "/fapi/v1/order",
        &perp.symbol,
        user,
        "",
        order_timeout,
        poll_interval,
    )?;

    // ------------------------------------------------------------ normalize to flat
    let initial = perp_account(ctx, user)?;
    let mut tracker = Tracker {
        state: PerpPosition {
            size: initial.size,
            entry_price: initial.entry_price,
            margin: initial.margin,
            realized_pnl: initial.realized_pnl,
        },
        total: initial.available + initial.held,
        leverage,
    };
    if !initial.size.is_zero() {
        let side = if initial.size > Decimal::ZERO {
            "Sell"
        } else {
            "Buy"
        };
        tracker.execute_market(
            ctx,
            user,
            side,
            initial.size.abs(),
            true,
            Decimal::ZERO,
            &ctx.client_id("per02-flatten"),
            order_timeout,
            poll_interval,
            "flatten baseline",
        )?;
    }
    ensure(
        tracker.state.size.is_zero()
            && tracker.state.margin.is_zero()
            && tracker.state.entry_price.is_zero(),
        format!("baseline flatten did not reach flat: {:?}", tracker.state),
    )?;
    let flat_realized = tracker.state.realized_pnl;

    // ------------------------------------------------------------ open long, add, partial reduce, full close
    tracker.execute_market(
        ctx,
        user,
        "Buy",
        Decimal::from_str_exact("0.0011").unwrap(),
        false,
        fee_rate_default(),
        &ctx.client_id("per02-open-long"),
        order_timeout,
        poll_interval,
        "open long",
    )?;
    ensure(
        tracker.state.size == Decimal::from_str_exact("0.0011").unwrap()
            && tracker.state.entry_price > Decimal::ZERO
            && tracker.state.margin > Decimal::ZERO
            && tracker.state.realized_pnl == flat_realized,
        format!("open long state mismatch: {:?}", tracker.state),
    )?;
    assert_position_views(ctx, user, &tracker.state, order_timeout, poll_interval)?;

    tracker.execute_market(
        ctx,
        user,
        "Buy",
        Decimal::from_str_exact("0.0005").unwrap(),
        false,
        fee_rate_default(),
        &ctx.client_id("per02-add-long"),
        order_timeout,
        poll_interval,
        "add long",
    )?;
    ensure(
        tracker.state.size == Decimal::from_str_exact("0.0016").unwrap(),
        "add long size mismatch",
    )?;

    tracker.execute_market(
        ctx,
        user,
        "Sell",
        Decimal::from_str_exact("0.0006").unwrap(),
        true,
        fee_rate_default(),
        &ctx.client_id("per02-reduce-long"),
        order_timeout,
        poll_interval,
        "partial reduce long",
    )?;
    ensure(
        tracker.state.size == Decimal::from_str_exact("0.0010").unwrap()
            && tracker.state.realized_pnl != flat_realized,
        "partial reduce state mismatch",
    )?;
    assert_position_views(ctx, user, &tracker.state, order_timeout, poll_interval)?;

    tracker.execute_market(
        ctx,
        user,
        "Sell",
        Decimal::from_str_exact("0.0010").unwrap(),
        true,
        fee_rate_default(),
        &ctx.client_id("per02-close-long"),
        order_timeout,
        poll_interval,
        "full close long",
    )?;
    ensure(
        tracker.state.size.is_zero()
            && tracker.state.entry_price.is_zero()
            && tracker.state.margin.is_zero(),
        format!("full close did not flatten: {:?}", tracker.state),
    )?;

    // ------------------------------------------------------------ open short and reject reduce-only invalids
    tracker.execute_market(
        ctx,
        user,
        "Sell",
        Decimal::from_str_exact("0.0007").unwrap(),
        false,
        fee_rate_default(),
        &ctx.client_id("per02-open-short"),
        order_timeout,
        poll_interval,
        "open short",
    )?;
    ensure(
        tracker.state.size == Decimal::from_str_exact("-0.0007").unwrap(),
        "open short size mismatch",
    )?;
    assert_position_views(ctx, user, &tracker.state, order_timeout, poll_interval)?;

    let before_reject = perp_account(ctx, user)?;
    for (label, side, volume) in [
        ("same-direction", "Sell", "0.0001"),
        ("over-close", "Buy", "0.0008"),
    ] {
        let ticket = json!({
            "target": perp.target,
            "user_id": user,
            "side": side,
            "type": "Market",
            "tif": "IOC",
            "volume": volume,
            "volume_unit": "base",
            "leverage": leverage,
            "reduce_only": true,
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": ctx.client_id(&format!("per02-reject-{label}")),
            "wait_ms": 0,
        });
        let response = crate::flows::place_native(&mut ctx.client, &ticket)?;
        expect_legacy_error(&response, 400, -1100, "bad_request", Some("invalid_order"))?;
    }
    ensure(
        perp_account(ctx, user)? == before_reject,
        "reduce-only rejection mutated account",
    )?;

    // ------------------------------------------------------------ non-reduce-only flip to long and final close
    tracker.execute_market(
        ctx,
        user,
        "Buy",
        Decimal::from_str_exact("0.0011").unwrap(),
        false,
        fee_rate_default(),
        &ctx.client_id("per02-flip-long"),
        order_timeout,
        poll_interval,
        "non-reduce-only flip",
    )?;
    ensure(
        tracker.state.size == Decimal::from_str_exact("0.0004").unwrap()
            && tracker.state.entry_price > Decimal::ZERO,
        format!("flip state mismatch: {:?}", tracker.state),
    )?;
    assert_position_views(ctx, user, &tracker.state, order_timeout, poll_interval)?;

    tracker.execute_market(
        ctx,
        user,
        "Sell",
        Decimal::from_str_exact("0.0004").unwrap(),
        true,
        fee_rate_default(),
        &ctx.client_id("per02-final-close"),
        order_timeout,
        poll_interval,
        "final close",
    )?;
    ensure(
        tracker.state.size.is_zero()
            && tracker.state.margin.is_zero()
            && tracker.state.entry_price.is_zero(),
        "final close not flat",
    )?;
    let _ = require_json_array;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fee_rate_default_is_exact_and_tracker_math_matches_oracle() {
        assert_eq!(fee_rate_default(), Decimal::from_str_exact("0.0005").unwrap());
        let start = PerpPosition {
            size: Decimal::ZERO,
            entry_price: Decimal::ZERO,
            margin: Decimal::ZERO,
            realized_pnl: Decimal::from_str_exact("1.5").unwrap(),
        };
        let opened = apply_perp_fill(
            start,
            Decimal::from_str_exact("0.0011").unwrap(),
            Decimal::from_str_exact("48000").unwrap(),
            5,
        )
        .unwrap();
        assert_eq!(opened.margin, Decimal::from_str_exact("10.56").unwrap());
        let fee = (Decimal::from_str_exact("52.8").unwrap()
            * fee_rate_default())
        .trunc_with_scale(18);
        assert_eq!(fee, Decimal::from_str_exact("0.0264").unwrap());
    }
}
