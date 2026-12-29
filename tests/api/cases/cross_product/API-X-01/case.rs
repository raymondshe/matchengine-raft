// API-X-01: Cross-product target/symbol isolation and underlying filtering.

use rust_decimal::Decimal;
use serde_json::Value;

use crate::assertions::{
    Failure, TestResult, ensure, expect_legacy_error, expect_shared_error, poll_until,
    require_json_array, require_json_object,
};
use crate::delivery::{
    best_bid_ask as delivery_best_bid_ask, book as delivery_book, cleanup_delivery,
    deposit_collateral as deposit_delivery, shared_account_state as delivery_state,
    ticket as delivery_ticket, withdraw_all_collateral as withdraw_delivery,
};
use crate::fixtures::isolation_user;
use crate::flows::{
    get_assets, place_native, transfer_request, wait_transfer_complete,
};
use crate::options::{
    account_underlying, account_oracle, best_bid_ask as options_best_bid_ask, cleanup_options,
    deposit_collateral as deposit_options, overview as options_overview, place_bound,
    positions as options_positions, positions_underlying as options_positions_underlying,
    ticket as options_ticket, wait_account_oracle,
    wait_order_status as wait_options_order_status,
    withdraw_all_collateral as withdraw_options, TicketOptions,
};
use crate::oracle::{
    OptionAccountOracle, decimal_text, parse_decimal_str,
};
use crate::stack::TestContext;
use crate::trading::{
    PerpAccountState, cancel_compat_order, cleanup_open_orders_with_prefix, fetch_midpoint,
    parse_perp_account, perp_limit_ticket, place_native_settle, spot_limit_ticket,
};

pub const CASE_ID: &str = "API-X-01";
pub const CASE_NAME: &str = "Cross-product isolation";
pub const SUITE: &str = "cross_product";
pub const DESCRIPTION: &str =
    "Wrong target/symbol rejections on spot, perp, delivery and options routes; resting order place/cancel on each product leaves every other product's balances/positions/holds unchanged; per-product order histories do not leak client ids; option underlying aggregation includes only matching contracts and rejects unknown underlyings.";

fn assert_spot_eq(actual: &std::collections::BTreeMap<String, crate::oracle::Balance>, expected: &std::collections::BTreeMap<String, crate::oracle::Balance>, label: &str) -> TestResult<()> {
    let diffs = crate::oracle::balance_differences(expected, actual);
    ensure(diffs.is_empty(), format!("{label}: spot balances changed: {diffs:?}"))
}

fn assert_perp_eq(actual: &PerpAccountState, expected: &PerpAccountState, label: &str) -> TestResult<()> {
    ensure(actual == expected, format!("{label}: perp account changed: {actual:?} vs {expected:?}"))
}

