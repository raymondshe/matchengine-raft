// API-OPT-03: Options margin/leverage extensions, expected risk epoch and liability reads.

use rust_decimal::Decimal;
use serde_json::Value;

use crate::assertions::{
    Failure, TestResult, ensure, expect_legacy_error, require_json_object,
};
use crate::fixtures::isolation_user;
use crate::flows::value_decimal;
use crate::options::{
    account, account_oracle, account_numbers, best_bid_ask, cancel_order, cleanup_options,
    deposit_collateral, interior_price, margin, mark, place_bound, positions, position_row,
    quote, ticket, wait_account_oracle, withdraw_all_collateral, TicketOptions,
};
use crate::oracle::{
    OptionAccountOracle, OptionPositionOracle, decimal_text, fixed_raw_div, fixed_raw_mul,
    option_apply_fill, parse_decimal_str,
};
use crate::stack::TestContext;

pub const CASE_ID: &str = "API-OPT-03";
pub const CASE_NAME: &str = "Market extension and margin extensions";
pub const SUITE: &str = "options";
pub const DESCRIPTION: &str =
    "Native leverage/margin-mode bounds (standard and market-maker capped by contract maxLeverage), SELL quote formula and risk-epoch field, max_initial_margin quote-exceeded gate, stale/future expected_risk_epoch rejection, paid-in-full BUY ignoring expected epoch, insufficient collateral rejection, arbitrary-market-maker short position risk/liability read-back, and pinned eapi-only MARKET extension.";

