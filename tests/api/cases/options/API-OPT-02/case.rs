// API-OPT-02: Options limit order lifecycle, TIF matrix, amend/cancel and fees.

use rust_decimal::Decimal;
use serde_json::Value;

use crate::assertions::{
    Failure, TestResult, ensure, expect_legacy_error, require_json_object,
};
use crate::fixtures::isolation_user;
use crate::flows::value_decimal;
use crate::options::{
    account_oracle, account_numbers, amend_order, best_bid_ask, cancel_order, cleanup_options,
    deposit_collateral, interior_price, mark, next_interior_tick, order, place_bound,
    position_oracle, positions, quote, ticket, wait_account_oracle, wait_order_status,
    withdraw_all_collateral, TicketOptions,
};
use crate::oracle::{
    OptionAccountOracle, OptionPositionOracle, decimal_text, fixed_raw_mul, option_apply_fill,
    parse_decimal_str,
};
use crate::stack::TestContext;

pub const CASE_ID: &str = "API-OPT-02";
pub const CASE_NAME: &str = "Limit order lifecycle and TIF";
pub const SUITE: &str = "options";
pub const DESCRIPTION: &str =
    "Options LIMIT GTC rest/amend/cancel with exact premium+fee holds, maker/taker full and partial fills with exact linear premium/fee/PnL accounting, reduce-only close, IOC no-fill, FOK unfillable preflight, GTX/post-only crossing rejection and non-crossing rest, plus amend rejection restoring terms.";

