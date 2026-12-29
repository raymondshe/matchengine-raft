// API-DLV-02: Inverse delivery limit/market lifecycle, TIFs, holds and fees.

use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::assertions::{
    Failure, TestResult, ensure, expect_legacy_error, poll_until,
};
use crate::delivery::{
    account_balances, cleanup_delivery, deposit_collateral, event_cursor, fill_price_for,
    interior_price, next_interior_tick, positions, shared_account_body, shared_account_state,
    ticket, wait_best_bid_ask, wait_fill_events, wait_order_status, withdraw_all_collateral,
};
use crate::fixtures::isolation_user;
use crate::flows::{place_native, value_decimal};
use crate::oracle::{
    decimal_text, delivery_fee_base, delivery_initial_margin, delivery_liquidation_price,
    delivery_notional_base, delivery_realized_pnl, delivery_unrealized_pnl, fixed_raw_mul,
    parse_decimal_str,
};
use crate::stack::TestContext;
use crate::trading::{
    PerpAccountState, freeze_asset_amount, freeze_preview, merge_fields, place_native_settle,
};

pub const CASE_ID: &str = "API-DLV-02";
pub const CASE_NAME: &str = "Inverse limit/market lifecycle";
pub const SUITE: &str = "delivery";
pub const DESCRIPTION: &str =
    "Base-coin delivery collateral and integer contracts, exact inverse margin/fee holds and maker/taker accounting, GTC maker plus crossing taker, reduce-only closing at a controlled second price with realized inverse PnL, IOC no-fill, FOK reject, market entry/reduce-only exit, shared/delivery account and position agreement, and unsupported order-shape rejections before hold.";

fn state(
    available: Decimal,
    held: Decimal,
    size: Decimal,
    entry_price: Decimal,
    margin: Decimal,
    realized_pnl: Decimal,
    liquidation_price: Decimal,
) -> PerpAccountState {
    PerpAccountState {
        available,
        held,
        size,
        entry_price,
        margin,
        realized_pnl,
        liquidation_price,
    }
}

fn wait_account(
    ctx: &mut TestContext,
    user: u64,
    expected: &PerpAccountState,
    timeout: std::time::Duration,
    interval: std::time::Duration,
    label: &str,
) -> TestResult<()> {
    poll_until(label, timeout, interval, || {
        let state = shared_account_state(&mut ctx.client, &ctx.profile.symbols.delivery.target, user)?;
        if state == *expected {
            Ok(Some(()))
        } else {
            Ok(None)
        }
    })
    .map_err(|error| Failure::new(format!("{label}: expected {expected:?}; {error}")))
}

fn assert_delivery_account_matches(
    ctx: &mut TestContext,
    symbol: &str,
    user: u64,
    expected: &PerpAccountState,
) -> TestResult<()> {
    let balances = account_balances(&mut ctx.client, symbol, user)?;
    let btc = balances
        .get("BTC")
        .ok_or_else(|| Failure::new(format!("delivery account {user} missing BTC balance")))?;
    ensure(
        btc.free == expected.available && btc.locked == expected.held,
        format!(
            "delivery account {user} free/locked mismatch: expected free={} locked={}, got {btc:?}",
            expected.available, expected.held
        ),
    )?;
    Ok(())
}

