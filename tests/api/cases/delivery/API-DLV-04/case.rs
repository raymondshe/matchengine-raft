// API-DLV-04: Delivery position lifecycle, inverse accounting and history pagination.

use std::time::Duration;

use rust_decimal::Decimal;
use serde_json::Value;

use crate::assertions::{
    Failure, TestResult, ensure, expect_legacy_error, poll_until,
};
use crate::delivery::{
    account_balances, cleanup_delivery, deposit_collateral, event_cursor, fill_price_for,
    interior_price, orders, positions, shared_account_body, shared_account_state, ticket,
    wait_best_bid_ask, wait_fill_events, wait_order_status, withdraw_all_collateral,
};
use crate::fixtures::isolation_user;
use crate::flows::{place_native, value_decimal};
use crate::oracle::{
    DeliveryAccountOracle, decimal_text, delivery_apply_fill, delivery_fee_base,
    delivery_unrealized_pnl, parse_decimal_str,
};
use crate::stack::TestContext;
use crate::trading::{PerpAccountState, fetch_open_orders, parse_perp_account, place_native_settle};

pub const CASE_ID: &str = "API-DLV-04";
pub const CASE_NAME: &str = "Position lifecycle";
pub const SUITE: &str = "delivery";
pub const DESCRIPTION: &str =
    "Controlled two-account inverse lifecycle: open long, add with harmonic entry, reduce-only partial close, reduce-only over-close and wrong-direction rejections, non-reduce-only flip to short, final close to flat, exact base-coin margin/PnL/fees/risk/liquidation prices, and delivery order history filtering/pagination boundaries.";

fn from_state(state: &PerpAccountState) -> DeliveryAccountOracle {
    DeliveryAccountOracle {
        available: state.available,
        held: state.held,
        size: state.size,
        entry_price: state.entry_price,
        margin: state.margin,
        realized_pnl: state.realized_pnl,
        liquidation_price: state.liquidation_price,
    }
}

fn to_state(oracle: &DeliveryAccountOracle) -> PerpAccountState {
    PerpAccountState {
        available: oracle.available,
        held: oracle.held,
        size: oracle.size,
        entry_price: oracle.entry_price,
        margin: oracle.margin,
        realized_pnl: oracle.realized_pnl,
        liquidation_price: oracle.liquidation_price,
    }
}

fn fresh_interior_price(ctx: &mut TestContext, target: &str, tick: Decimal) -> TestResult<Decimal> {
    let timeout = ctx.timing().order_timeout();
    let interval = ctx.timing().poll_interval();
    let (bid, ask) = wait_best_bid_ask(
        &mut ctx.client,
        target,
        5,
        timeout,
        interval,
        "dlv04 two-sided book",
    )?;
    interior_price(bid, ask, tick)
}

fn wait_oracle_account(
    ctx: &mut TestContext,
    target: &str,
    user: u64,
    expected: &DeliveryAccountOracle,
    timeout: Duration,
    interval: Duration,
    label: &str,
) -> TestResult<()> {
    let expected_state = to_state(expected);
    poll_until(label, timeout, interval, || {
        let state = shared_account_state(&mut ctx.client, target, user)?;
        if state == expected_state {
            Ok(Some(()))
        } else {
            Ok(None)
        }
    })
    .map_err(|error| Failure::new(format!("{label}: expected {expected_state:?}; {error}")))
}