fn order_id(row: &Value) -> TestResult<String> {
    row.get("order")
        .and_then(|order| order.get("id"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| Failure::new(format!("options order row missing order.id: {row}")))
}

fn fresh_interior(ctx: &mut TestContext, symbol: &str, tick: Decimal) -> TestResult<Decimal> {
    let (bid, ask) = best_bid_ask(&mut ctx.client, symbol)?;
    interior_price(bid, ask, tick)
}

fn buy_quote_hold(
    ctx: &mut TestContext,
    symbol: &str,
    user: u64,
    price: Decimal,
    volume: Decimal,
    multiplier: Decimal,
    taker_rate: Decimal,
) -> TestResult<(Decimal, Decimal, String)> {
    let price_text = decimal_text(price);
    let volume_text = decimal_text(volume);
    let response = quote(
        &mut ctx.client,
        symbol,
        user,
        "BUY",
        &price_text,
        &volume_text,
        false,
        None,
        None,
    )?;
    let body = Value::Object(require_json_object(&response, Some(200))?.clone());
    let premium = fixed_raw_mul(fixed_raw_mul(price, multiplier)?, volume)?;
    let fee = fixed_raw_mul(premium, taker_rate)?;
    let required = premium + fee;
    ensure(
        value_decimal(&body, "premium")? == premium
            && value_decimal(&body, "fee")? == fee
            && value_decimal(&body, "required_hold")? == required,
        format!("options BUY quote mismatch: {body}"),
    )?;
    Ok((premium, required, price_text))
}

fn flatten_realized(mut state: OptionAccountOracle) -> OptionAccountOracle {
    if state.position.size.is_zero() && state.position.margin.is_zero() {
        state.position = OptionPositionOracle::default();
    }
    state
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
    ensure(user != other, "options lifecycle users must differ")?;
    let prefix = "-opt02-";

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
        ctx.profile.known_gaps.options_private_auth_unconfigured_on_quickstart
            || ctx.eapi_credentials().is_some(),
        "options private auth fixture expectation mismatch",
    )?;
    deposit_collateral(ctx, user, symbol, "40000", "opt02-user-deposit")?;
    deposit_collateral(ctx, other, symbol, "40000", "opt02-other-deposit")?;
    let base_user = account_oracle(&mut ctx.client, symbol, user, contract_id)?;
    let base_other = account_oracle(&mut ctx.client, symbol, other, contract_id)?;
    ensure(
        base_user.available == Decimal::from(40000)
            && base_other.available == Decimal::from(40000)
            && base_user.held.is_zero()
            && base_other.held.is_zero(),
        format!("options lifecycle baseline mismatch: user={base_user:?} other={base_other:?}"),
    )?;

    // ------------------------------------------------------------ GTC rest + amend + cancel
    let p1 = fresh_interior(ctx, symbol, tick)?;
    let (_, _premium1, _) = buy_quote_hold(
        ctx,
        symbol,
        user,
        p1,
        Decimal::ONE,
        multiplier,
        taker_rate,
    )?;
    let cid1 = ctx.client_id("opt02-rest");
    let payload1 = ticket(
        symbol,
        user,
        "Buy",
        &decimal_text(p1),
        "1",
        &cid1,
        TicketOptions {
            tif: Some("GTC"),
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, row1) = place_bound(
        &mut ctx.client,
        symbol,
        &payload1,
        order_timeout,
        poll_interval,
        "opt02 GTC rest",
    )?;
    let id1 = order_id(&row1)?;
    let (_, hold1, _) =
        buy_quote_hold(ctx, symbol, user, p1, Decimal::ONE, multiplier, taker_rate)?;
    ensure(
        row1.get("status").and_then(Value::as_str) == Some("NEW")
            && value_decimal(&row1["order"], "price")? == p1
            && value_decimal(&row1["order"], "volume")? == Decimal::ONE
            && value_decimal(&row1["order"], "hold_amount")? == hold1,
        format!("opt02 GTC rest row mismatch: {row1}"),
    )?;
    let after_rest = OptionAccountOracle {
        available: base_user.available - hold1,
        held: hold1,
        position: base_user.position,
    };
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        user,
        contract_id,
        &after_rest,
        order_timeout,
        poll_interval,
        "opt02 GTC hold",
    )?;

    // Amend price and double volume.
    let (bid, ask) = best_bid_ask(&mut ctx.client, symbol)?;
    let p1_amend = next_interior_tick(p1, bid, ask, tick)?;
    let amended = amend_order(
        &mut ctx.client,
        symbol,
        &id1,
        &decimal_text(p1_amend),
        "2",
        order_timeout,
        poll_interval,
        "opt02 amend",
    )?;
    ensure(
        amended.get("status").and_then(Value::as_str) == Some("NEW")
            && value_decimal(&amended["order"], "price")? == p1_amend
            && value_decimal(&amended["order"], "volume")? == Decimal::from(2),
        format!("opt02 amended order mismatch: {amended}"),
    )?;
    let (_, hold2, _) = buy_quote_hold(
        ctx,
        symbol,
        user,
        p1_amend,
        Decimal::from(2),
        multiplier,
        taker_rate,
    )?;
    let after_amend = OptionAccountOracle {
        available: base_user.available - hold2,
        held: hold2,
        position: base_user.position,
    };
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        user,
        contract_id,
        &after_amend,
        order_timeout,
        poll_interval,
        "opt02 amend hold",
    )?;
    let bad_amend = ctx.client.post_json(
        &format!("/options/v1/orders/{id1}/amend?symbol={symbol}&wait_ms=2000"),
        &serde_json::json!({"price": "1.234", "volume": "2"}),
        true,
    )?;
    expect_legacy_error(&bad_amend, 400, -1013, "options_invalid_order", None)?;
    let unchanged = order(&mut ctx.client, symbol, &id1)?;
    ensure(
        unchanged.get("status").and_then(Value::as_str) == Some("NEW")
            && value_decimal(&unchanged["order"], "price")? == p1_amend
            && value_decimal(&unchanged["order"], "volume")? == Decimal::from(2)
            && account_oracle(&mut ctx.client, symbol, user, contract_id)? == after_amend,
        "failed options amend changed terms or account",
    )?;
    let cancelled = cancel_order(
        &mut ctx.client,
        symbol,
        &id1,
        order_timeout,
        poll_interval,
        "opt02 cancel rest",
    )?;
    ensure(
        cancelled.get("status").and_then(Value::as_str) == Some("CANCELED"),
        format!("opt02 cancel mismatch: {cancelled}"),
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        user,
        contract_id,
        &base_user,
        order_timeout,
        poll_interval,
        "opt02 cancel releases hold",
    )?;

    // ------------------------------------------------------------ maker/taker full fill + close
    let fill_price = fresh_interior(ctx, symbol, tick)?;
    let fill_text = decimal_text(fill_price);
    let maker_cid = ctx.client_id("opt02-maker-buy");
    let maker_ticket = ticket(
        symbol,
        user,
        "Buy",
        &fill_text,
        "1",
        &maker_cid,
        TicketOptions {
            tif: Some("GTC"),
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, maker_row) = place_bound(
        &mut ctx.client,
        symbol,
        &maker_ticket,
        order_timeout,
        poll_interval,
        "opt02 maker buy",
    )?;
    let maker_id = order_id(&maker_row)?;
    let taker_cid = ctx.client_id("opt02-taker-sell");
    let taker_ticket = ticket(
        symbol,
        other,
        "Sell",
        &fill_text,
        "1",
        &taker_cid,
        TicketOptions {
            tif: Some("IOC"),
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, taker_row) = place_bound(
        &mut ctx.client,
        symbol,
        &taker_ticket,
        order_timeout,
        poll_interval,
        "opt02 taker sell",
    )?;
    let taker_id = order_id(&taker_row)?;
    let maker_filled = wait_order_status(
        &mut ctx.client,
        symbol,
        &maker_id,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "opt02 maker filled",
    )?;
    let taker_filled = wait_order_status(
        &mut ctx.client,
        symbol,
        &taker_id,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "opt02 taker filled",
    )?;
    let im_other = value_decimal(&taker_filled["order"], "im_per_contract")?;
    let premium1 = fixed_raw_mul(fixed_raw_mul(fill_price, multiplier)?, Decimal::ONE)?;
    let taker_fee1 = fixed_raw_mul(premium1, taker_rate)?;
    let user_long = option_apply_fill(
        base_user,
        Decimal::ONE,
        fill_price,
        multiplier,
        Decimal::ZERO,
        Decimal::ZERO,
    )?;
    let other_short = option_apply_fill(
        base_other,
        Decimal::from(-1),
        fill_price,
        multiplier,
        taker_fee1,
        im_other,
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        user,
        contract_id,
        &user_long,
        order_timeout,
        poll_interval,
        "opt02 user long fill",
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        other,
        contract_id,
        &other_short,
        order_timeout,
        poll_interval,
        "opt02 other short fill",
    )?;
    ensure(
        maker_filled["order"].get("filled_volume").and_then(Value::as_str) == Some("1")
            && taker_filled["order"].get("filled_volume").and_then(Value::as_str) == Some("1")
            && value_decimal(&taker_filled["order"], "im_per_contract")? > Decimal::ZERO,
        "opt02 fill rows mismatch",
    )?;

    // Close both at a second interior price.
    let exit_price = fresh_interior(ctx, symbol, tick)?;
    let exit_text = decimal_text(exit_price);
    let close_maker_cid = ctx.client_id("opt02-close-maker-sell");
    let close_maker_ticket = ticket(
        symbol,
        user,
        "Sell",
        &exit_text,
        "1",
        &close_maker_cid,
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
        &close_maker_ticket,
        order_timeout,
        poll_interval,
        "opt02 close maker sell",
    )?;
    let close_maker_id = order_id(&close_maker_row)?;
    let close_taker_cid = ctx.client_id("opt02-close-taker-buy");
    let close_taker_ticket = ticket(
        symbol,
        other,
        "Buy",
        &exit_text,
        "1",
        &close_taker_cid,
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
        &close_taker_ticket,
        order_timeout,
        poll_interval,
        "opt02 close taker buy",
    )?;
    let close_taker_id = order_id(&close_taker_row)?;
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        &close_maker_id,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "opt02 close maker filled",
    )?;
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        &close_taker_id,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "opt02 close taker filled",
    )?;
    let premium2 = fixed_raw_mul(fixed_raw_mul(exit_price, multiplier)?, Decimal::ONE)?;
    let taker_fee2 = fixed_raw_mul(premium2, taker_rate)?;
    let user_flat = flatten_realized(option_apply_fill(
        user_long,
        Decimal::from(-1),
        exit_price,
        multiplier,
        Decimal::ZERO,
        Decimal::ZERO,
    )?);
    let other_flat = flatten_realized(option_apply_fill(
        other_short,
        Decimal::ONE,
        exit_price,
        multiplier,
        taker_fee2,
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
        "opt02 user flat after close",
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        other,
        contract_id,
        &other_flat,
        order_timeout,
        poll_interval,
        "opt02 other flat after close",
    )?;

    // ------------------------------------------------------------ partial fill + cancel remainder
    let partial_price = fresh_interior(ctx, symbol, tick)?;
    let partial_text = decimal_text(partial_price);
    let partial_cid = ctx.client_id("opt02-partial-buy");
    let partial_ticket = ticket(
        symbol,
        user,
        "Buy",
        &partial_text,
        "2",
        &partial_cid,
        TicketOptions {
            tif: Some("GTC"),
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, partial_row) = place_bound(
        &mut ctx.client,
        symbol,
        &partial_ticket,
        order_timeout,
        poll_interval,
        "opt02 partial rest buy",
    )?;
    let partial_id = order_id(&partial_row)?;
    let partial_take_cid = ctx.client_id("opt02-partial-sell");
    let partial_take_ticket = ticket(
        symbol,
        other,
        "Sell",
        &partial_text,
        "1",
        &partial_take_cid,
        TicketOptions {
            tif: Some("IOC"),
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, partial_take_row) = place_bound(
        &mut ctx.client,
        symbol,
        &partial_take_ticket,
        order_timeout,
        poll_interval,
        "opt02 partial taker sell",
    )?;
    let partial_take_id = order_id(&partial_take_row)?;
    let partial_state = wait_order_status(
        &mut ctx.client,
        symbol,
        &partial_id,
        &["PARTIALLY_FILLED"],
        order_timeout,
        poll_interval,
        "opt02 partial maker state",
    )?;
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        &partial_take_id,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "opt02 partial taker filled",
    )?;
    ensure(
        partial_state["order"].get("filled_volume").and_then(Value::as_str) == Some("1"),
        format!("opt02 partial fill row mismatch: {partial_state}"),
    )?;
    let partial_take_final = order(&mut ctx.client, symbol, &partial_take_id)?;
    let im_partial_other = value_decimal(&partial_take_final["order"], "im_per_contract")?;
    let partial_premium =
        fixed_raw_mul(fixed_raw_mul(partial_price, multiplier)?, Decimal::ONE)?;
    let partial_take_fee = fixed_raw_mul(partial_premium, taker_rate)?;
    let user_after_partial = option_apply_fill(
        user_flat,
        Decimal::ONE,
        partial_price,
        multiplier,
        Decimal::ZERO,
        Decimal::ZERO,
    )?;
    let other_after_partial = option_apply_fill(
        other_flat,
        Decimal::from(-1),
        partial_price,
        multiplier,
        partial_take_fee,
        im_partial_other,
    )?;
    let cancelled_rest = cancel_order(
        &mut ctx.client,
        symbol,
        &partial_id,
        order_timeout,
        poll_interval,
        "opt02 cancel partial remainder",
    )?;
    ensure(
        cancelled_rest.get("status").and_then(Value::as_str) == Some("CANCELED")
            && cancelled_rest["order"].get("filled_volume").and_then(Value::as_str) == Some("1"),
        format!("opt02 partial remainder cancel mismatch: {cancelled_rest}"),
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        user,
        contract_id,
        &user_after_partial,
        order_timeout,
        poll_interval,
        "opt02 user partial fill account",
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        other,
        contract_id,
        &other_after_partial,
        order_timeout,
        poll_interval,
        "opt02 other partial fill account",
    )?;

    // Close residual positions flat using crossing reduce-only IOC/GTC.
    let final_price = fresh_interior(ctx, symbol, tick)?;
    let final_text = decimal_text(final_price);
    let close2_maker_cid = ctx.client_id("opt02-close2-maker");
    let close2_maker = ticket(
        symbol,
        user,
        "Sell",
        &final_text,
        "1",
        &close2_maker_cid,
        TicketOptions {
            tif: Some("GTC"),
            reduce_only: true,
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, close2_maker_row) = place_bound(
        &mut ctx.client,
        symbol,
        &close2_maker,
        order_timeout,
        poll_interval,
        "opt02 close2 maker sell",
    )?;
    let close2_maker_id = order_id(&close2_maker_row)?;
    let close2_taker_cid = ctx.client_id("opt02-close2-taker");
    let close2_taker = ticket(
        symbol,
        other,
        "Buy",
        &final_text,
        "1",
        &close2_taker_cid,
        TicketOptions {
            tif: Some("IOC"),
            reduce_only: true,
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, close2_taker_row) = place_bound(
        &mut ctx.client,
        symbol,
        &close2_taker,
        order_timeout,
        poll_interval,
        "opt02 close2 taker buy",
    )?;
    let close2_taker_id = order_id(&close2_taker_row)?;
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        &close2_maker_id,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "opt02 close2 maker filled",
    )?;
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        &close2_taker_id,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "opt02 close2 taker filled",
    )?;
    let final_premium = fixed_raw_mul(fixed_raw_mul(final_price, multiplier)?, Decimal::ONE)?;
    let final_taker_fee = fixed_raw_mul(final_premium, taker_rate)?;
    let user_final = flatten_realized(option_apply_fill(
        user_after_partial,
        Decimal::from(-1),
        final_price,
        multiplier,
        Decimal::ZERO,
        Decimal::ZERO,
    )?);
    let other_final = flatten_realized(option_apply_fill(
        other_after_partial,
        Decimal::ONE,
        final_price,
        multiplier,
        final_taker_fee,
        Decimal::ZERO,
    )?);
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        user,
        contract_id,
        &user_final,
        order_timeout,
        poll_interval,
        "opt02 user final flat",
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        other,
        contract_id,
        &other_final,
        order_timeout,
        poll_interval,
        "opt02 other final flat",
    )?;
    ensure(
        positions(&mut ctx.client, symbol, user)?.is_empty()
            && positions(&mut ctx.client, symbol, other)?.is_empty(),
        "opt02 positions not flat after closes",
    )?;

    // ------------------------------------------------------------ IOC no-fill, FOK, GTX/post-only
    let mark_view = mark(&mut ctx.client, symbol)?;
    let mark_value = value_decimal(&mark_view, "markPrice")?;
    let non_cross = crate::oracle::floor_multiple(
        mark_value * Decimal::from_str_exact("0.96").unwrap(),
        tick,
    )?;
    let non_cross_text = decimal_text(non_cross);
    let before_tif = account_oracle(&mut ctx.client, symbol, other, contract_id)?;

    let ioc_cid = ctx.client_id("opt02-ioc-nofill");
    let ioc_ticket = ticket(
        symbol,
        other,
        "Buy",
        &non_cross_text,
        "1",
        &ioc_cid,
        TicketOptions {
            tif: Some("IOC"),
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, ioc_row) = place_bound(
        &mut ctx.client,
        symbol,
        &ioc_ticket,
        order_timeout,
        poll_interval,
        "opt02 IOC no-fill",
    )?;
    let ioc_final = wait_order_status(
        &mut ctx.client,
        symbol,
        &order_id(&ioc_row)?,
        &["CANCELED"],
        order_timeout,
        poll_interval,
        "opt02 IOC canceled",
    )?;
    ensure(
        ioc_final["order"].get("filled_volume").and_then(Value::as_str) == Some("0")
            && account_oracle(&mut ctx.client, symbol, other, contract_id)? == before_tif,
        format!("opt02 IOC no-fill mismatch: {ioc_final}"),
    )?;

    let fok_cid = ctx.client_id("opt02-fok-nofill");
    let fok_ticket = ticket(
        symbol,
        other,
        "Buy",
        &non_cross_text,
        "1",
        &fok_cid,
        TicketOptions {
            tif: Some("FOK"),
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, fok_row) = place_bound(
        &mut ctx.client,
        symbol,
        &fok_ticket,
        order_timeout,
        poll_interval,
        "opt02 FOK unfillable",
    )?;
    let fok_final = crate::options::wait_order_terminal(
        &mut ctx.client,
        symbol,
        &order_id(&fok_row)?,
        order_timeout,
        poll_interval,
        "opt02 FOK terminal",
    )?;
    ensure(
        matches!(
            fok_final.get("status").and_then(Value::as_str),
            Some("CANCELED" | "REJECTED" | "EXPIRED")
        ) && fok_final["order"].get("filled_volume").and_then(Value::as_str) == Some("0")
            && account_oracle(&mut ctx.client, symbol, other, contract_id)? == before_tif,
        format!("opt02 FOK no-fill mismatch: {fok_final}"),
    )?;

    // GTX (post-only) non-crossing rests, then crossing post-only fails without fill.
    let (bid, ask) = best_bid_ask(&mut ctx.client, symbol)?;
    let gtx_price = interior_price(bid, ask, tick)?;
    let gtx_cid = ctx.client_id("opt02-gtx-rest");
    let gtx_ticket = ticket(
        symbol,
        other,
        "Buy",
        &decimal_text(gtx_price),
        "1",
        &gtx_cid,
        TicketOptions {
            tif: Some("GTX"),
            post_only: true,
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, gtx_row) = place_bound(
        &mut ctx.client,
        symbol,
        &gtx_ticket,
        order_timeout,
        poll_interval,
        "opt02 GTX rest",
    )?;
    ensure(
        gtx_row.get("status").and_then(Value::as_str) == Some("NEW"),
        format!("opt02 GTX rest mismatch: {gtx_row}"),
    )?;
    let _ = cancel_order(
        &mut ctx.client,
        symbol,
        &order_id(&gtx_row)?,
        order_timeout,
        poll_interval,
        "opt02 GTX cancel",
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        other,
        contract_id,
        &before_tif,
        order_timeout,
        poll_interval,
        "opt02 GTX release",
    )?;

    let crossing_price = ask + tick;
    let gtx_cross_cid = ctx.client_id("opt02-gtx-cross");
    let gtx_cross_ticket = ticket(
        symbol,
        other,
        "Buy",
        &decimal_text(crossing_price),
        "1",
        &gtx_cross_cid,
        TicketOptions {
            tif: Some("GTX"),
            post_only: true,
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let cross_response = ctx.client.post_json("/options/v1/orders", &gtx_cross_ticket, true)?;
    if matches!(cross_response.status, 200 | 202) && cross_response.is_json() {
        let cross_order_id = cross_response
            .body
            .get("order_id")
            .and_then(Value::as_str)
            .ok_or_else(|| Failure::new("opt02 GTX crossing missing order_id"))?
            .to_string();
        let row = crate::options::wait_order_terminal(
            &mut ctx.client,
            symbol,
            &cross_order_id,
            order_timeout,
            poll_interval,
            "opt02 GTX crossing terminal",
        )?;
        ensure(
            matches!(
                row.get("status").and_then(Value::as_str),
                Some("REJECTED" | "CANCELED" | "EXPIRED")
            ) && row["order"].get("filled_volume").and_then(Value::as_str) == Some("0"),
            format!("opt02 GTX crossing should not fill: {row}"),
        )?;
    } else {
        ensure(
            cross_response.status == 400,
            format!("opt02 GTX crossing unexpected status: {}", cross_response.summary()),
        )?;
    }
    ensure(
        account_oracle(&mut ctx.client, symbol, other, contract_id)? == before_tif,
        "opt02 GTX crossing mutated account",
    )?;

    // Invalid reduce-only flat rejection.
    let invalid_ro = ticket(
        symbol,
        other,
        "Sell",
        &decimal_text(non_cross),
        "1",
        &ctx.client_id("opt02-ro-flat"),
        TicketOptions {
            tif: Some("GTC"),
            reduce_only: true,
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let response = ctx.client.post_json("/options/v1/orders", &invalid_ro, true)?;
    expect_legacy_error(&response, 400, -1013, "options_invalid_order", None)?;

    let _ = withdraw_all_collateral(ctx, user, symbol, order_timeout, poll_interval)?;
    let _ = withdraw_all_collateral(ctx, other, symbol, order_timeout, poll_interval)?;
    let _ = account_numbers;
    let _ = position_oracle;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn order_row_and_oracle_helpers_work() {
        let row = json!({"order": {"id": "123", "price": "38.65"}});
        assert_eq!(order_id(&row).unwrap(), "123");
        assert!(order_id(&json!({})).is_err());
        let flat = OptionAccountOracle {
            available: Decimal::from(1),
            held: Decimal::ZERO,
            position: OptionPositionOracle {
                size: Decimal::ZERO,
                entry_price: Decimal::ZERO,
                margin: Decimal::ZERO,
                realized_pnl: Decimal::from(5),
            },
        };
        assert_eq!(flatten_realized(flat).position, OptionPositionOracle::default());
    }
}