fn assert_position_views(
    ctx: &mut TestContext,
    symbol: &str,
    user: u64,
    expected_size: Decimal,
    expected_entry: Decimal,
    expected_margin: Decimal,
    expected_liquidation: Decimal,
) -> TestResult<()> {
    let rows = positions(&mut ctx.client, symbol, user)?;
    if expected_size.is_zero() {
        ensure(
            rows.iter().all(|row| {
                row.get("position")
                    .and_then(|row| row.get("size"))
                    .and_then(Value::as_str)
                    .is_some_and(|size| parse_decimal_str(size, "pos.size").is_ok_and(|value| value.is_zero()))
            }),
            format!("delivery positions should be flat for user {user}: {rows:?}"),
        )?;
        return Ok(());
    }
    let row = rows
        .iter()
        .find(|row| {
            row.get("position")
                .and_then(|row| row.get("size"))
                .and_then(Value::as_str)
                .is_some_and(|size| {
                    parse_decimal_str(size, "pos.size")
                        .is_ok_and(|value| value == expected_size)
                })
        })
        .ok_or_else(|| Failure::new(format!("delivery positions missing size {expected_size} for {user}: {rows:?}")))?;
    let pos = row
        .get("position")
        .ok_or_else(|| Failure::new("delivery position row missing position object"))?;
    for (key, wanted) in [
        ("size", expected_size),
        ("entry_price", expected_entry),
        ("margin", expected_margin),
        ("liquidation_price", expected_liquidation),
    ] {
        ensure(
            value_decimal(pos, key)? == wanted,
            format!("delivery position {user}.{key} mismatch: {pos} wanted {wanted}"),
        )?;
    }
    ensure(
        pos.get("state").and_then(Value::as_str) == Some("Open"),
        format!("delivery position state mismatch: {pos}"),
    )?;
    Ok(())
}