fn assert_options_eq(actual: &OptionAccountOracle, expected: &OptionAccountOracle, label: &str) -> TestResult<()> {
    ensure(actual == expected, format!("{label}: options account changed: {actual:?} vs {expected:?}"))
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let user = ctx.user("perp_maker")?;
    let _other = isolation_user(ctx, &[("USD", "1000000"), ("BTC", "100")])?;
    let spot = ctx.profile.symbols.spot.clone();
    let perp = ctx.profile.symbols.perp.clone();
    let delivery = ctx.profile.symbols.delivery.clone();
    let options = ctx.profile.symbols.options.clone();
    let prefix = "-x01-";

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
    cleanup_delivery(
        ctx,
        &delivery.target,
        &delivery.symbol,
        user,
        prefix,
        order_timeout,
        poll_interval,
    )?;
    cleanup_options(ctx, &options.symbol, user, prefix, order_timeout, poll_interval)?;
    let _ = withdraw_delivery(
        ctx,
        user,
        &delivery.symbol,
        &delivery.target,
        order_timeout,
        poll_interval,
    )?;
    let _ = withdraw_options(ctx, user, &options.symbol, order_timeout, poll_interval)?;

    // ------------------------------------------------------------ wrong target/symbol matrix
    let spot_wrong = ctx.client.post_form(
        "/api/v3/order",
        &[
            ("symbol", perp.symbol.clone()),
            ("side", "BUY".into()),
            ("type", "LIMIT".into()),
            ("timeInForce", "GTC".into()),
            ("quantity", "0.0001".into()),
            ("price", "40000".into()),
            ("userId", user.to_string()),
            ("newClientOrderId", ctx.client_id("x01-spot-wrong")),
        ],
    )?;
    expect_shared_error(&spot_wrong, 400, -1121, "invalid_symbol", None)?;
    let perp_wrong = ctx.client.post_form(
        "/fapi/v1/order",
        &[
            ("symbol", spot.symbol.clone()),
            ("side", "BUY".into()),
            ("type", "LIMIT".into()),
            ("timeInForce", "GTC".into()),
            ("quantity", "0.01".into()),
            ("price", "1.20".into()),
            ("userId", user.to_string()),
            ("newClientOrderId", ctx.client_id("x01-perp-wrong")),
        ],
    )?;
    expect_shared_error(&perp_wrong, 400, -1121, "invalid_symbol", None)?;
    let perp_account_spot = ctx.client.get(
        "/api/v1/perp/account",
        &[("target", spot.target.clone()), ("user_id", user.to_string())],
    )?;
    expect_legacy_error(
        &perp_account_spot,
        400,
        -1100,
        "bad_request",
        Some("perpetual or delivery target required"),
    )?;
    let delivery_wrong = ctx.client.get(
        "/delivery/v1/positions",
        &[("symbol", perp.symbol.clone()), ("user_id", user.to_string())],
    )?;
    expect_legacy_error(&delivery_wrong, 400, -1121, "invalid_symbol", None)?;
    let delivery_account_wrong = ctx.client.get(
        "/delivery/v1/account",
        &[("symbol", perp.symbol.clone()), ("user_id", user.to_string())],
    )?;
    expect_legacy_error(&delivery_account_wrong, 400, -1121, "invalid_symbol", None)?;
    let options_contract_wrong = ctx.client.get(
        "/options/v1/contract",
        &[("symbol", perp.symbol.clone())],
    )?;
    expect_legacy_error(&options_contract_wrong, 404, -1121, "unknown_target", None)?;
    let options_quote_wrong = ctx.client.get(
        "/options/v1/margin/quote",
        &[
            ("symbol", perp.symbol.clone()),
            ("user_id", user.to_string()),
            ("side", "BUY".into()),
            ("price", "1".into()),
            ("volume", "1".into()),
        ],
    )?;
    expect_legacy_error(&options_quote_wrong, 404, -1121, "unknown_target", None)?;
    let unknown_underlying = ctx.client.get(
        "/options/v1/account",
        &[("underlying", "SPY".into()), ("user_id", user.to_string())],
    )?;
    expect_legacy_error(
        &unknown_underlying,
        404,
        -1121,
        "options_unknown_underlying",
        None,
    )?;
    let unknown_underlying_positions = ctx.client.get(
        "/options/v1/positions",
        &[("underlying", "SPY".into()), ("user_id", user.to_string())],
    )?;
    ensure(
        require_json_array(&unknown_underlying_positions, Some(200))?.is_empty(),
        "unknown options underlying positions should be empty",
    )?;

    // ------------------------------------------------------------ collateral setup before baselines
    let perp_account_response = ctx.client.get(
        "/api/v1/perp/account",
        &[("target", perp.target.clone()), ("user_id", user.to_string())],
    )?;
    let perp_account_initial =
        parse_perp_account(&Value::Object(require_json_object(&perp_account_response, Some(200))?.clone()))?;
    let mut perp_deposited: Option<Decimal> = None;
    if perp_account_initial.available < Decimal::from(10) {
        let id = ctx.client_id("x01-perp-deposit");
        let response = transfer_request(&mut ctx.client, user, &perp.target, "deposit", "10", &id, true)?;
        let body = require_json_object(&response, Some(202))?.clone();
        let tid = body["transfer_id"]
            .as_str()
            .ok_or_else(|| Failure::new("x01 perp deposit missing transfer_id"))?
            .to_string();
        let timeout = ctx.timing().transfer_timeout();
        wait_transfer_complete(&mut ctx.client, user, &tid, Some(&perp.target), timeout, poll_interval)?;
        perp_deposited = Some(Decimal::from(10));
    }
    deposit_delivery(ctx, user, &delivery.symbol, "0.01", "x01-delivery-deposit")?;
    deposit_options(ctx, user, &options.symbol, "20000", "x01-options-deposit")?;

    let spot_baseline = get_assets(&mut ctx.client, &spot.target, user)?;
    let perp_baseline = parse_perp_account(&Value::Object(require_json_object(
        &ctx.client.get(
            "/api/v1/perp/account",
            &[("target", perp.target.clone()), ("user_id", user.to_string())],
        )?,
        Some(200),
    )?.clone()))?;
    let delivery_baseline =
        delivery_state(&mut ctx.client, &delivery.target, user)?;
    let options_baseline =
        account_oracle(&mut ctx.client, &options.symbol, user, options.contract_id)?;

    // ------------------------------------------------------------ spot operation
    let spot_tick = parse_decimal_str(&spot.price_tick, "spot tick")?;
    let spot_mid = fetch_midpoint(&mut ctx.client, "/api/v3/depth", &spot.symbol, spot_tick)?;
    // Rest well below the live market so an external quote update cannot fill it.
    let spot_price = crate::oracle::floor_multiple(
        spot_mid - Decimal::from_str_exact("0.05").unwrap(),
        spot_tick,
    )?;
    ensure(spot_price > Decimal::ZERO, "x01 spot resting price not positive")?;
    let spot_cid = ctx.client_id("x01-spot-order");
    let spot_ticket = spot_limit_ticket(
        &spot.target,
        user,
        "Buy",
        &decimal_text(spot_price),
        "0.01",
        &spot_cid,
    );
    let spot_placed = place_native_settle(
        &mut ctx.client,
        &spot_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "x01 spot rest",
    )?;
    let spot_seq = spot_placed.sequence()?;
    assert_perp_eq(
        &parse_perp_account(&Value::Object(require_json_object(
            &ctx.client.get(
                "/api/v1/perp/account",
                &[("target", perp.target.clone()), ("user_id", user.to_string())],
            )?,
            Some(200),
        )?.clone()))?,
        &perp_baseline,
        "x01 spot hold",
    )?;
    assert_eq_delivery(
        &delivery_state(&mut ctx.client, &delivery.target, user)?,
        &delivery_baseline,
        "x01 spot hold",
    )?;
    assert_options_eq(
        &account_oracle(&mut ctx.client, &options.symbol, user, options.contract_id)?,
        &options_baseline,
        "x01 spot hold",
    )?;
    let _ = cancel_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(spot_seq),
        None,
        order_timeout,
        poll_interval,
        "x01 spot cancel",
    )?;
    let spot_after = get_assets(&mut ctx.client, &spot.target, user)?;
    assert_spot_eq(&spot_after, &spot_baseline, "x01 spot cancel")?;

    // ------------------------------------------------------------ perp operation
    let perp_tick = parse_decimal_str(&perp.price_tick, "perp tick")?;
    let perp_mid = fetch_midpoint(&mut ctx.client, "/fapi/v1/depth", &perp.symbol, perp_tick)?;
    let perp_price = crate::oracle::floor_multiple(
        (perp_mid * Decimal::from_str_exact("0.98").unwrap()).trunc_with_scale(18),
        perp_tick,
    )?;
    let perp_cid = ctx.client_id("x01-perp-order");
    let perp_ticket = perp_limit_ticket(
        &perp.target,
        user,
        "Buy",
        &decimal_text(perp_price),
        "0.0001",
        perp.default_test_leverage,
        &perp_cid,
    );
    let perp_placed = place_native_settle(
        &mut ctx.client,
        &perp_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "x01 perp rest",
    )?;
    let perp_seq = perp_placed.sequence()?;
    assert_spot_eq(
        &get_assets(&mut ctx.client, &spot.target, user)?,
        &spot_baseline,
        "x01 perp hold",
    )?;
    assert_eq_delivery(
        &delivery_state(&mut ctx.client, &delivery.target, user)?,
        &delivery_baseline,
        "x01 perp hold",
    )?;
    assert_options_eq(
        &account_oracle(&mut ctx.client, &options.symbol, user, options.contract_id)?,
        &options_baseline,
        "x01 perp hold",
    )?;
    let _ = cancel_compat_order(
        &mut ctx.client,
        "/fapi/v1/order",
        &perp.symbol,
        user,
        Some(perp_seq),
        None,
        order_timeout,
        poll_interval,
        "x01 perp cancel",
    )?;
    assert_perp_eq(
        &parse_perp_account(&Value::Object(require_json_object(
            &ctx.client.get(
                "/api/v1/perp/account",
                &[("target", perp.target.clone()), ("user_id", user.to_string())],
            )?,
            Some(200),
        )?.clone()))?,
        &perp_baseline,
        "x01 perp cancel",
    )?;

    // ------------------------------------------------------------ delivery operation
    let delivery_book_view = delivery_book(&mut ctx.client, &delivery.target, 5)?;
    let (delivery_bid, delivery_ask) = delivery_best_bid_ask(&delivery_book_view)?;
    let delivery_tick = parse_decimal_str(&delivery.price_tick, "delivery tick")?;
    let delivery_mid = (delivery_bid + delivery_ask) / Decimal::from(2);
    let delivery_price = crate::oracle::floor_multiple(
        (delivery_mid * Decimal::from_str_exact("0.98").unwrap()).trunc_with_scale(18),
        delivery_tick,
    )?;
    let delivery_cid = ctx.client_id("x01-delivery-order");
    let delivery_ticket = delivery_ticket(
        &delivery.target,
        user,
        "Buy",
        "Limit",
        "GTC",
        Some(&decimal_text(delivery_price)),
        "1",
        perp.default_test_leverage,
        false,
        &delivery_cid,
    );
    let delivery_placed = place_native_settle(
        &mut ctx.client,
        &delivery_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "x01 delivery rest",
    )?;
    let delivery_seq = delivery_placed.sequence()?;
    assert_spot_eq(
        &get_assets(&mut ctx.client, &spot.target, user)?,
        &spot_baseline,
        "x01 delivery hold",
    )?;
    assert_perp_eq(
        &parse_perp_account(&Value::Object(require_json_object(
            &ctx.client.get(
                "/api/v1/perp/account",
                &[("target", perp.target.clone()), ("user_id", user.to_string())],
            )?,
            Some(200),
        )?.clone()))?,
        &perp_baseline,
        "x01 delivery hold",
    )?;
    assert_options_eq(
        &account_oracle(&mut ctx.client, &options.symbol, user, options.contract_id)?,
        &options_baseline,
        "x01 delivery hold",
    )?;
    let cancel_delivery = crate::flows::cancel_native(
        &mut ctx.client,
        &delivery.target,
        user,
        "Buy",
        &decimal_text(delivery_price),
        delivery_seq,
        2_000,
    )?;
    let _ = require_json_object(&cancel_delivery, None)?;
    poll_until(
        "x01 delivery cancel release",
        order_timeout,
        poll_interval,
        || {
            let state = delivery_state(&mut ctx.client, &delivery.target, user)?;
            if state == delivery_baseline {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        },
    )?;

    // ------------------------------------------------------------ options operation
    let options_mark = crate::options::mark(&mut ctx.client, &options.symbol)?;
    let options_low = crate::flows::value_decimal(&options_mark, "lowPriceLimit")?;
    let options_tick = parse_decimal_str(&options.price_tick, "options tick")?;
    let options_price = crate::oracle::floor_multiple(
        options_low + options_tick * Decimal::from(10),
        options_tick,
    )?;
    let options_cid = ctx.client_id("x01-options-order");
    let options_order_ticket = options_ticket(
        &options.symbol,
        user,
        "Buy",
        &decimal_text(options_price),
        "1",
        &options_cid,
        TicketOptions {
            tif: Some("GTC"),
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, options_row) = place_bound(
        &mut ctx.client,
        &options.symbol,
        &options_order_ticket,
        order_timeout,
        poll_interval,
        "x01 options rest",
    )?;
    let options_id = options_row["order"]["id"]
        .as_str()
        .ok_or_else(|| Failure::new("x01 options order missing id"))?
        .to_string();
    assert_spot_eq(
        &get_assets(&mut ctx.client, &spot.target, user)?,
        &spot_baseline,
        "x01 options hold",
    )?;
    assert_perp_eq(
        &parse_perp_account(&Value::Object(require_json_object(
            &ctx.client.get(
                "/api/v1/perp/account",
                &[("target", perp.target.clone()), ("user_id", user.to_string())],
            )?,
            Some(200),
        )?.clone()))?,
        &perp_baseline,
        "x01 options hold",
    )?;
    assert_eq_delivery(
        &delivery_state(&mut ctx.client, &delivery.target, user)?,
        &delivery_baseline,
        "x01 options hold",
    )?;
    let _ = crate::options::cancel_order(
        &mut ctx.client,
        &options.symbol,
        &options_id,
        order_timeout,
        poll_interval,
        "x01 options cancel",
    )?;
    wait_account_oracle(
        &mut ctx.client,
        &options.symbol,
        user,
        options.contract_id,
        &options_baseline,
        order_timeout,
        poll_interval,
        "x01 options cancel release",
    )?;

    // ------------------------------------------------------------ per-product histories isolation
    let delivery_history = crate::delivery::orders(&mut ctx.client, &delivery.symbol, user, 200)?;
    ensure(
        delivery_history.iter().all(|row| {
            row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_none_or(|cid| cid != spot_cid && cid != perp_cid && cid != options_cid)
        }),
        "delivery history leaked cross-product client ids",
    )?;
    let options_history = crate::options::orders(&mut ctx.client, &options.symbol, user, false, 200)?;
    ensure(
        options_history.iter().all(|row| {
            row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_none_or(|cid| cid != spot_cid && cid != perp_cid && cid != delivery_cid)
        }),
        "options history leaked cross-product client ids",
    )?;
    let spot_history_response = ctx.client.get(
        "/api/v3/allOrders",
        &[
            ("symbol", spot.symbol.clone()),
            ("userId", user.to_string()),
            ("limit", "200".to_string()),
        ],
    )?;
    let spot_history = require_json_array(&spot_history_response, Some(200))?;
    ensure(
        spot_history.iter().all(|row| {
            row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_none_or(|cid| cid != perp_cid && cid != delivery_cid && cid != options_cid)
        }),
        "spot history leaked cross-product client ids",
    )?;

    // ------------------------------------------------------------ underlying aggregation filter
    let (opt_bid, opt_ask) = options_best_bid_ask(&mut ctx.client, &options.symbol)?;
    let buy_ticket = options_ticket(
        &options.symbol,
        user,
        "Buy",
        &decimal_text(opt_ask),
        "1",
        &ctx.client_id("x01-opt-buy"),
        TicketOptions {
            tif: Some("IOC"),
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, buy_row) = place_bound(
        &mut ctx.client,
        &options.symbol,
        &buy_ticket,
        order_timeout,
        poll_interval,
        "x01 options underlying buy",
    )?;
    let buy_id = buy_row["order"]["id"]
        .as_str()
        .ok_or_else(|| Failure::new("x01 option buy missing id"))?
        .to_string();
    let _ = wait_options_order_status(
        &mut ctx.client,
        &options.symbol,
        &buy_id,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "x01 options buy filled",
    )?;
    let under_positions =
        options_positions_underlying(&mut ctx.client, &options.underlying_code, user)?;
    ensure(
        under_positions.iter().any(|row| {
            row.get("position")
                .and_then(|position| position.get("contract"))
                .and_then(Value::as_u64)
                == Some(options.contract_id)
        }),
        format!("underlying positions missing QQQ option contract: {under_positions:?}"),
    )?;
    let other_strike_positions =
        options_positions(&mut ctx.client, &options.other_strike_symbol, user)?;
    ensure(
        other_strike_positions.iter().all(|row| {
            row.get("position")
                .and_then(|position| position.get("contract"))
                .and_then(Value::as_u64)
                != Some(options.contract_id)
        }),
        "symbol-scoped option positions included another contract",
    )?;
    let under_account =
        account_underlying(&mut ctx.client, &options.underlying_code, user)?;
    ensure(
        under_account
            .get("positions")
            .and_then(Value::as_array)
            .is_some_and(|rows| {
                rows.iter().any(|row| {
                    row.get("position")
                        .and_then(|position| position.get("contract"))
                        .and_then(Value::as_u64)
                        == Some(options.contract_id)
                })
            }),
        format!("underlying account missing QQQ position: {under_account}"),
    )?;
    let overview = options_overview(&mut ctx.client, &options.symbol, user)?;
    ensure(
        overview
            .get("overview")
            .and_then(|ov| ov.get("positions"))
            .and_then(Value::as_array)
            .is_some_and(|rows| !rows.is_empty()),
        "options overview missing QQQ position",
    )?;

    // Close the option long and restore collateral.
    let sell_ticket = options_ticket(
        &options.symbol,
        user,
        "Sell",
        &decimal_text(opt_bid),
        "1",
        &ctx.client_id("x01-opt-sell"),
        TicketOptions {
            tif: Some("IOC"),
            reduce_only: true,
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, sell_row) = place_bound(
        &mut ctx.client,
        &options.symbol,
        &sell_ticket,
        order_timeout,
        poll_interval,
        "x01 options underlying sell",
    )?;
    let sell_id = sell_row["order"]["id"]
        .as_str()
        .ok_or_else(|| Failure::new("x01 option sell missing id"))?
        .to_string();
    let _ = wait_options_order_status(
        &mut ctx.client,
        &options.symbol,
        &sell_id,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "x01 options sell filled",
    )?;
    ensure(
        crate::options::positions(&mut ctx.client, &options.symbol, user)?.is_empty(),
        "x01 option position not flat after sell",
    )?;

    let _ = withdraw_options(ctx, user, &options.symbol, order_timeout, poll_interval)?;
    let _ = withdraw_delivery(
        ctx,
        user,
        &delivery.symbol,
        &delivery.target,
        order_timeout,
        poll_interval,
    )?;
    if let Some(amount) = perp_deposited {
        let id = ctx.client_id("x01-perp-withdraw");
        let response = transfer_request(
            &mut ctx.client,
            user,
            &perp.target,
            "withdraw",
            &decimal_text(amount),
            &id,
            true,
        )?;
        let body = require_json_object(&response, Some(202))?.clone();
        let tid = body["transfer_id"]
            .as_str()
            .ok_or_else(|| Failure::new("x01 perp withdraw missing transfer_id"))?
            .to_string();
        let timeout = ctx.timing().transfer_timeout();
        wait_transfer_complete(&mut ctx.client, user, &tid, Some(&perp.target), timeout, poll_interval)?;
    }
    let _ = place_native;
    Ok(())
}

fn assert_eq_delivery(actual: &PerpAccountState, expected: &PerpAccountState, label: &str) -> TestResult<()> {
    ensure(actual == expected, format!("{label}: delivery account changed: {actual:?} vs {expected:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolation_helpers_compare_snapshots() {
        let state = PerpAccountState {
            available: Decimal::from(1),
            held: Decimal::ZERO,
            size: Decimal::ZERO,
            entry_price: Decimal::ZERO,
            margin: Decimal::ZERO,
            realized_pnl: Decimal::ZERO,
            liquidation_price: Decimal::ZERO,
        };
        assert!(assert_perp_eq(&state, &state, "same").is_ok());
        assert!(assert_eq_delivery(&state, &state, "same").is_ok());
        let mut other = state.clone();
        other.available = Decimal::from(2);
        assert!(assert_perp_eq(&other, &state, "diff").is_err());
        let map = std::collections::BTreeMap::new();
        assert!(assert_spot_eq(&map, &map, "same").is_ok());
    }
}
