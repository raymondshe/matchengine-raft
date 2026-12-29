// API-OPT-07: Options close-only, reduce-only and lifecycle gates.

use std::time::Duration;

use rust_decimal::Decimal;
use serde_json::Value;

use crate::assertions::{
    Failure, TestResult, ensure, expect_legacy_error, poll_until, require_json_object,
};
use crate::fixtures::{isolation_user, options_ledger_cli};
use crate::flows::value_decimal;
use crate::options::{
    account_oracle, best_bid_ask, cancel_order, chain, cleanup_options, contract, contracts,
    deposit_collateral, interior_price, place_bound, positions, ticket, wait_account_oracle,
    wait_order_status, withdraw_all_collateral, TicketOptions,
};
use crate::oracle::{
    OptionAccountOracle, OptionPositionOracle, decimal_text, fixed_raw_mul, option_apply_fill,
    parse_decimal_str,
};
use crate::stack::TestContext;

pub const CASE_ID: &str = "API-OPT-07";
pub const CASE_NAME: &str = "Close-only, reduce-only and lifecycle gates";
pub const SUITE: &str = "options";
pub const DESCRIPTION: &str =
    "Fixture-entered options close-only gate: non-reduce-only placements reject options_contract_not_trading before hold, cancels stay allowed, reduce-only orders are accepted and can close long/short positions, contract/chain tradingStatus agree, trading restores, retired settled contract metadata remains queryable, and clock-driven stale last-trade cutoff is pinned as a fixture gap.";

fn normalize(mut state: OptionAccountOracle) -> OptionAccountOracle {
    if state.position.size.is_zero() && state.position.margin.is_zero() {
        state.position = OptionPositionOracle::default();
    }
    state
}

