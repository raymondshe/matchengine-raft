// API-DLV-05: Delivery close-only and expiry-halt lifecycle gates.

use std::time::Duration;

use rust_decimal::Decimal;
use serde_json::Value;

use crate::assertions::{
    Failure, TestResult, ensure, expect_legacy_error, poll_until,
};
use crate::delivery::{
    best_bid_ask, book, cleanup_delivery, contract, contracts, deposit_collateral,
    shared_account_state, ticket, wait_best_bid_ask, wait_order_status,
    wait_order_status_any_terminal, withdraw_all_collateral,
};
use crate::fixtures::{DEFAULT_DELIVERY_MARK_ADDR, delivery_expiry_once, delivery_ledger_cli};
use crate::flows::{place_native, value_decimal, value_str};
use crate::oracle::{
    decimal_text, delivery_fee_base, parse_decimal_str,
};
use crate::stack::TestContext;
use crate::trading::{
    PerpAccountState, fetch_open_orders, parse_perp_account, place_native_settle,
};

pub const CASE_ID: &str = "API-DLV-05";
pub const CASE_NAME: &str = "Close-only and expiry halt";
pub const SUITE: &str = "delivery";
pub const DESCRIPTION: &str =
    "Fixture-entered delivery close-only and expiry-halt gates: new non-reduce risk rejected, reduce-only allowed with fee-only hold in close-only, cancels allowed, expiry worker cancels working orders and halt rejects both new risk and reductions, status visible in /delivery/v1/contracts, and trading restored/cleanup to flat.";

fn fresh_price(ctx: &mut TestContext, target: &str, tick: Decimal) -> TestResult<Decimal> {
    // Stay 1% below the live bid (inside the 500 bps price band) so resting
    // orders cannot be reached by external quote updates.
    let timeout = ctx.timing().order_timeout();
    let interval = ctx.timing().poll_interval();
    let (bid, _ask) = wait_best_bid_ask(
        &mut ctx.client,
        target,
        5,
        timeout,
        interval,
        "dlv05 two-sided book",
    )?;
    let price = crate::oracle::floor_multiple(
        (bid * Decimal::from_str_exact("0.99").unwrap()).trunc_with_scale(18),
        tick,
    )?;
    ensure(price > Decimal::ZERO, "dlv05 fresh price not positive")?;
    Ok(price)
}

fn fresh_high_price(ctx: &mut TestContext, target: &str, tick: Decimal) -> TestResult<Decimal> {
    let timeout = ctx.timing().order_timeout();
    let interval = ctx.timing().poll_interval();
    let (_bid, ask) = wait_best_bid_ask(
        &mut ctx.client,
        target,
        5,
        timeout,
        interval,
        "dlv05 two-sided book",
    )?;
    let price = crate::oracle::floor_multiple(
        (ask * Decimal::from_str_exact("1.01").unwrap()).trunc_with_scale(18),
        tick,
    )?;
    ensure(price > Decimal::ZERO, "dlv05 fresh high price not positive")?;
    Ok(price)
}

fn set_status(
    ctx: &mut TestContext,
    symbol: &str,
    status: &str,
    expected_trading_status: &str,
    timeout: Duration,
    interval: Duration,
) -> TestResult<()> {
    let contract_id = ctx.profile.symbols.delivery.contract.to_string();
    delivery_ledger_cli(
        ctx,
        &["contract-status", "--contract", &contract_id, "--status", status],
    )?;
    poll_until(
        &format!("delivery contract status {status}"),
        timeout,
        interval,
        || {
            let rows = contracts(&mut ctx.client)?;
            let row = contract(&rows, symbol)?;
            if row.get("status").and_then(Value::as_str) == Some(status)
                && row.get("tradingStatus").and_then(Value::as_str)
                    == Some(expected_trading_status)
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        },
    )?;
    Ok(())
}