fn flat(state: OptionAccountOracle) -> OptionAccountOracle {
    if state.position.size.is_zero() && state.position.margin.is_zero() {
        let mut state = state;
        state.position = OptionPositionOracle::default();
        state
    } else {
        state
    }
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
    let prefix = "-opt03-";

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
    for gap in [
        "options-market-extension-eapi-only",
        "options-pricer-stale-checkpoint-fixture-required",
    ] {
        ensure(
            ctx.manifest.known_gaps.iter().any(|entry| entry.id == gap),
            format!("manifest missing options extension gap {gap}"),
        )?;
    }
    ensure(
        ctx.profile.known_gaps.options_private_auth_unconfigured_on_quickstart
            || ctx.eapi_credentials().is_some(),
        "options private auth expectation mismatch",
    )?;
    let eapi_order = ctx.client.post_form(
        "/eapi/v1/order",
        &[
            ("symbol", symbol.to_string()),
            ("side", "BUY".to_string()),
            ("type", "MARKET".to_string()),
            ("quantity", "1".to_string()),
        ],
    )?;
    ensure(
        eapi_order.status == 401,
        format!("unsigned eapi MARKET order should be 401: {}", eapi_order.summary()),
    )?;

    deposit_collateral(ctx, user, symbol, "20000", "opt03-user-deposit")?;
    let base_user = account_oracle(&mut ctx.client, symbol, user, contract_id)?;
    let base_other = account_oracle(&mut ctx.client, symbol, other, contract_id)?;
    ensure(
        base_user.available == Decimal::from(20000)
            && base_other.available.is_zero()
            && base_user.held.is_zero(),
        format!("opt03 baseline mismatch: user={base_user:?} other={base_other:?}"),
    )?;

    let mark_view = mark(&mut ctx.client, symbol)?;
    let mark_price = value_decimal(&mark_view, "markPrice")?;
    let price = crate::oracle::floor_multiple(
        mark_price * Decimal::from_str_exact("0.98").unwrap(),
        tick,
    )?;
    let price_text = decimal_text(price);
    let premium = fixed_raw_mul(fixed_raw_mul(price, multiplier)?, Decimal::ONE)?;
    let fee = fixed_raw_mul(premium, taker_rate)?;

    // ------------------------------------------------------------ quote/leverage/margin bounds
    let quote_standard = quote(
        &mut ctx.client,
        symbol,
        user,
        "SELL",
        &price_text,
        "1",
        false,
        Some(1),
        Some("standard"),
    )?;
    let q1 = Value::Object(require_json_object(&quote_standard, Some(200))?.clone());
    let quote_leverage_5 = quote(
        &mut ctx.client,
        symbol,
        user,
        "SELL",
        &price_text,
        "1",
        false,
        Some(5),
        Some("standard"),
    )?;
    let q5 = Value::Object(require_json_object(&quote_leverage_5, Some(200))?.clone());
    ensure(
        value_decimal(&q1, "initial_margin")? > value_decimal(&q5, "initial_margin")?
            && value_decimal(&q5, "initial_margin")? > Decimal::ZERO
            && value_decimal(&q5, "fee")? == fee
            && value_decimal(&q5, "required_hold")?
                == value_decimal(&q5, "initial_margin")? + fee
            && value_decimal(&q5, "effective_leverage")?
                == fixed_raw_div(
                    value_decimal(&q5, "premium")?,
                    value_decimal(&q5, "required_hold")?,
                )?
            && value_decimal(&q5, "premium")? == premium,
        format!("options SELL quote mismatch: q1={q1} q5={q5}"),
    )?;
    let quote_mm5 = quote(
        &mut ctx.client,
        symbol,
        user,
        "SELL",
        &price_text,
        "1",
        false,
        Some(5),
        Some("market_maker"),
    )?;
    let _ = require_json_object(&quote_mm5, Some(200))?;
    for (label, leverage, mode) in [
        ("standard-cap", 6u32, "standard"),
        ("market-maker-cap", 6u32, "market_maker"),
        ("market-maker-8", 8u32, "market_maker"),
    ] {
        let response = quote(
            &mut ctx.client,
            symbol,
            user,
            "SELL",
            &price_text,
            "1",
            false,
            Some(leverage),
            Some(mode),
        )?;
        let _ = label;
        expect_legacy_error(
            &response,
            400,
            -2010,
            "options_leverage_above_cap",
            None,
        )?;
    }
    let bad_mode = quote(
        &mut ctx.client,
        symbol,
        user,
        "SELL",
        &price_text,
        "1",
        false,
        Some(1),
        Some("bogus"),
    )?;
    expect_legacy_error(&bad_mode, 400, -1100, "bad_request", Some("marginMode"))?;

    // ------------------------------------------------------------ max_initial_margin gate
    let too_small_cid = ctx.client_id("opt03-max-im-small");
    let too_small = ticket(
        symbol,
        user,
        "Sell",
        &price_text,
        "1",
        &too_small_cid,
        TicketOptions {
            tif: Some("GTC"),
            margin_mode: Some("standard"),
            leverage: Some(5),
            max_initial_margin: Some("1"),
            expected_risk_epoch: Some(q5.get("risk_epoch").and_then(Value::as_u64).ok_or_else(|| Failure::new("quote missing risk_epoch"))?),
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let response = ctx.client.post_json("/options/v1/orders", &too_small, true)?;
    expect_legacy_error(&response, 400, -2010, "options_quote_exceeded", None)?;
    ensure(
        account_oracle(&mut ctx.client, symbol, user, contract_id)? == base_user,
        "max_initial_margin rejection mutated account",
    )?;

    // ------------------------------------------------------------ expected risk epoch gates
    let epoch = q5.get("risk_epoch").and_then(Value::as_u64).ok_or_else(|| Failure::new("quote missing risk_epoch"))?;
    let max_im_large = decimal_text(value_decimal(&q5, "initial_margin")? * Decimal::from(2));
    for (label, expected_epoch) in [
        ("future", epoch + 1),
        ("stale", epoch.saturating_sub(6)),
    ] {
        let payload = ticket(
            symbol,
            user,
            "Sell",
            &price_text,
            "1",
            &ctx.client_id(&format!("opt03-epoch-{label}")),
            TicketOptions {
                tif: Some("GTC"),
                margin_mode: Some("standard"),
                leverage: Some(5),
                max_initial_margin: Some(&max_im_large),
                expected_risk_epoch: Some(expected_epoch),
                wait_ms: Some(2_000),
                ..Default::default()
            },
        );
        let response = ctx.client.post_json("/options/v1/orders", &payload, true)?;
        expect_legacy_error(&response, 400, -2010, "options_stale_risk", None)?;
        ensure(
            account_oracle(&mut ctx.client, symbol, user, contract_id)? == base_user,
            format!("expected epoch {label} rejection mutated account"),
        )?;
    }

    // Paid-in-full BUY ignores expected epoch and max_initial_margin risk gating.
    let buy_epoch_payload = ticket(
        symbol,
        user,
        "Buy",
        &price_text,
        "1",
        &ctx.client_id("opt03-buy-old-epoch"),
        TicketOptions {
            tif: Some("GTC"),
            expected_risk_epoch: Some(1),
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, buy_row) = place_bound(
        &mut ctx.client,
        symbol,
        &buy_epoch_payload,
        order_timeout,
        poll_interval,
        "opt03 buy ignores expected epoch",
    )?;
    ensure(
        buy_row.get("status").and_then(Value::as_str) == Some("NEW"),
        format!("buy with old expected epoch should rest: {buy_row}"),
    )?;
    let buy_id = buy_row["order"]["id"]
        .as_str()
        .ok_or_else(|| Failure::new("opt03 buy missing id"))?
        .to_string();
    let _ = cancel_order(
        &mut ctx.client,
        symbol,
        &buy_id,
        order_timeout,
        poll_interval,
        "opt03 buy cancel",
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        user,
        contract_id,
        &base_user,
        order_timeout,
        poll_interval,
        "opt03 buy cancel release",
    )?;

    let _ = positions(&mut ctx.client, symbol, other)?;
    let _ = position_row;

    // ------------------------------------------------------------ insufficient collateral
    let insufficient = ticket(
        symbol,
        other,
        "Buy",
        &price_text,
        "1",
        &ctx.client_id("opt03-insufficient"),
        TicketOptions {
            tif: Some("GTC"),
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let response = ctx.client.post_json("/options/v1/orders", &insufficient, true)?;
    expect_legacy_error(&response, 400, -2018, "options_insufficient_collateral", None)?;
    ensure(
        account_oracle(&mut ctx.client, symbol, other, contract_id)? == base_other,
        "insufficient collateral rejection mutated account",
    )?;
    deposit_collateral(ctx, other, symbol, "20000", "opt03-other-deposit")?;
    let funded_other = account_oracle(&mut ctx.client, symbol, other, contract_id)?;
    ensure(
        funded_other.available == Decimal::from(20000) && funded_other.held.is_zero(),
        format!("opt03 other funding mismatch: {funded_other:?}"),
    )?;

    // ------------------------------------------------------------ short risk/liability read-back
    let (bid, ask) = best_bid_ask(&mut ctx.client, symbol)?;
    let fill_price = interior_price(bid, ask, tick)?;
    let fill_text = decimal_text(fill_price);
    let short_quote = quote(
        &mut ctx.client,
        symbol,
        user,
        "SELL",
        &fill_text,
        "1",
        false,
        Some(5),
        Some("market_maker"),
    )?;
    let short_q = Value::Object(require_json_object(&short_quote, Some(200))?.clone());
    let quote_epoch = short_q.get("risk_epoch").and_then(Value::as_u64).ok_or_else(|| Failure::new("quote missing risk_epoch"))?;
    let short_max_im = decimal_text(value_decimal(&short_q, "initial_margin")? * Decimal::from(10));
    let short_ticket = ticket(
        symbol,
        user,
        "Sell",
        &fill_text,
        "1",
        &ctx.client_id("opt03-short-maker"),
        TicketOptions {
            tif: Some("GTC"),
            margin_mode: Some("market_maker"),
            leverage: Some(5),
            max_initial_margin: Some(&short_max_im),
            expected_risk_epoch: Some(quote_epoch),
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, short_row) = place_bound(
        &mut ctx.client,
        symbol,
        &short_ticket,
        order_timeout,
        poll_interval,
        "opt03 short maker rest",
    )?;
    let short_id = short_row["order"]["id"]
        .as_str()
        .ok_or_else(|| Failure::new("opt03 short missing id"))?
        .to_string();
    let short_take_cid = ctx.client_id("opt03-long-taker");
    let short_take = ticket(
        symbol,
        other,
        "Buy",
        &fill_text,
        "1",
        &short_take_cid,
        TicketOptions {
            tif: Some("IOC"),
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, short_take_row) = place_bound(
        &mut ctx.client,
        symbol,
        &short_take,
        order_timeout,
        poll_interval,
        "opt03 long taker",
    )?;
    let short_take_id = short_take_row["order"]["id"]
        .as_str()
        .ok_or_else(|| Failure::new("opt03 taker missing id"))?
        .to_string();
    let short_filled = crate::options::wait_order_status(
        &mut ctx.client,
        symbol,
        &short_id,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "opt03 short maker filled",
    )?;
    let _ = crate::options::wait_order_status(
        &mut ctx.client,
        symbol,
        &short_take_id,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "opt03 long taker filled",
    )?;
    let im_per_contract = value_decimal(&short_filled["order"], "im_per_contract")?;
    let mm_per_contract = value_decimal(&short_filled["order"], "mm_per_contract")?;
    let fill_premium = fixed_raw_mul(fixed_raw_mul(fill_price, multiplier)?, Decimal::ONE)?;
    let take_fee = fixed_raw_mul(fill_premium, taker_rate)?;
    let user_short = option_apply_fill(
        base_user,
        Decimal::from(-1),
        fill_price,
        multiplier,
        Decimal::ZERO,
        im_per_contract,
    )?;
    let other_long = option_apply_fill(
        funded_other,
        Decimal::ONE,
        fill_price,
        multiplier,
        take_fee,
        Decimal::ZERO,
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        user,
        contract_id,
        &user_short,
        order_timeout,
        poll_interval,
        "opt03 short position accounting",
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        other,
        contract_id,
        &other_long,
        order_timeout,
        poll_interval,
        "opt03 long position accounting",
    )?;
    ensure(
        short_filled["order"].get("requested_leverage").and_then(Value::as_u64) == Some(5)
            && short_filled["order"].get("margin_mode").and_then(Value::as_str)
                == Some("MarketMaker")
            && short_filled["order"]
                .get("risk_epoch")
                .and_then(Value::as_u64)
                .is_some_and(|epoch| epoch > 0),
        format!("opt03 margin extension order projection mismatch: {short_filled}"),
    )?;
    let margin_view = margin(&mut ctx.client, symbol, user)?;
    ensure(
        value_decimal(&margin_view, "initial_margin")? == user_short.position.margin
            && value_decimal(&margin_view, "maintenance_margin")?
                == fixed_raw_mul(mm_per_contract, Decimal::ONE)?
            && value_decimal(&margin_view, "cash")? == user_short.available
            && value_decimal(&margin_view, "health")? > Decimal::ZERO
            && value_decimal(&margin_view, "health")? < Decimal::from(1000)
            && value_decimal(&margin_view, "margin_equity")? > Decimal::ZERO
            && margin_view.get("close_only").and_then(Value::as_bool) == Some(false),
        format!("opt03 short margin/liability read-back mismatch: {margin_view}"),
    )?;

    // Close the short and long at a second interior price.
    let (bid2, ask2) = best_bid_ask(&mut ctx.client, symbol)?;
    let close_price = interior_price(bid2, ask2, tick)?;
    let close_text = decimal_text(close_price);
    let close_maker = ticket(
        symbol,
        other,
        "Sell",
        &close_text,
        "1",
        &ctx.client_id("opt03-close-maker"),
        TicketOptions {
            tif: Some("GTC"),
            reduce_only: true,
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, close_maker_row) = place_bound(
        &mut ctx.client,
        symbol,
        &close_maker,
        order_timeout,
        poll_interval,
        "opt03 close maker sell",
    )?;
    let close_maker_id = close_maker_row["order"]["id"]
        .as_str()
        .ok_or_else(|| Failure::new("opt03 close maker missing id"))?
        .to_string();
    let close_taker = ticket(
        symbol,
        user,
        "Buy",
        &close_text,
        "1",
        &ctx.client_id("opt03-close-taker"),
        TicketOptions {
            tif: Some("IOC"),
            reduce_only: true,
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, close_taker_row) = place_bound(
        &mut ctx.client,
        symbol,
        &close_taker,
        order_timeout,
        poll_interval,
        "opt03 close taker buy",
    )?;
    let close_taker_id = close_taker_row["order"]["id"]
        .as_str()
        .ok_or_else(|| Failure::new("opt03 close taker missing id"))?
        .to_string();
    let _ = crate::options::wait_order_status(
        &mut ctx.client,
        symbol,
        &close_maker_id,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "opt03 close maker filled",
    )?;
    let _ = crate::options::wait_order_status(
        &mut ctx.client,
        symbol,
        &close_taker_id,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "opt03 close taker filled",
    )?;
    let close_premium = fixed_raw_mul(fixed_raw_mul(close_price, multiplier)?, Decimal::ONE)?;
    let close_taker_fee = fixed_raw_mul(close_premium, taker_rate)?;
    let user_flat = flat(option_apply_fill(
        user_short,
        Decimal::ONE,
        close_price,
        multiplier,
        close_taker_fee,
        Decimal::ZERO,
    )?);
    let other_flat = flat(option_apply_fill(
        other_long,
        Decimal::from(-1),
        close_price,
        multiplier,
        Decimal::ZERO,
        Decimal::ZERO,
    )?);
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        user,
        contract_id,
        &user_flat,
        order_timeout,
        poll_interval,
        "opt03 short close flat",
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        other,
        contract_id,
        &other_flat,
        order_timeout,
        poll_interval,
        "opt03 long close flat",
    )?;
    let flat_margin = margin(&mut ctx.client, symbol, user)?;
    ensure(
        value_decimal(&flat_margin, "initial_margin")?.is_zero()
            && value_decimal(&flat_margin, "maintenance_margin")?.is_zero(),
        format!("opt03 flat risk read-back mismatch: {flat_margin}"),
    )?;

    let _ = account(&mut ctx.client, symbol, user)?;
    let _ = account_numbers;
    let _ = withdraw_all_collateral(ctx, user, symbol, order_timeout, poll_interval)?;
    let _ = withdraw_all_collateral(ctx, other, symbol, order_timeout, poll_interval)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_oracle_helper_normalizes_closed_position() {
        let state = OptionAccountOracle {
            available: Decimal::from(10),
            held: Decimal::ZERO,
            position: OptionPositionOracle {
                size: Decimal::ZERO,
                entry_price: Decimal::ZERO,
                margin: Decimal::ZERO,
                realized_pnl: Decimal::from(7),
            },
        };
        assert_eq!(flat(state).position, OptionPositionOracle::default());
        let open = OptionAccountOracle {
            position: OptionPositionOracle {
                size: Decimal::ONE,
                entry_price: Decimal::from(3),
                margin: Decimal::ZERO,
                realized_pnl: Decimal::ZERO,
            },
            ..state
        };
        assert_eq!(flat(open).position.size, Decimal::ONE);
    }
}