fn set_status(
    ctx: &mut TestContext,
    symbol: &str,
    contract_id: u64,
    status: &str,
    expected_trading_status: &str,
    timeout: Duration,
    interval: Duration,
) -> TestResult<()> {
    options_ledger_cli(
        ctx,
        &[
            "set-status",
            "--contracts",
            &contract_id.to_string(),
            "--status",
            status,
        ],
    )?;
    poll_until(
        &format!("options contract status {status}"),
        timeout,
        interval,
        || {
            let row = contract(&mut ctx.client, symbol)?;
            let chain = chain(&mut ctx.client, symbol, 100)?;
            let chain_row = chain
                .get("contracts")
                .and_then(Value::as_array)
                .and_then(|rows| {
                    rows.iter()
                        .find(|row| row.get("symbol").and_then(Value::as_str) == Some(symbol))
                });
            let contract_ok = row.get("tradingStatus").and_then(Value::as_str)
                == Some(expected_trading_status);
            let chain_ok = chain_row
                .and_then(|row| row.get("tradingStatus"))
                .and_then(Value::as_str)
                == Some(expected_trading_status);
            if contract_ok && chain_ok {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        },
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn with_status(
    ctx: &mut TestContext,
    symbol: &str,
    contract_id: u64,
    status: &str,
    expected_trading_status: &str,
    timeout: Duration,
    interval: Duration,
    body: impl FnOnce(&mut TestContext) -> TestResult<()>,
) -> TestResult<()> {
    set_status(
        ctx,
        symbol,
        contract_id,
        status,
        expected_trading_status,
        timeout,
        interval,
    )?;
    let outcome = body(ctx);
    let restore = set_status(
        ctx,
        symbol,
        contract_id,
        "trading",
        "TRADING",
        timeout,
        interval,
    );
    match (outcome, restore) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) => Err(error),
        (Ok(()), Err(error)) => Err(error),
        (Err(error), Err(restore)) => Err(Failure::new(format!(
            "{error}; failed to restore options trading status: {restore}"
        ))),
    }
}

fn fresh_price(ctx: &mut TestContext, symbol: &str, tick: Decimal) -> TestResult<Decimal> {
    let (bid, ask) = best_bid_ask(&mut ctx.client, symbol)?;
    interior_price(bid, ask, tick)
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let profile = ctx.profile.symbols.options.clone();
    let symbol = profile.symbol.as_str();
    let contract_id = profile.contract_id;
    let tick = parse_decimal_str(&profile.price_tick, "options tick")?;
    let multiplier = parse_decimal_str(&profile.multiplier, "options multiplier")?;
    let taker_rate = parse_decimal_str(&profile.taker_fee_rate, "options taker rate")?;
    let user = ctx.user("options")?;
    let other = isolation_user(ctx, &[("USD", "1000000")])?;
    let prefix = "-opt07-";

    for uid in [user, other] {
        cleanup_options(
            ctx,
            symbol,
            uid,
            prefix,
            order_timeout,
            poll_interval,
        )?;
        let _ = withdraw_all_collateral(ctx, uid, symbol, order_timeout, poll_interval)?;
    }
    ensure(
        ctx.manifest
            .known_gaps
            .iter()
            .any(|gap| gap.id == "options-stale-last-trade-cutoff-fixture-required"),
        "manifest missing options stale cutoff fixture gap",
    )?;
    set_status(
        ctx,
        symbol,
        contract_id,
        "trading",
        "TRADING",
        order_timeout,
        poll_interval,
    )?;

    // Retired contracts retain metadata history.
    let catalog = contracts(&mut ctx.client, Some(&profile.underlying_code))?;
    ensure(
        catalog.iter().any(|row| {
            row.get("status").and_then(Value::as_str) == Some("settled")
                && row.get("autoExercise").and_then(Value::as_bool) == Some(true)
        }),
        "retired settled options contract metadata not queryable",
    )?;

    deposit_collateral(ctx, user, symbol, "20000", "opt07-user-deposit")?;
    deposit_collateral(ctx, other, symbol, "20000", "opt07-other-deposit")?;
    let base_user = account_oracle(&mut ctx.client, symbol, user, contract_id)?;
    let base_other = account_oracle(&mut ctx.client, symbol, other, contract_id)?;

    // Open long 1 / short 1 at a controlled interior price.
    let p1 = fresh_price(ctx, symbol, tick)?;
    let p1_text = decimal_text(p1);
    let open_cid = ctx.client_id("opt07-open-main");
    let open_ticket = ticket(
        symbol,
        user,
        "Buy",
        &p1_text,
        "1",
        &open_cid,
        TicketOptions {
            tif: Some("GTC"),
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, open_row) = place_bound(
        &mut ctx.client,
        symbol,
        &open_ticket,
        order_timeout,
        poll_interval,
        "opt07 open main",
    )?;
    let open_id = open_row["order"]["id"]
        .as_str()
        .ok_or_else(|| Failure::new("opt07 open missing id"))?
        .to_string();
    let take_cid = ctx.client_id("opt07-open-other");
    let take_ticket = ticket(
        symbol,
        other,
        "Sell",
        &p1_text,
        "1",
        &take_cid,
        TicketOptions {
            tif: Some("IOC"),
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, take_row) = place_bound(
        &mut ctx.client,
        symbol,
        &take_ticket,
        order_timeout,
        poll_interval,
        "opt07 open other",
    )?;
    let take_id = take_row["order"]["id"]
        .as_str()
        .ok_or_else(|| Failure::new("opt07 taker missing id"))?
        .to_string();
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        &open_id,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "opt07 open main filled",
    )?;
    let take_filled = wait_order_status(
        &mut ctx.client,
        symbol,
        &take_id,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "opt07 open other filled",
    )?;
    let premium1 = fixed_raw_mul(fixed_raw_mul(p1, multiplier)?, Decimal::ONE)?;
    let fee1 = fixed_raw_mul(premium1, taker_rate)?;
    let im_other = value_decimal(&take_filled["order"], "im_per_contract")?;
    let main_long = option_apply_fill(
        base_user,
        Decimal::ONE,
        p1,
        multiplier,
        Decimal::ZERO,
        Decimal::ZERO,
    )?;
    let other_short = option_apply_fill(
        base_other,
        Decimal::from(-1),
        p1,
        multiplier,
        fee1,
        im_other,
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        user,
        contract_id,
        &main_long,
        order_timeout,
        poll_interval,
        "opt07 main long",
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        other,
        contract_id,
        &other_short,
        order_timeout,
        poll_interval,
        "opt07 other short",
    )?;

    // Resting non-reduce order to cancel inside close-only.
    let rest_price = fresh_price(ctx, symbol, tick)?;
    let rest_cid = ctx.client_id("opt07-rest");
    let rest_ticket = ticket(
        symbol,
        user,
        "Buy",
        &decimal_text(rest_price),
        "1",
        &rest_cid,
        TicketOptions {
            tif: Some("GTC"),
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, rest_row) = place_bound(
        &mut ctx.client,
        symbol,
        &rest_ticket,
        order_timeout,
        poll_interval,
        "opt07 rest order",
    )?;
    let rest_id = rest_row["order"]["id"]
        .as_str()
        .ok_or_else(|| Failure::new("opt07 rest missing id"))?
        .to_string();
    ensure(
        rest_row.get("status").and_then(Value::as_str) == Some("NEW"),
        format!("opt07 rest order not open: {rest_row}"),
    )?;

    with_status(
        ctx,
        symbol,
        contract_id,
        "close_only",
        "CLOSE_ONLY",
        order_timeout,
        poll_interval,
        |ctx| {
            // Non-reduce-only rejection before any hold.
            let blocked_price = fresh_price(ctx, symbol, tick)?;
            let blocked_cid = ctx.client_id("opt07-blocked");
            let blocked_ticket = ticket(
                symbol,
                user,
                "Buy",
                &decimal_text(blocked_price),
                "1",
                &blocked_cid,
                TicketOptions {
                    tif: Some("GTC"),
                    wait_ms: Some(2_000),
                    ..Default::default()
                },
            );
            let response = ctx
                .client
                .post_json("/options/v1/orders", &blocked_ticket, true)?;
            expect_legacy_error(
                &response,
                400,
                -2010,
                "options_contract_not_trading",
                None,
            )?;
            let after_block = account_oracle(&mut ctx.client, symbol, user, contract_id)?;
            ensure(
                after_block.held > main_long.held && after_block.available < main_long.available,
                "blocked order should leave the pre-existing resting hold intact",
            )?;

            // Cancel the existing resting order while close-only.
            let cancelled = cancel_order(
                &mut ctx.client,
                symbol,
                &rest_id,
                order_timeout,
                poll_interval,
                "opt07 close-only cancel",
            )?;
            ensure(
                cancelled.get("status").and_then(Value::as_str) == Some("CANCELED"),
                format!("opt07 close-only cancel mismatch: {cancelled}"),
            )?;
            wait_account_oracle(
                &mut ctx.client,
                symbol,
                user,
                contract_id,
                &main_long,
                order_timeout,
                poll_interval,
                "opt07 close-only cancel release",
            )?;

            // Reduce-only pair closes both positions under close-only.
            let p2 = fresh_price(ctx, symbol, tick)?;
            let p2_text = decimal_text(p2);
            let close_cid = ctx.client_id("opt07-close-main");
            let close_ticket = ticket(
                symbol,
                user,
                "Sell",
                &p2_text,
                "1",
                &close_cid,
                TicketOptions {
                    tif: Some("GTC"),
                    reduce_only: true,
                    wait_ms: Some(2_000),
                    ..Default::default()
                },
            );
            let (_, close_row) = place_bound(
                &mut ctx.client,
                symbol,
                &close_ticket,
                order_timeout,
                poll_interval,
                "opt07 close-only reduce sell",
            )?;
            let close_id = close_row["order"]["id"]
                .as_str()
                .ok_or_else(|| Failure::new("opt07 close missing id"))?
                .to_string();
            let reserve = fixed_raw_mul(
                fixed_raw_mul(p2, multiplier)?,
                taker_rate,
            )?;
            let expected_reduce_hold = OptionAccountOracle {
                available: main_long.available - reserve,
                held: main_long.held + reserve,
                position: main_long.position,
            };
            wait_account_oracle(
                &mut ctx.client,
                symbol,
                user,
                contract_id,
                &expected_reduce_hold,
                order_timeout,
                poll_interval,
                "opt07 reduce-only fee-only hold",
            )?;
            let close_take_cid = ctx.client_id("opt07-close-other");
            let close_take_ticket = ticket(
                symbol,
                other,
                "Buy",
                &p2_text,
                "1",
                &close_take_cid,
                TicketOptions {
                    tif: Some("IOC"),
                    reduce_only: true,
                    wait_ms: Some(2_000),
                    ..Default::default()
                },
            );
            let (_, close_take_row) = place_bound(
                &mut ctx.client,
                symbol,
                &close_take_ticket,
                order_timeout,
                poll_interval,
                "opt07 close-only reduce buy",
            )?;
            let close_take_id = close_take_row["order"]["id"]
                .as_str()
                .ok_or_else(|| Failure::new("opt07 close take missing id"))?
                .to_string();
            let _ = wait_order_status(
                &mut ctx.client,
                symbol,
                &close_id,
                &["FILLED"],
                order_timeout,
                poll_interval,
                "opt07 close maker filled",
            )?;
            let _ = wait_order_status(
                &mut ctx.client,
                symbol,
                &close_take_id,
                &["FILLED"],
                order_timeout,
                poll_interval,
                "opt07 close taker filled",
            )?;
            let premium2 =
                fixed_raw_mul(fixed_raw_mul(p2, multiplier)?, Decimal::ONE)?;
            let fee2 = fixed_raw_mul(premium2, taker_rate)?;
            let main_flat = normalize(option_apply_fill(
                main_long,
                Decimal::from(-1),
                p2,
                multiplier,
                Decimal::ZERO,
                Decimal::ZERO,
            )?);
            let other_flat = normalize(option_apply_fill(
                other_short,
                Decimal::ONE,
                p2,
                multiplier,
                fee2,
                Decimal::ZERO,
            )?);
            wait_account_oracle(
                &mut ctx.client,
                symbol,
                user,
                contract_id,
                &main_flat,
                order_timeout,
                poll_interval,
                "opt07 close-only main flat",
            )?;
            wait_account_oracle(
                &mut ctx.client,
                symbol,
                other,
                contract_id,
                &other_flat,
                order_timeout,
                poll_interval,
                "opt07 close-only other flat",
            )?;
            ensure(
                positions(&mut ctx.client, symbol, user)?.is_empty()
                    && positions(&mut ctx.client, symbol, other)?.is_empty(),
                "opt07 close-only positions not flat",
            )?;
            Ok(())
        },
    )?;

    // Trading restored: new non-reduce order accepted then canceled.
    let before_reopen = account_oracle(&mut ctx.client, symbol, user, contract_id)?;
    let reopen_price = fresh_price(ctx, symbol, tick)?;
    let reopen_cid = ctx.client_id("opt07-reopen");
    let reopen_ticket = ticket(
        symbol,
        user,
        "Buy",
        &decimal_text(reopen_price),
        "1",
        &reopen_cid,
        TicketOptions {
            tif: Some("GTC"),
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, reopen_row) = place_bound(
        &mut ctx.client,
        symbol,
        &reopen_ticket,
        order_timeout,
        poll_interval,
        "opt07 reopened order",
    )?;
    let reopen_id = reopen_row["order"]["id"]
        .as_str()
        .ok_or_else(|| Failure::new("opt07 reopen missing id"))?
        .to_string();
    let _ = cancel_order(
        &mut ctx.client,
        symbol,
        &reopen_id,
        order_timeout,
        poll_interval,
        "opt07 reopen cancel",
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        user,
        contract_id,
        &before_reopen,
        order_timeout,
        poll_interval,
        "opt07 reopened account restored",
    )?;

    let _ = require_json_object;
    let _ = withdraw_all_collateral(ctx, user, symbol, order_timeout, poll_interval)?;
    let _ = withdraw_all_collateral(ctx, other, symbol, order_timeout, poll_interval)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_closed_option_position() {
        let state = OptionAccountOracle {
            available: Decimal::from(2),
            held: Decimal::ZERO,
            position: OptionPositionOracle {
                size: Decimal::ZERO,
                entry_price: Decimal::ZERO,
                margin: Decimal::ZERO,
                realized_pnl: Decimal::from(9),
            },
        };
        assert_eq!(normalize(state).position, OptionPositionOracle::default());
    }
}