fn assert_risk_view(
    ctx: &mut TestContext,
    user: u64,
    expected_size: Decimal,
    expected_entry: Decimal,
    expected_margin: Decimal,
    expected_liquidation: Decimal,
    multiplier: Decimal,
) -> TestResult<()> {
    let body = shared_account_body(&mut ctx.client, &ctx.profile.symbols.delivery.target, user)?;
    let risk = body
        .get("account_risk")
        .ok_or_else(|| Failure::new(format!("delivery account {user} missing account_risk: {body}")))?;
    let mark = value_decimal(risk, "mark")?;
    ensure(
        value_decimal(risk, "size")? == expected_size
            && value_decimal(risk, "entry_price")? == expected_entry
            && value_decimal(risk, "margin")? == expected_margin
            && value_decimal(risk, "liquidation_price")? == expected_liquidation
            && mark > Decimal::ZERO,
        format!("delivery account_risk fields mismatch for {user}: {risk}"),
    )?;
    let expected_upnl = delivery_unrealized_pnl(
        expected_size,
        expected_entry,
        mark,
        multiplier,
    )?;
    let expected_mm = fixed_raw_mul(
        delivery_notional_base(expected_size, multiplier, mark)?,
        Decimal::from_str_exact("0.01").unwrap(),
    )?;
    ensure(
        value_decimal(risk, "unrealized_pnl")? == expected_upnl
            && value_decimal(risk, "maintenance_margin")? == expected_mm,
        format!(
            "delivery account_risk pnl/mm mismatch for {user}: expected upnl={expected_upnl} mm={expected_mm}, got {risk}"
        ),
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn place_open(
    ctx: &mut TestContext,
    payload: &Value,
    timeout: std::time::Duration,
    interval: std::time::Duration,
    label: &str,
) -> TestResult<(Value, u64)> {
    let outcome = place_native_settle(
        &mut ctx.client,
        payload,
        &["open", "filled"],
        timeout,
        interval,
        label,
    )?;
    let sequence = outcome.sequence()?;
    Ok((outcome.final_view, sequence))
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let user = ctx.user("perp_maker")?;
    let other = isolation_user(ctx, &[("BTC", "100")])?;
    ensure(other != user, "delivery other user must differ")?;
    let profile = ctx.profile.symbols.delivery.clone();
    let target = profile.target.as_str();
    let symbol = profile.symbol.as_str();
    let tick = parse_decimal_str(&profile.price_tick, "delivery tick")?;
    let multiplier = parse_decimal_str(&profile.multiplier, "delivery multiplier")?;
    let leverage = 5u32;
    let prefix = "-dlv02-";
    let maker_rate = parse_decimal_str(&profile.maker_fee_rate, "maker fee")?;
    let taker_rate = parse_decimal_str(&profile.taker_fee_rate, "taker fee")?;
    let mmr = Decimal::from_str_exact("0.01").unwrap();
    let maintenance_amount = Decimal::ZERO;

    for (uid, label) in [(user, "main"), (other, "other")] {
        cleanup_delivery(
            ctx,
            target,
            symbol,
            uid,
            prefix,
            order_timeout,
            poll_interval,
        )?;
        let _ = withdraw_all_collateral(
            ctx,
            uid,
            &profile.symbol,
            target,
            order_timeout,
            poll_interval,
        )?;
        let _ = label;
    }
    let deposit_amount = Decimal::from_str_exact("0.02").unwrap();
    deposit_collateral(ctx, user, &profile.symbol, "0.02", "dlv02-main-deposit")?;
    deposit_collateral(ctx, other, &profile.symbol, "0.02", "dlv02-other-deposit")?;
    let baseline_main = shared_account_state(&mut ctx.client, target, user)?;
    let baseline_other = shared_account_state(&mut ctx.client, target, other)?;
    ensure(
        baseline_main.available == deposit_amount
            && baseline_main.held.is_zero()
            && baseline_main.size.is_zero()
            && baseline_other.available == deposit_amount
            && baseline_other.held.is_zero()
            && baseline_other.size.is_zero(),
        format!("delivery baseline mismatch: main={baseline_main:?} other={baseline_other:?}"),
    )?;

    // ------------------------------------------------------------ GTC maker and crossing taker
    let (bid, ask) = wait_best_bid_ask(
        &mut ctx.client,
        target,
        5,
        order_timeout,
        poll_interval,
        "dlv02 two-sided book",
    )?;
    let mid = interior_price(bid, ask, tick)?;
    let mid_text = decimal_text(mid);
    let margin = delivery_initial_margin(Decimal::ONE, multiplier, mid, leverage)?;
    let taker_fee = delivery_fee_base(Decimal::ONE, multiplier, mid, taker_rate)?;
    let maker_fee = delivery_fee_base(Decimal::ONE, multiplier, mid, maker_rate)?;
    let initial_hold = margin + taker_fee;
    let _ = delivery_notional_base(Decimal::ONE, multiplier, mid)?;

    let maker_cid = ctx.client_id("dlv02-maker");
    let maker_ticket = ticket(
        target,
        user,
        "Buy",
        "Limit",
        "GTC",
        Some(mid_text.as_str()),
        "1",
        leverage,
        false,
        &maker_cid,
    );
    let freeze = freeze_preview(&mut ctx.client, &maker_ticket)?;
    let (freeze_asset, freeze_amount) = freeze_asset_amount(&freeze)?;
    ensure(
        freeze_asset == "BTC" && freeze_amount == initial_hold,
        format!("delivery freeze mismatch: expected {initial_hold} BTC, got {freeze_asset} {freeze_amount}"),
    )?;
    let cursor = event_cursor(&mut ctx.client, target)?;
    let (_, maker_seq) = place_open(
        ctx,
        &maker_ticket,
        order_timeout,
        poll_interval,
        "delivery maker GTC rest",
    )?;
    let after_rest = shared_account_state(&mut ctx.client, target, user)?;
    let expected_rest = state(
        baseline_main.available - initial_hold,
        initial_hold,
        Decimal::ZERO,
        Decimal::ZERO,
        Decimal::ZERO,
        baseline_main.realized_pnl,
        Decimal::ZERO,
    );
    ensure(
        after_rest == expected_rest,
        format!("delivery GTC hold mismatch: expected {expected_rest:?}, got {after_rest:?}"),
    )?;
    assert_delivery_account_matches(ctx, symbol, user, &expected_rest)?;

    let other_cid = ctx.client_id("dlv02-taker");
    let other_ticket = ticket(
        target,
        other,
        "Sell",
        "Limit",
        "IOC",
        Some(mid_text.as_str()),
        "1",
        leverage,
        false,
        &other_cid,
    );
    let (_, other_seq) = place_open(
        ctx,
        &other_ticket,
        order_timeout,
        poll_interval,
        "delivery taker IOC sell",
    )?;
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        user,
        &maker_cid,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "delivery maker filled",
    )?;
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        other,
        &other_cid,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "delivery taker filled",
    )?;
    let fill_events = wait_fill_events(
        &mut ctx.client,
        target,
        cursor,
        &[(maker_seq, Decimal::ONE), (other_seq, Decimal::ONE)],
        order_timeout,
        poll_interval,
        "delivery maker/taker fills",
    )?;
    ensure(
        fill_price_for(&fill_events, maker_seq)? == mid
            && fill_price_for(&fill_events, other_seq)? == mid,
        format!("delivery maker/taker fill price mismatch: {fill_events:?}"),
    )?;

    let liq_long = delivery_liquidation_price(
        Decimal::ONE,
        mid,
        margin,
        multiplier,
        mmr,
        maintenance_amount,
    )?;
    let liq_short = delivery_liquidation_price(
        Decimal::from(-1),
        mid,
        margin,
        multiplier,
        mmr,
        maintenance_amount,
    )?;
    let expected_main_long = state(
        baseline_main.available - margin - maker_fee,
        margin,
        Decimal::ONE,
        mid,
        margin,
        baseline_main.realized_pnl,
        liq_long,
    );
    let expected_other_short = state(
        baseline_other.available - margin - taker_fee,
        margin,
        Decimal::from(-1),
        mid,
        margin,
        baseline_other.realized_pnl,
        liq_short,
    );
    wait_account(
        ctx,
        user,
        &expected_main_long,
        order_timeout,
        poll_interval,
        "delivery maker long state",
    )?;
    wait_account(
        ctx,
        other,
        &expected_other_short,
        order_timeout,
        poll_interval,
        "delivery taker short state",
    )?;
    assert_delivery_account_matches(ctx, symbol, user, &expected_main_long)?;
    assert_delivery_account_matches(ctx, symbol, other, &expected_other_short)?;
    assert_position_views(
        ctx,
        symbol,
        user,
        Decimal::ONE,
        mid,
        margin,
        liq_long,
    )?;
    assert_position_views(
        ctx,
        symbol,
        other,
        Decimal::from(-1),
        mid,
        margin,
        liq_short,
    )?;
    assert_risk_view(
        ctx,
        user,
        Decimal::ONE,
        mid,
        margin,
        liq_long,
        multiplier,
    )?;
    assert_risk_view(
        ctx,
        other,
        Decimal::from(-1),
        mid,
        margin,
        liq_short,
        multiplier,
    )?;
    let shared_body = shared_account_body(&mut ctx.client, target, user)?;
    ensure(
        shared_body
            .get("risk")
            .and_then(|risk| risk.get("funding"))
            .is_some_and(Value::is_null)
            && shared_body
                .get("risk")
                .and_then(|risk| risk.get("open_interest"))
                .and_then(Value::as_str)
                .is_some(),
        format!("delivery shared risk funding/open_interest mismatch: {shared_body}"),
    )?;

    // ------------------------------------------------------------ reduce-only close at p2
    let p2 = next_interior_tick(mid, bid, ask, tick)?;
    let p2_text = decimal_text(p2);
    let close_reserve = delivery_fee_base(Decimal::ONE, multiplier, p2, taker_rate)?;
    let close_cid = ctx.client_id("dlv02-close-maker");
    let close_ticket = ticket(
        target,
        user,
        "Sell",
        "Limit",
        "GTC",
        Some(p2_text.as_str()),
        "1",
        leverage,
        true,
        &close_cid,
    );
    let close_cursor = event_cursor(&mut ctx.client, target)?;
    let (_, close_seq) = place_open(
        ctx,
        &close_ticket,
        order_timeout,
        poll_interval,
        "delivery reduce-only close rest",
    )?;
    let after_reduce_rest = shared_account_state(&mut ctx.client, target, user)?;
    let expected_reduce_rest = state(
        expected_main_long.available - close_reserve,
        margin + close_reserve,
        Decimal::ONE,
        mid,
        margin,
        expected_main_long.realized_pnl,
        liq_long,
    );
    ensure(
        after_reduce_rest == expected_reduce_rest,
        format!(
            "delivery reduce-only hold mismatch: expected {expected_reduce_rest:?}, got {after_reduce_rest:?}"
        ),
    )?;
    let close_take_cid = ctx.client_id("dlv02-close-taker");
    let close_take_ticket = ticket(
        target,
        other,
        "Buy",
        "Limit",
        "IOC",
        Some(p2_text.as_str()),
        "1",
        leverage,
        true,
        &close_take_cid,
    );
    let (_, close_take_seq) = place_open(
        ctx,
        &close_take_ticket,
        order_timeout,
        poll_interval,
        "delivery reduce-only close take",
    )?;
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        user,
        &close_cid,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "delivery close maker filled",
    )?;
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        other,
        &close_take_cid,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "delivery close taker filled",
    )?;
    let close_events = wait_fill_events(
        &mut ctx.client,
        target,
        close_cursor,
        &[(close_seq, Decimal::ONE), (close_take_seq, Decimal::ONE)],
        order_timeout,
        poll_interval,
        "delivery close fills",
    )?;
    ensure(
        fill_price_for(&close_events, close_seq)? == p2
            && fill_price_for(&close_events, close_take_seq)? == p2,
        format!("delivery close fill price mismatch: {close_events:?}"),
    )?;
    let realized_main = delivery_realized_pnl(Decimal::ONE, mid, p2, multiplier)?;
    let realized_other = delivery_realized_pnl(Decimal::from(-1), mid, p2, multiplier)?;
    let close_maker_fee = delivery_fee_base(Decimal::ONE, multiplier, p2, maker_rate)?;
    let close_taker_fee = delivery_fee_base(Decimal::ONE, multiplier, p2, taker_rate)?;
    let expected_main_flat = state(
        baseline_main.available - maker_fee - close_maker_fee + realized_main,
        Decimal::ZERO,
        Decimal::ZERO,
        Decimal::ZERO,
        Decimal::ZERO,
        baseline_main.realized_pnl + realized_main,
        Decimal::ZERO,
    );
    let expected_other_flat = state(
        baseline_other.available - taker_fee - close_taker_fee + realized_other,
        Decimal::ZERO,
        Decimal::ZERO,
        Decimal::ZERO,
        Decimal::ZERO,
        baseline_other.realized_pnl + realized_other,
        Decimal::ZERO,
    );
    wait_account(
        ctx,
        user,
        &expected_main_flat,
        order_timeout,
        poll_interval,
        "delivery main flat after reduce",
    )?;
    wait_account(
        ctx,
        other,
        &expected_other_flat,
        order_timeout,
        poll_interval,
        "delivery other flat after reduce",
    )?;
    assert_delivery_account_matches(ctx, symbol, user, &expected_main_flat)?;
    assert_delivery_account_matches(ctx, symbol, other, &expected_other_flat)?;
    assert_position_views(
        ctx,
        symbol,
        user,
        Decimal::ZERO,
        Decimal::ZERO,
        Decimal::ZERO,
        Decimal::ZERO,
    )?;
    assert_position_views(
        ctx,
        symbol,
        other,
        Decimal::ZERO,
        Decimal::ZERO,
        Decimal::ZERO,
        Decimal::ZERO,
    )?;

    // ------------------------------------------------------------ IOC no-fill, FOK reject
    let (bid, _) = wait_best_bid_ask(
        &mut ctx.client,
        target,
        5,
        order_timeout,
        poll_interval,
        "dlv02 two-sided book",
    )?;
    let bid_text = decimal_text(bid);
    let before_ioc = shared_account_state(&mut ctx.client, target, other)?;
    let ioc_cid = ctx.client_id("dlv02-ioc-nofill");
    let ioc_ticket = ticket(
        target,
        other,
        "Buy",
        "Limit",
        "IOC",
        Some(bid_text.as_str()),
        "1",
        leverage,
        false,
        &ioc_cid,
    );
    let ioc_outcome = place_native_settle(
        &mut ctx.client,
        &ioc_ticket,
        &["cancelled"],
        order_timeout,
        poll_interval,
        "delivery IOC no-fill",
    )?;
    ensure(
        ioc_outcome.status() == Some("CANCELED") && ioc_outcome.sequence().is_ok(),
        format!("delivery IOC no-fill outcome mismatch: {:?}", ioc_outcome.final_view),
    )?;
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        other,
        &ioc_cid,
        &["CANCELED"],
        order_timeout,
        poll_interval,
        "delivery IOC canceled history",
    )?;
    let after_ioc = shared_account_state(&mut ctx.client, target, other)?;
    ensure(
        after_ioc == before_ioc,
        format!("delivery IOC no-fill mutated account: before={before_ioc:?} after={after_ioc:?}"),
    )?;

    let fok_cid = ctx.client_id("dlv02-fok-reject");
    let fok_ticket = ticket(
        target,
        other,
        "Buy",
        "Limit",
        "FOK",
        Some(bid_text.as_str()),
        "1",
        leverage,
        false,
        &fok_cid,
    );
    let fok_outcome = place_native_settle(
        &mut ctx.client,
        &fok_ticket,
        &["rejected"],
        order_timeout,
        poll_interval,
        "delivery FOK unfillable",
    )?;
    ensure(
        fok_outcome.status() == Some("REJECTED") && fok_outcome.sequence().is_err(),
        format!("delivery FOK outcome mismatch: {:?}", fok_outcome.final_view),
    )?;
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        other,
        &fok_cid,
        &["REJECTED"],
        order_timeout,
        poll_interval,
        "delivery FOK rejected history",
    )?;
    let after_fok = shared_account_state(&mut ctx.client, target, other)?;
    ensure(
        after_fok == before_ioc,
        format!("delivery FOK reject mutated account: {after_fok:?}"),
    )?;

    // ------------------------------------------------------------ market buy / reduce-only market sell
    let market_cid = ctx.client_id("dlv02-market-buy");
    let market_ticket = ticket(
        target,
        other,
        "Buy",
        "Market",
        "IOC",
        None,
        "1",
        leverage,
        false,
        &market_cid,
    );
    let market_cursor = event_cursor(&mut ctx.client, target)?;
    let (_, market_seq) = place_open(
        ctx,
        &market_ticket,
        order_timeout,
        poll_interval,
        "delivery market buy",
    )?;
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        other,
        &market_cid,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "delivery market buy filled",
    )?;
    let market_events = wait_fill_events(
        &mut ctx.client,
        target,
        market_cursor,
        &[(market_seq, Decimal::ONE)],
        order_timeout,
        poll_interval,
        "delivery market buy fill",
    )?;
    ensure(
        market_events
            .iter()
            .filter(|event| {
                event.get("order_sequence").and_then(Value::as_u64) == Some(market_seq)
                    || event.get("counterparty_sequence").and_then(Value::as_u64)
                        == Some(market_seq)
            })
            .count()
            == 1,
        format!("delivery market buy expected one fill event: {market_events:?}"),
    )?;
    let entry = fill_price_for(&market_events, market_seq)?;
    let market_margin = delivery_initial_margin(Decimal::ONE, multiplier, entry, leverage)?;
    let market_fee = delivery_fee_base(Decimal::ONE, multiplier, entry, taker_rate)?;
    let market_liq = delivery_liquidation_price(
        Decimal::ONE,
        entry,
        market_margin,
        multiplier,
        mmr,
        maintenance_amount,
    )?;
    let expected_market_long = state(
        expected_other_flat.available - market_margin - market_fee,
        market_margin,
        Decimal::ONE,
        entry,
        market_margin,
        expected_other_flat.realized_pnl,
        market_liq,
    );
    wait_account(
        ctx,
        other,
        &expected_market_long,
        order_timeout,
        poll_interval,
        "delivery market long state",
    )?;
    assert_position_views(
        ctx,
        symbol,
        other,
        Decimal::ONE,
        entry,
        market_margin,
        market_liq,
    )?;

    let close_market_cid = ctx.client_id("dlv02-market-close");
    let close_market_ticket = ticket(
        target,
        other,
        "Sell",
        "Market",
        "IOC",
        None,
        "1",
        leverage,
        true,
        &close_market_cid,
    );
    let close_market_cursor = event_cursor(&mut ctx.client, target)?;
    let (_, close_market_seq) = place_open(
        ctx,
        &close_market_ticket,
        order_timeout,
        poll_interval,
        "delivery market close",
    )?;
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        other,
        &close_market_cid,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "delivery market close filled",
    )?;
    let close_market_events = wait_fill_events(
        &mut ctx.client,
        target,
        close_market_cursor,
        &[(close_market_seq, Decimal::ONE)],
        order_timeout,
        poll_interval,
        "delivery market close fill",
    )?;
    let exit = fill_price_for(&close_market_events, close_market_seq)?;
    let market_realized = delivery_realized_pnl(Decimal::ONE, entry, exit, multiplier)?;
    let close_market_fee = delivery_fee_base(Decimal::ONE, multiplier, exit, taker_rate)?;
    let expected_market_flat = state(
        expected_other_flat.available - market_fee - close_market_fee + market_realized,
        Decimal::ZERO,
        Decimal::ZERO,
        Decimal::ZERO,
        Decimal::ZERO,
        expected_other_flat.realized_pnl + market_realized,
        Decimal::ZERO,
    );
    wait_account(
        ctx,
        other,
        &expected_market_flat,
        order_timeout,
        poll_interval,
        "delivery market flat after close",
    )?;
    assert_delivery_account_matches(ctx, symbol, other, &expected_market_flat)?;

    // ------------------------------------------------------------ unsupported shapes rejected before hold
    let before_rejects = shared_account_state(&mut ctx.client, target, user)?;
    let base_ticket = ticket(
        target,
        user,
        "Buy",
        "Limit",
        "GTC",
        Some(mid_text.as_str()),
        "1",
        leverage,
        false,
        &ctx.client_id("dlv02-reject-base"),
    );
    let rejection_cases: Vec<(&str, Value, &str)> = vec![
        (
            "quote-unit",
            merge_fields(&base_ticket, &[("volume_unit", json!("quote"))]),
            "contract volume",
        ),
        (
            "stop",
            merge_fields(&base_ticket, &[("stop_price", json!("48000"))]),
            "delivery stop orders",
        ),
        (
            "iceberg",
            merge_fields(&base_ticket, &[("display_volume", json!("1"))]),
            "delivery iceberg",
        ),
        (
            "leverage-zero",
            merge_fields(&base_ticket, &[("leverage", json!(0))]),
            "delivery leverage must be between",
        ),
        (
            "leverage-cap",
            merge_fields(&base_ticket, &[("leverage", json!(profile.max_leverage + 1))]),
            "delivery leverage must be between",
        ),
        (
            "fractional-volume",
            merge_fields(&base_ticket, &[("volume", json!("1.5"))]),
            "quantity step",
        ),
        (
            "zero-volume",
            merge_fields(&base_ticket, &[("volume", json!("0"))]),
            "volume must be positive",
        ),
        (
            "off-tick-price",
            merge_fields(&base_ticket, &[("price", json!("1.23456"))]),
            "price tick",
        ),
    ];
    for (label, mut invalid, message) in rejection_cases {
        let cid = ctx.client_id(&format!("dlv02-reject-{label}"));
        invalid["client_order_id"] = json!(cid);
        let response = place_native(&mut ctx.client, &invalid)?;
        expect_legacy_error(&response, 400, -1100, "bad_request", Some(message))?;
        let after = shared_account_state(&mut ctx.client, target, user)?;
        ensure(
            after == before_rejects,
            format!("delivery rejection {label} mutated account: before={before_rejects:?} after={after:?}"),
        )?;
        let row = crate::delivery::delivery_order_row(&mut ctx.client, symbol, user, &cid)?;
        ensure(
            row.is_none(),
            format!("delivery rejection {label} created an order row: {row:?}"),
        )?;
    }

    // ------------------------------------------------------------ cleanup to zero collateral
    let _ = withdraw_all_collateral(
        ctx,
        user,
        &profile.symbol,
        target,
        order_timeout,
        poll_interval,
    )?;
    let _ = withdraw_all_collateral(
        ctx,
        other,
        &profile.symbol,
        target,
        order_timeout,
        poll_interval,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery::best_bid_ask;

    #[test]
    fn expected_state_and_delivery_views_helpers_shape() {
        let s = state(
            Decimal::from(1),
            Decimal::ZERO,
            Decimal::ZERO,
            Decimal::ZERO,
            Decimal::ZERO,
            Decimal::from(2),
            Decimal::ZERO,
        );
        assert_eq!(s.realized_pnl, Decimal::from(2));
        assert!(s.size.is_zero());
        // Book helper errors surface with context.
        let empty = json!({"bids": [], "asks": []});
        assert!(best_bid_ask(&empty).is_err());
    }
}