fn assert_position_and_risk_views(
    ctx: &mut TestContext,
    target: &str,
    symbol: &str,
    user: u64,
    expected: &DeliveryAccountOracle,
    multiplier: Decimal,
) -> TestResult<()> {
    let shared = shared_account_body(&mut ctx.client, target, user)?;
    let shared_state = parse_perp_account(&shared)?;
    ensure(
        shared_state.available == expected.available
            && shared_state.held == expected.held
            && shared_state.size == expected.size
            && shared_state.entry_price == expected.entry_price
            && shared_state.margin == expected.margin
            && shared_state.realized_pnl == expected.realized_pnl
            && shared_state.liquidation_price == expected.liquidation_price,
        format!("shared account mismatch for user {user}: {shared_state:?} vs {expected:?}"),
    )?;
    let delivery_positions = positions(&mut ctx.client, symbol, user)?;
    if expected.size.is_zero() {
        ensure(
            delivery_positions.iter().all(|row| {
                row.get("position")
                    .and_then(|position| position.get("size"))
                    .and_then(Value::as_str)
                    .is_some_and(|size| {
                        parse_decimal_str(size, "pos.size")
                            .is_ok_and(|value| value.is_zero())
                    })
            }),
            format!("delivery positions not flat for {user}: {delivery_positions:?}"),
        )?;
    } else {
        let row = delivery_positions
            .iter()
            .find(|row| {
                row.get("position")
                    .and_then(|position| position.get("size"))
                    .and_then(Value::as_str)
                    .is_some_and(|size| {
                        parse_decimal_str(size, "pos.size")
                            .is_ok_and(|value| value == expected.size)
                    })
            })
            .ok_or_else(|| {
                Failure::new(format!(
                    "delivery positions missing size {} for {user}: {delivery_positions:?}",
                    expected.size
                ))
            })?;
        let position = row
            .get("position")
            .ok_or_else(|| Failure::new("delivery position missing position block"))?;
        for (key, wanted) in [
            ("size", expected.size),
            ("entry_price", expected.entry_price),
            ("margin", expected.margin),
            ("realized_pnl", expected.realized_pnl),
            ("liquidation_price", expected.liquidation_price),
        ] {
            ensure(
                value_decimal(position, key)? == wanted,
                format!("delivery position {user}.{key} mismatch: {position}"),
            )?;
        }
        let risk = shared
            .get("account_risk")
            .ok_or_else(|| Failure::new(format!("delivery account {user} missing account_risk")))?;
        let mark = value_decimal(risk, "mark")?;
        let expected_upnl = delivery_unrealized_pnl(
            expected.size,
            expected.entry_price,
            mark,
            multiplier,
        )?;
        ensure(
            value_decimal(risk, "size")? == expected.size
                && value_decimal(risk, "entry_price")? == expected.entry_price
                && value_decimal(risk, "margin")? == expected.margin
                && value_decimal(risk, "liquidation_price")? == expected.liquidation_price
                && value_decimal(risk, "unrealized_pnl")? == expected_upnl,
            format!("delivery account_risk mismatch for {user}: {risk} expected_upnl={expected_upnl}"),
        )?;
    }
    let balances = account_balances(&mut ctx.client, symbol, user)?;
    let btc = balances
        .get("BTC")
        .ok_or_else(|| Failure::new(format!("delivery account {user} missing BTC balance")))?;
    ensure(
        btc.free == expected.available && btc.locked == expected.held,
        format!(
            "delivery account free/locked mismatch for {user}: {btc:?} vs avail={} held={}",
            expected.available, expected.held
        ),
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn pair_fill(
    ctx: &mut TestContext,
    main: u64,
    other: u64,
    target: &str,
    symbol: &str,
    main_side: &str,
    other_side: &str,
    volume: Decimal,
    main_reduce_only: bool,
    other_reduce_only: bool,
    leverage: u32,
    tick: Decimal,
    timeout: Duration,
    interval: Duration,
    label: &str,
    prefix: &str,
) -> TestResult<Decimal> {
    let price = fresh_interior_price(ctx, target, tick)?;
    let price_text = decimal_text(price);
    let volume_text = decimal_text(volume);
    let main_cid = format!("{prefix}{label}-main");
    let main_cid = ctx.client_id(&main_cid);
    let main_ticket = ticket(
        target,
        main,
        main_side,
        "Limit",
        "GTC",
        Some(price_text.as_str()),
        &volume_text,
        leverage,
        main_reduce_only,
        &main_cid,
    );
    let cursor = event_cursor(&mut ctx.client, target)?;
    let main_outcome = place_native_settle(
        &mut ctx.client,
        &main_ticket,
        &["open", "filled"],
        timeout,
        interval,
        &format!("{label} main rest"),
    )?;
    let main_seq = main_outcome.sequence()?;
    let other_cid = ctx.client_id(&format!("{prefix}{label}-other"));
    let other_ticket = ticket(
        target,
        other,
        other_side,
        "Limit",
        "IOC",
        Some(price_text.as_str()),
        &volume_text,
        leverage,
        other_reduce_only,
        &other_cid,
    );
    let other_outcome = place_native_settle(
        &mut ctx.client,
        &other_ticket,
        &["open", "filled"],
        timeout,
        interval,
        &format!("{label} other cross"),
    )?;
    let other_seq = other_outcome.sequence()?;
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        main,
        &main_cid,
        &["FILLED"],
        timeout,
        interval,
        &format!("{label} main filled"),
    )?;
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        other,
        &other_cid,
        &["FILLED"],
        timeout,
        interval,
        &format!("{label} other filled"),
    )?;
    let events = wait_fill_events(
        &mut ctx.client,
        target,
        cursor,
        &[(main_seq, volume), (other_seq, volume)],
        timeout,
        interval,
        &format!("{label} fills"),
    )?;
    ensure(
        fill_price_for(&events, main_seq)? == price
            && fill_price_for(&events, other_seq)? == price,
        format!("{label}: controlled fill price mismatch: {events:?}"),
    )?;
    let _ = main_seq;
    Ok(price)
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let main = ctx.user("perp_maker")?;
    let other = isolation_user(ctx, &[("BTC", "100")])?;
    ensure(main != other, "delivery lifecycle users must differ")?;
    let profile = ctx.profile.symbols.delivery.clone();
    let target = profile.target.as_str();
    let symbol = profile.symbol.as_str();
    let tick = parse_decimal_str(&profile.price_tick, "delivery tick")?;
    let multiplier = parse_decimal_str(&profile.multiplier, "delivery multiplier")?;
    let maker_rate = parse_decimal_str(&profile.maker_fee_rate, "maker rate")?;
    let taker_rate = parse_decimal_str(&profile.taker_fee_rate, "taker rate")?;
    let mmr = Decimal::from_str_exact("0.01").unwrap();
    let maint_amount = Decimal::ZERO;
    let leverage = 5u32;
    let prefix = "-dlv04-";

    for uid in [main, other] {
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
    }
    deposit_collateral(ctx, main, &profile.symbol, "0.05", "dlv04-main-deposit")?;
    deposit_collateral(ctx, other, &profile.symbol, "0.05", "dlv04-other-deposit")?;
    let main_body = shared_account_body(&mut ctx.client, target, main)?;
    let other_body = shared_account_body(&mut ctx.client, target, other)?;
    let capture_seq = main_body
        .get("seq")
        .and_then(Value::as_u64)
        .ok_or_else(|| Failure::new(format!("delivery account missing seq: {main_body}")))?;
    let mut main_oracle = from_state(&parse_perp_account(&main_body)?);
    let mut other_oracle = from_state(&parse_perp_account(&other_body)?);
    ensure(
        main_oracle.available == Decimal::from_str_exact("0.05").unwrap()
            && main_oracle.held.is_zero()
            && main_oracle.size.is_zero()
            && other_oracle.available == Decimal::from_str_exact("0.05").unwrap()
            && other_oracle.held.is_zero()
            && other_oracle.size.is_zero(),
        format!("delivery lifecycle baseline mismatch: main={main_oracle:?} other={other_oracle:?}"),
    )?;

    let record_fill = |ctx: &mut TestContext,
                       main_oracle: &mut DeliveryAccountOracle,
                       other_oracle: &mut DeliveryAccountOracle,
                       main_signed: Decimal,
                       other_signed: Decimal,
                       price: Decimal,
                       main_role_maker: bool,
                       label: &str|
     -> TestResult<()> {
        let volume = main_signed.abs();
        let main_fee = delivery_fee_base(
            volume,
            multiplier,
            price,
            if main_role_maker { maker_rate } else { taker_rate },
        )?;
        let other_fee = delivery_fee_base(
            volume,
            multiplier,
            price,
            if main_role_maker { taker_rate } else { maker_rate },
        )?;
        *main_oracle = delivery_apply_fill(
            *main_oracle,
            main_signed,
            price,
            leverage,
            main_fee,
            multiplier,
            mmr,
            maint_amount,
        )?;
        *other_oracle = delivery_apply_fill(
            *other_oracle,
            other_signed,
            price,
            leverage,
            other_fee,
            multiplier,
            mmr,
            maint_amount,
        )?;
        wait_oracle_account(
            ctx,
            target,
            main,
            main_oracle,
            order_timeout,
            poll_interval,
            &format!("{label} main state"),
        )?;
        wait_oracle_account(
            ctx,
            target,
            other,
            other_oracle,
            order_timeout,
            poll_interval,
            &format!("{label} other state"),
        )?;
        assert_position_and_risk_views(ctx, target, symbol, main, main_oracle, multiplier)?;
        assert_position_and_risk_views(ctx, target, symbol, other, other_oracle, multiplier)?;
        Ok(())
    };

    // 1. Open long 2.
    let p1 = pair_fill(
        ctx,
        main,
        other,
        target,
        symbol,
        "Buy",
        "Sell",
        Decimal::from(2),
        false,
        false,
        leverage,
        tick,
        order_timeout,
        poll_interval,
        "open2",
        prefix,
    )?;
    record_fill(
        ctx,
        &mut main_oracle,
        &mut other_oracle,
        Decimal::from(2),
        Decimal::from(-2),
        p1,
        true,
        "open2",
    )?;
    ensure(
        main_oracle.size == Decimal::from(2)
            && main_oracle.entry_price == p1
            && main_oracle.realized_pnl == from_state(&parse_perp_account(&main_body)?).realized_pnl
            && main_oracle.liquidation_price > Decimal::ZERO,
        format!("delivery open-open long state mismatch: {main_oracle:?}"),
    )?;

    // 2. Add long 3 with harmonic entry.
    let p2 = pair_fill(
        ctx,
        main,
        other,
        target,
        symbol,
        "Buy",
        "Sell",
        Decimal::from(3),
        false,
        false,
        leverage,
        tick,
        order_timeout,
        poll_interval,
        "add3",
        prefix,
    )?;
    let old_entry = main_oracle.entry_price;
    let old_margin = main_oracle.margin;
    record_fill(
        ctx,
        &mut main_oracle,
        &mut other_oracle,
        Decimal::from(3),
        Decimal::from(-3),
        p2,
        true,
        "add3",
    )?;
    ensure(
        main_oracle.size == Decimal::from(5)
            && main_oracle.entry_price
                == crate::oracle::delivery_entry_price_after_add(
                    Decimal::from(2),
                    old_entry,
                    Decimal::from(3),
                    p2,
                )?
            && main_oracle.margin > old_margin,
        format!("delivery add harmonic entry/margin mismatch: {main_oracle:?}"),
    )?;

    // 3. Reduce-only partial close 2.
    let p3 = pair_fill(
        ctx,
        main,
        other,
        target,
        symbol,
        "Sell",
        "Buy",
        Decimal::from(2),
        true,
        true,
        leverage,
        tick,
        order_timeout,
        poll_interval,
        "reduce2",
        prefix,
    )?;
    let entry_before_reduce = main_oracle.entry_price;
    let pnl_before_reduce = main_oracle.realized_pnl;
    record_fill(
        ctx,
        &mut main_oracle,
        &mut other_oracle,
        Decimal::from(-2),
        Decimal::from(2),
        p3,
        true,
        "reduce2",
    )?;
    ensure(
        main_oracle.size == Decimal::from(3)
            && main_oracle.entry_price == entry_before_reduce
            && main_oracle.realized_pnl != pnl_before_reduce
            && main_oracle.held == main_oracle.margin,
        format!("delivery partial reduce mismatch: {main_oracle:?}"),
    )?;

    // 4. Reduce-only over-close and wrong-direction rejections.
    let reject_price = fresh_interior_price(ctx, target, tick)?;
    let reject_state = shared_account_state(&mut ctx.client, target, main)?;
    let over_ticket = ticket(
        target,
        main,
        "Sell",
        "Limit",
        "GTC",
        Some(&decimal_text(reject_price)),
        "4",
        leverage,
        true,
        &ctx.client_id("dlv04-over-close"),
    );
    let over_response = place_native(&mut ctx.client, &over_ticket)?;
    expect_legacy_error(
        &over_response,
        400,
        -1013,
        "delivery_invalid_order",
        Some("invalid_order"),
    )?;
    let wrong_way = ticket(
        target,
        main,
        "Buy",
        "Limit",
        "GTC",
        Some(&decimal_text(reject_price)),
        "1",
        leverage,
        true,
        &ctx.client_id("dlv04-wrong-way"),
    );
    let wrong_response = place_native(&mut ctx.client, &wrong_way)?;
    expect_legacy_error(
        &wrong_response,
        400,
        -1013,
        "delivery_invalid_order",
        Some("invalid_order"),
    )?;
    ensure(
        shared_account_state(&mut ctx.client, target, main)? == reject_state,
        "reduce-only rejections mutated the delivery account",
    )?;
    let open_after_rejects = fetch_open_orders(&mut ctx.client, "/fapi/v1/openOrders", symbol, main)?;
    ensure(
        open_after_rejects.is_empty(),
        format!("reduce-only rejections left open orders: {open_after_rejects:?}"),
    )?;

    // 5. Non-reduce flip from long 3 to short 1 at p4.
    let p4 = pair_fill(
        ctx,
        main,
        other,
        target,
        symbol,
        "Sell",
        "Buy",
        Decimal::from(4),
        false,
        false,
        leverage,
        tick,
        order_timeout,
        poll_interval,
        "flip4",
        prefix,
    )?;
    record_fill(
        ctx,
        &mut main_oracle,
        &mut other_oracle,
        Decimal::from(-4),
        Decimal::from(4),
        p4,
        true,
        "flip4",
    )?;
    ensure(
        main_oracle.size == Decimal::from(-1)
            && main_oracle.entry_price == p4
            && main_oracle.margin
                == crate::oracle::delivery_initial_margin(
                    Decimal::ONE,
                    multiplier,
                    p4,
                    leverage,
                )?
            && other_oracle.size == Decimal::from(1)
            && other_oracle.entry_price == p4,
        format!("delivery flip mismatch: main={main_oracle:?} other={other_oracle:?}"),
    )?;

    // 6. Close short 1 with reduce-only buy; both accounts flat.
    let p5 = pair_fill(
        ctx,
        main,
        other,
        target,
        symbol,
        "Buy",
        "Sell",
        Decimal::ONE,
        true,
        true,
        leverage,
        tick,
        order_timeout,
        poll_interval,
        "close1",
        prefix,
    )?;
    record_fill(
        ctx,
        &mut main_oracle,
        &mut other_oracle,
        Decimal::ONE,
        Decimal::from(-1),
        p5,
        true,
        "close1",
    )?;
    ensure(
        main_oracle.size.is_zero()
            && main_oracle.entry_price.is_zero()
            && main_oracle.margin.is_zero()
            && main_oracle.held.is_zero()
            && main_oracle.liquidation_price.is_zero()
            && other_oracle.size.is_zero()
            && other_oracle.held.is_zero(),
        format!("delivery final flat mismatch: main={main_oracle:?} other={other_oracle:?}"),
    )?;
    assert_position_and_risk_views(ctx, target, symbol, main, &main_oracle, multiplier)?;
    assert_position_and_risk_views(ctx, target, symbol, other, &other_oracle, multiplier)?;

    // 7. Order history filtering and pagination boundaries.
    let run_prefix = format!("{}-{}", ctx.run_id(), prefix);
    let all = orders(&mut ctx.client, symbol, main, 1000)?;
    let ours: Vec<&Value> = all
        .iter()
        .filter(|row| {
            row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_some_and(|cid| cid.contains(&run_prefix))
        })
        .collect();
    ensure(
        ours.len() == 5,
        format!("expected five filled lifecycle orders, got {}: {ours:?}", ours.len()),
    )?;
    for (row, volume) in ours.iter().zip(["1", "4", "2", "3", "2"]) {
        ensure(
            row.get("status").and_then(Value::as_str) == Some("FILLED")
                && row.get("filledVolume").and_then(Value::as_str) == Some(volume)
                && row.get("volume").and_then(Value::as_str) == Some(volume)
                && row.get("product").and_then(Value::as_str) == Some("delivery")
                && row.get("symbol").and_then(Value::as_str) == Some(symbol),
            format!("delivery order history row mismatch: {row}"),
        )?;
    }
    let other_orders = orders(&mut ctx.client, symbol, other, 1000)?;
    ensure(
        other_orders.iter().all(|row| {
            !row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_some_and(|cid| cid.contains(&run_prefix) && cid.ends_with("-main"))
        }),
        "other-user delivery history leaked main-user orders",
    )?;
    let cross_symbol = orders(&mut ctx.client, "ETHUSD-270326", main, 1000)?;
    ensure(
        cross_symbol.iter().all(|row| {
            !row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_some_and(|cid| cid.contains(&run_prefix))
        }),
        "ETH delivery history leaked BTC orders",
    )?;
    let page2 = orders(&mut ctx.client, symbol, main, 2)?;
    ensure(
        page2.len() == 2,
        format!("delivery order limit=2 mismatch: {page2:?}"),
    )?;
    let clamped = orders(&mut ctx.client, symbol, main, 0)?;
    ensure(
        clamped.len() == 1,
        format!("delivery order limit=0 should clamp to one row: {clamped:?}"),
    )?;
    let before_capture_response = ctx.client.get(
        "/delivery/v1/orders",
        &[
            ("symbol", symbol.to_string()),
            ("user_id", main.to_string()),
            ("before", capture_seq.to_string()),
            ("limit", "1000".to_string()),
        ],
    )?;
    let before_rows = crate::assertions::require_json_array(&before_capture_response, Some(200))?;
    ensure(
        before_rows.iter().all(|row| {
            !row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_some_and(|cid| cid.contains(&run_prefix))
        }),
        format!("before={capture_seq} should exclude later orders: {before_rows:?}"),
    )?;
    ensure(
        ctx.manifest
            .known_gaps
            .iter()
            .any(|gap| gap.id == "delivery-order-history-omits-created-seq-cursor"),
        "manifest missing delivery order history cursor gap",
    )?;

    // 8. Withdraw both accounts back to zero collateral.
    let main_withdrawn = withdraw_all_collateral(
        ctx,
        main,
        &profile.symbol,
        target,
        order_timeout,
        poll_interval,
    )?;
    let other_withdrawn = withdraw_all_collateral(
        ctx,
        other,
        &profile.symbol,
        target,
        order_timeout,
        poll_interval,
    )?;
    ensure(
        main_withdrawn == main_oracle.available && other_withdrawn == other_oracle.available,
        format!(
            "delivery lifecycle withdrawal amounts mismatch: main {main_withdrawn} vs {} other {other_withdrawn} vs {}",
            main_oracle.available, other_oracle.available
        ),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery::best_bid_ask;

    #[test]
    fn state_conversion_and_interior_helpers_work() {
        let oracle = DeliveryAccountOracle {
            available: Decimal::from(1),
            held: Decimal::ZERO,
            size: Decimal::ZERO,
            entry_price: Decimal::ZERO,
            margin: Decimal::ZERO,
            realized_pnl: Decimal::from(2),
            liquidation_price: Decimal::ZERO,
        };
        let state = to_state(&oracle);
        assert_eq!(from_state(&state), oracle);
        let book = serde_json::json!({
            "bids": [{"order": {"price": "100", "volume": "1"}}],
            "asks": [{"order": {"price": "100.2", "volume": "1"}}]
        });
        let (bid, ask) = best_bid_ask(&book).unwrap();
        assert_eq!(
            decimal_text(interior_price(bid, ask, Decimal::from_str_exact("0.1").unwrap()).unwrap()),
            "100.1"
        );
    }
}