fn with_status(
    ctx: &mut TestContext,
    symbol: &str,
    status: &str,
    trading_status: &str,
    timeout: Duration,
    interval: Duration,
    body: impl FnOnce(&mut TestContext) -> TestResult<()>,
) -> TestResult<()> {
    set_status(ctx, symbol, status, trading_status, timeout, interval)?;
    let outcome = body(ctx);
    let restore = set_status(ctx, symbol, "trading", "TRADING", timeout, interval);
    match (outcome, restore) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) => Err(error),
        (Ok(()), Err(error)) => Err(error),
        (Err(error), Err(restore)) => Err(Failure::new(format!(
            "{error}; failed to restore delivery status trading: {restore}"
        ))),
    }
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

/// Close a residual delivery position with retried crossing limit IOC orders
/// so a temporarily absent external quote cannot leave the test account open.
fn close_reduce_only_retry(
    ctx: &mut TestContext,
    target: &str,
    symbol: &str,
    user: u64,
    leverage: u32,
    timeout: Duration,
    interval: Duration,
) -> TestResult<()> {
    let deadline = std::time::Instant::now() + timeout;
    let mut attempts = 0usize;
    loop {
        let state = shared_account_state(&mut ctx.client, target, user)?;
        if state.size.is_zero() {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err(Failure::new(format!(
                "reduce-only retry close timed out with size {} after {attempts} attempts",
                state.size
            )));
        }
        let snapshot = match book(&mut ctx.client, target, 5) {
            Ok(snapshot) => snapshot,
            Err(_) => {
                std::thread::sleep(interval);
                continue;
            }
        };
        let Ok((bid, ask)) = best_bid_ask(&snapshot) else {
            std::thread::sleep(interval);
            continue;
        };
        let (side, price) = if state.size > Decimal::ZERO {
            ("Sell", bid)
        } else {
            ("Buy", ask)
        };
        let cid = ctx.client_id(&format!("dlv05-flatten-{attempts}"));
        let payload = ticket(
            target,
            user,
            side,
            "Limit",
            "IOC",
            Some(&decimal_text(price)),
            &decimal_text(state.size.abs()),
            leverage,
            true,
            &cid,
        );
        attempts += 1;
        let response = place_native(&mut ctx.client, &payload)?;
        if !matches!(response.status, 200 | 202) {
            std::thread::sleep(interval);
            continue;
        }
        if let Ok(row) = wait_order_status_any_terminal(
            &mut ctx.client,
            symbol,
            user,
            &cid,
            Duration::from_secs(3),
            interval,
            "dlv05 retry flatten order",
        ) && row.get("status").and_then(Value::as_str) == Some("FILLED")
        {
            poll_until(
                "dlv05 retry flatten applied",
                timeout,
                interval,
                || {
                    let state = shared_account_state(&mut ctx.client, target, user)?;
                    if state.size.is_zero() && state.held.is_zero() && state.margin.is_zero() {
                        Ok(Some(()))
                    } else {
                        Ok(None)
                    }
                },
            )?;
            return Ok(());
        }
        std::thread::sleep(interval);
    }
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let user = ctx.user("perp_maker")?;
    let profile = ctx.profile.symbols.delivery.clone();
    let target = profile.target.as_str();
    let symbol = profile.symbol.as_str();
    let tick = parse_decimal_str(&profile.price_tick, "delivery tick")?;
    let multiplier = parse_decimal_str(&profile.multiplier, "delivery multiplier")?;
    let taker_rate = parse_decimal_str(&profile.taker_fee_rate, "taker rate")?;
    let leverage = 5u32;
    let prefix = "-dlv05-";

    cleanup_delivery(
        ctx,
        target,
        symbol,
        user,
        prefix,
        order_timeout,
        poll_interval,
    )?;
    set_status(ctx, symbol, "trading", "TRADING", order_timeout, poll_interval)?;
    let _ = withdraw_all_collateral(
        ctx,
        user,
        &profile.symbol,
        target,
        order_timeout,
        poll_interval,
    )?;
    ensure(
        ctx.manifest
            .known_gaps
            .iter()
            .any(|gap| gap.id == "delivery-time-driven-expiry-clock-fixture-required"),
        "manifest missing delivery expiry clock gap",
    )?;
    deposit_collateral(ctx, user, &profile.symbol, "0.02", "dlv05-deposit")?;

    // Open a long 1 position used by close-only/expiry-halt reductions.
    let open_cid = ctx.client_id("dlv05-open");
    let open_ticket = ticket(
        target,
        user,
        "Buy",
        "Market",
        "IOC",
        None,
        "1",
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
        "dlv05 open long",
    )?;
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        user,
        &open_cid,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "dlv05 open long filled",
    )?;
    let long_state = poll_until(
        "dlv05 long state",
        order_timeout,
        poll_interval,
        || {
            let state = shared_account_state(&mut ctx.client, target, user)?;
            if state.size == Decimal::ONE && state.held == state.margin && state.margin > Decimal::ZERO
            {
                Ok(Some(state))
            } else {
                Ok(None)
            }
        },
    )?;

    // Rest resting non-reduce order before switching to close-only.
    let rest_price = fresh_price(ctx, target, tick)?;
    let rest_cid = ctx.client_id("dlv05-rest");
    let rest_ticket = ticket(
        target,
        user,
        "Buy",
        "Limit",
        "GTC",
        Some(&decimal_text(rest_price)),
        "1",
        leverage,
        false,
        &rest_cid,
    );
    let rest_outcome = place_native_settle(
        &mut ctx.client,
        &rest_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "dlv05 rest order",
    )?;
    let rest_seq = rest_outcome.sequence()?;
    let with_rest = poll_until(
        "dlv05 rest hold visible",
        order_timeout,
        poll_interval,
        || {
            let state = shared_account_state(&mut ctx.client, target, user)?;
            if state.held > long_state.held {
                Ok(Some(state))
            } else {
                Ok(None)
            }
        },
    )?;

    // ------------------------------------------------------------ close-only gate
    with_status(
        ctx,
        symbol,
        "close_only",
        "CLOSE_ONLY",
        order_timeout,
        poll_interval,
        |ctx| {
            let new_price = fresh_price(ctx, target, tick)?;
            let reject = ticket(
                target,
                user,
                "Buy",
                "Limit",
                "GTC",
                Some(&decimal_text(new_price)),
                "1",
                leverage,
                false,
                &ctx.client_id("dlv05-close-new"),
            );
            let response = place_native(&mut ctx.client, &reject)?;
            expect_legacy_error(
                &response,
                400,
                -2010,
                "delivery_contract_not_trading",
                None,
            )?;
            ensure(
                shared_account_state(&mut ctx.client, target, user)? == with_rest,
                "close-only new-risk rejection mutated account",
            )?;
            let conditional = serde_json::json!({
                "target": target,
                "user_id": user,
                "side": "Buy",
                "type": "Limit",
                "price": decimal_text(new_price),
                "volume": "1",
                "trigger_price": decimal_text(new_price + tick * Decimal::from(100)),
                "trigger_kind": "stop_loss",
                "reduce_only": false,
                "leverage": leverage,
                "maker_fee_rate": "0.0002",
                "taker_fee_rate": "0.0005",
                "client_order_id": ctx.client_id("dlv05-close-cond")
            });
            let response = ctx
                .client
                .post_json("/api/v1/perp/conditional", &conditional, true)?;
            expect_legacy_error(
                &response,
                400,
                -2010,
                "delivery_contract_not_trading",
                None,
            )?;

            // Reduce-only placement is allowed with only a fee reserve. Keep
            // the sell above the ask and the buy below the bid so neither can
            // cross each other or the external book.
            let ro_price = fresh_high_price(ctx, target, tick)?;
            let ro_cid = ctx.client_id("dlv05-close-ro");
            let ro_ticket = ticket(
                target,
                user,
                "Sell",
                "Limit",
                "GTC",
                Some(&decimal_text(ro_price)),
                "1",
                leverage,
                true,
                &ro_cid,
            );
            let ro_outcome = place_native_settle(
                &mut ctx.client,
                &ro_ticket,
                &["open"],
                order_timeout,
                poll_interval,
                "dlv05 close-only reduce-only rest",
            )?;
            let ro_seq = ro_outcome.sequence()?;
            let reserve = delivery_fee_base(Decimal::ONE, multiplier, ro_price, taker_rate)?;
            let expected_ro = PerpAccountState {
                available: with_rest.available - reserve,
                held: with_rest.held + reserve,
                ..with_rest
            };
            wait_account(
                ctx,
                target,
                user,
                &expected_ro,
                order_timeout,
                poll_interval,
                "dlv05 close-only reduce-only hold",
            )?;
            let cancel = crate::flows::cancel_native(
                &mut ctx.client,
                target,
                user,
                "Sell",
                &decimal_text(ro_price),
                ro_seq,
                2_000,
            )?;
            let cancel_body = crate::assertions::require_json_object(&cancel, None)?;
            ensure(
                cancel_body.get("state").and_then(Value::as_str) == Some("cancelled"),
                format!("close-only cancel mismatch: {cancel_body:?}"),
            )?;
            wait_account(
                ctx,
                target,
                user,
                &with_rest,
                order_timeout,
                poll_interval,
                "dlv05 close-only reduce-only cancel release",
            )?;
            let _ = wait_order_status(
                &mut ctx.client,
                symbol,
                user,
                &ro_cid,
                &["CANCELED"],
                order_timeout,
                poll_interval,
                "dlv05 close-only reduce-only canceled",
            )?;

            // Pre-existing resting cancel remains allowed in close-only.
            let cancel_rest = crate::flows::cancel_native(
                &mut ctx.client,
                target,
                user,
                "Buy",
                &decimal_text(rest_price),
                rest_seq,
                2_000,
            )?;
            let cancel_rest_body = crate::assertions::require_json_object(&cancel_rest, None)?;
            ensure(
                cancel_rest_body.get("state").and_then(Value::as_str) == Some("cancelled"),
                format!("close-only resting cancel mismatch: {cancel_rest_body:?}"),
            )?;
            let _ = wait_order_status(
                &mut ctx.client,
                symbol,
                user,
                &rest_cid,
                &["CANCELED"],
                order_timeout,
                poll_interval,
                "dlv05 rest canceled in close-only",
            )?;
            wait_account(
                ctx,
                target,
                user,
                &long_state,
                order_timeout,
                poll_interval,
                "dlv05 close-only account restored after cancels",
            )?;
            Ok(())
        },
    )?;

    // Trading restored: a new non-reduce order is accepted again.
    let reopen_price = fresh_price(ctx, target, tick)?;
    let reopen_cid = ctx.client_id("dlv05-reopen");
    let reopen_ticket = ticket(
        target,
        user,
        "Buy",
        "Limit",
        "GTC",
        Some(&decimal_text(reopen_price)),
        "1",
        leverage,
        false,
        &reopen_cid,
    );
    let reopen = place_native_settle(
        &mut ctx.client,
        &reopen_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "dlv05 reopened new risk",
    )?;
    let reopen_seq = reopen.sequence()?;
    let cancel_reopen = crate::flows::cancel_native(
        &mut ctx.client,
        target,
        user,
        "Buy",
        &decimal_text(reopen_price),
        reopen_seq,
        2_000,
    )?;
    let _ = crate::assertions::require_json_object(&cancel_reopen, None)?;
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        user,
        &reopen_cid,
        &["CANCELED"],
        order_timeout,
        poll_interval,
        "dlv05 reopen cancel",
    )?;
    wait_account(
        ctx,
        target,
        user,
        &long_state,
        order_timeout,
        poll_interval,
        "dlv05 reopened account restored",
    )?;

    // ------------------------------------------------------------ expiry halt gate
    let halt_price = fresh_price(ctx, target, tick)?;
    let halt_cid = ctx.client_id("dlv05-halt-order");
    let halt_ticket = ticket(
        target,
        user,
        "Buy",
        "Limit",
        "GTC",
        Some(&decimal_text(halt_price)),
        "1",
        leverage,
        false,
        &halt_cid,
    );
    let _ = place_native_settle(
        &mut ctx.client,
        &halt_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "dlv05 halt working order",
    )?;
    with_status(
        ctx,
        symbol,
        "expiry_halt",
        "HALTED",
        order_timeout,
        poll_interval,
        |ctx| {
            let new_price = fresh_price(ctx, target, tick)?;
            let reject = ticket(
                target,
                user,
                "Buy",
                "Limit",
                "GTC",
                Some(&decimal_text(new_price)),
                "1",
                leverage,
                false,
                &ctx.client_id("dlv05-halt-new"),
            );
            let response = place_native(&mut ctx.client, &reject)?;
            expect_legacy_error(
                &response,
                400,
                -2010,
                "delivery_contract_not_trading",
                None,
            )?;
            let reduce_only = ticket(
                target,
                user,
                "Sell",
                "Limit",
                "GTC",
                Some(&decimal_text(new_price)),
                "1",
                leverage,
                true,
                &ctx.client_id("dlv05-halt-reduce"),
            );
            let response = place_native(&mut ctx.client, &reduce_only)?;
            expect_legacy_error(
                &response,
                400,
                -2010,
                "delivery_contract_not_trading",
                None,
            )?;
            let output = delivery_expiry_once(
                ctx,
                &profile.contract.to_string(),
                DEFAULT_DELIVERY_MARK_ADDR,
                "30000",
            )?;
            ensure(
                output.contains("halting_orders") || output.contains("open_orders_cancelled"),
                format!("unexpected delivery-expiry output: {output}"),
            )?;
            let _ = wait_order_status(
                &mut ctx.client,
                symbol,
                user,
                &halt_cid,
                &["CANCELED", "EXPIRED"],
                order_timeout,
                poll_interval,
                "dlv05 halt working order canceled",
            )?;
            poll_until(
                "dlv05 halt order removed",
                order_timeout,
                poll_interval,
                || {
                    let open = fetch_open_orders(&mut ctx.client, "/fapi/v1/openOrders", symbol, user)?;
                    if open.iter().all(|row| {
                        row.get("clientOrderId")
                            .and_then(Value::as_str)
                            .is_none_or(|cid| cid != halt_cid)
                    }) {
                        Ok(Some(()))
                    } else {
                        Ok(None)
                    }
                },
            )?;
            wait_account(
                ctx,
                target,
                user,
                &long_state,
                order_timeout,
                poll_interval,
                "dlv05 halt order hold released",
            )?;
            Ok(())
        },
    )?;

    // Close the position and clean up to zero collateral. The expiry worker
    // canceled the external maker's quotes, so retry crossing limit IOCs until
    // the maker replenishes or the position is closed.
    close_reduce_only_retry(ctx, target, symbol, user, leverage, order_timeout, poll_interval)?;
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
    let final_state = shared_account_state(&mut ctx.client, target, user)?;
    ensure(
        final_state.available.is_zero()
            && final_state.held.is_zero()
            && final_state.size.is_zero(),
        format!("dlv05 cleanup left account state: {final_state:?}"),
    )?;
    let _ = value_decimal;
    let _ = value_str;
    let _ = parse_perp_account;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_and_status_helpers_shape() {
        let t = ticket(
            "btcusd-270326",
            7,
            "Sell",
            "Limit",
            "GTC",
            Some("48000.1"),
            "1",
            5,
            true,
            "cid",
        );
        assert_eq!(t["reduce_only"], true);
        let empty = serde_json::json!({"bids": [], "asks": []});
        assert!(best_bid_ask(&empty).is_err());
    }
}
