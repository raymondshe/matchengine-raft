// API-X-03: Exact fee, PnL, transfer and cross-product conservation invariants.

use std::time::Duration;

use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::assertions::{
    Failure, TestResult, ensure, poll_until, require_json_object,
};
use crate::delivery::{
    account_balances as delivery_account_balances, best_bid_ask as delivery_best_bid_ask,
    book as delivery_book, cleanup_delivery, deposit_collateral as deposit_delivery,
    event_cursor, fill_price_for, interior_price as delivery_interior_price,
    shared_account_state as delivery_state, ticket as delivery_ticket, wait_fill_events,
    wait_order_status as wait_delivery_order_status,
    withdraw_all_collateral as withdraw_delivery,
};
use crate::fixtures::{isolation_user, perp_ledger_cli};
use crate::flows::{
    find_transfer_row, get_assets, transfer_request, wait_transfer_complete,
};
use crate::options::{
    account_oracle as option_account_oracle, best_bid_ask as option_best_bid_ask,
    cleanup_options, deposit_collateral as deposit_option,
    interior_price as option_interior_price, place_bound as place_option_bound,
    positions as option_positions, ticket as option_ticket, wait_account_oracle,
    wait_order_status as wait_option_order_status,
    withdraw_all_collateral as withdraw_option, TicketOptions,
};
use crate::oracle::{
    DeliveryAccountOracle, OptionAccountOracle, OptionPositionOracle, PerpPosition,
    adjust_free, apply_perp_fill, balance_differences, decimal_text, delivery_apply_fill,
    delivery_fee_base, fixed_raw_mul, option_apply_fill, parse_decimal_str,
};
use crate::stack::TestContext;
use crate::trading::{
    PerpAccountState, fetch_user_trades, parse_perp_account, place_native_settle,
    sorted_trades_for_order,
};

pub const CASE_ID: &str = "API-X-03";
pub const CASE_NAME: &str = "Fee, PnL and conservation invariants";
pub const SUITE: &str = "cross_product";
pub const DESCRIPTION: &str =
    "Exact Decimal conservation across accepted events: spot market round-trip fees via trade rows/asset deltas; perp transfer + market open/close + fixture funding epoch with per-user fee/PnL/account identity; controlled delivery inverse open/close pair and option premium open/close pair with per-user oracles, fee conservation and cross-account totals; no undocumented negative available balance.";

#[derive(Clone)]
struct PerpTracker {
    state: PerpPosition,
    total: Decimal,
    leverage: u32,
    fee_rate: Decimal,
}

impl PerpTracker {
    #[allow(clippy::too_many_arguments)]
    fn execute_market(
        &mut self,
        ctx: &mut TestContext,
        user: u64,
        side: &str,
        volume: Decimal,
        reduce_only: bool,
        client_id: &str,
        timeout: Duration,
        interval: Duration,
        label: &str,
    ) -> TestResult<Decimal> {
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
            "maker_fee_rate": "0",
            "taker_fee_rate": decimal_text(self.fee_rate),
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
        let sequence = outcome.sequence()?;
        let trades = fetch_user_trades(
            &mut ctx.client,
            "/fapi/v1/userTrades",
            &perp.symbol,
            user,
            1000,
        )?;
        let fills = sorted_trades_for_order(&trades, sequence);
        ensure(!fills.is_empty(), format!("{label}: no perp fills"))?;
        let sign = if side.eq_ignore_ascii_case("Buy") {
            Decimal::ONE
        } else {
            -Decimal::ONE
        };
        let mut fees = Decimal::ZERO;
        for row in &fills {
            let qty = crate::flows::value_decimal(row, "qty")?;
            let price = crate::flows::value_decimal(row, "price")?;
            let quote = crate::flows::value_decimal(row, "quoteQty")?;
            let commission = crate::flows::value_decimal(row, "commission")?;
            let expected_fee = fixed_raw_mul(quote, self.fee_rate)?;
            ensure(
                row.get("maker").and_then(Value::as_bool) == Some(false)
                    && commission == expected_fee
                    && commission > Decimal::ZERO,
                format!("{label}: perp commission mismatch row={row} expected={expected_fee}"),
            )?;
            let previous_realized = self.state.realized_pnl;
            self.state = apply_perp_fill(self.state, sign * qty, price, self.leverage)?;
            let realized_delta = self.state.realized_pnl - previous_realized;
            self.total = self.total + realized_delta - commission;
            fees += commission;
        }
        wait_perp_matches(ctx, user, self, timeout, interval, label)?;
        Ok(fees)
    }
}

fn perp_account_state(ctx: &mut TestContext, target: &str, user: u64) -> TestResult<PerpAccountState> {
    let response = ctx.client.get(
        "/api/v1/perp/account",
        &[("target", target.to_string()), ("user_id", user.to_string())],
    )?;
    let body = require_json_object(&response, Some(200))?.clone();
    parse_perp_account(&Value::Object(body))
}

fn wait_perp_matches(
    ctx: &mut TestContext,
    user: u64,
    tracker: &PerpTracker,
    timeout: Duration,
    interval: Duration,
    label: &str,
) -> TestResult<()> {
    let target = ctx.profile.symbols.perp.target.clone();
    poll_until(label, timeout, interval, || {
        let state = perp_account_state(ctx, &target, user)?;
        let expected_available = tracker.total - tracker.state.margin;
        let ok = state.available == expected_available
            && state.held == tracker.state.margin
            && state.size == tracker.state.size
            && state.entry_price == tracker.state.entry_price
            && state.margin == tracker.state.margin
            && state.realized_pnl == tracker.state.realized_pnl
            && state.available >= Decimal::ZERO;
        if ok {
            Ok(Some(()))
        } else {
            Ok(None)
        }
    })
    .map_err(|error| {
        Failure::new(format!(
            "{label}: expected state={:?} total={} ; {error}",
            tracker.state,
            decimal_text(tracker.total)
        ))
    })
}

fn normalize_option(mut state: OptionAccountOracle) -> OptionAccountOracle {
    if state.position.size.is_zero() && state.position.margin.is_zero() {
        state.position = OptionPositionOracle::default();
    }
    state
}

fn delivery_to_state(oracle: &DeliveryAccountOracle) -> PerpAccountState {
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

fn wait_delivery_oracle(
    ctx: &mut TestContext,
    target: &str,
    user: u64,
    expected: &DeliveryAccountOracle,
    timeout: Duration,
    interval: Duration,
    label: &str,
) -> TestResult<()> {
    let expected_state = delivery_to_state(expected);
    poll_until(label, timeout, interval, || {
        let state = delivery_state(&mut ctx.client, target, user)?;
        if state == expected_state && state.available >= Decimal::ZERO {
            Ok(Some(()))
        } else {
            Ok(None)
        }
    })
    .map_err(|error| Failure::new(format!("{label}: expected {expected_state:?}; {error}")))
}

fn option_order_id(row: &Value) -> TestResult<String> {
    row.get("order")
        .and_then(|order| order.get("id"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| Failure::new(format!("options row missing order.id: {row}")))
}

fn transfer_body_id(response: &crate::client::Response, label: &str) -> TestResult<String> {
    let body = require_json_object(response, Some(202))?.clone();
    body.get("transfer_id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| Failure::new(format!("{label}: missing transfer_id: {body:?}")))
}

#[allow(clippy::too_many_arguments)]
fn delivery_pair_fill(
    ctx: &mut TestContext,
    main: u64,
    other: u64,
    target: &str,
    symbol: &str,
    main_side: &str,
    other_side: &str,
    reduce_only: bool,
    leverage: u32,
    tick: Decimal,
    timeout: Duration,
    interval: Duration,
    label: &str,
    prefix: &str,
) -> TestResult<Decimal> {
    let snapshot = delivery_book(&mut ctx.client, target, 5)?;
    let (bid, ask) = delivery_best_bid_ask(&snapshot)?;
    let price = delivery_interior_price(bid, ask, tick)?;
    let price_text = decimal_text(price);
    let cursor = event_cursor(&mut ctx.client, target)?;
    let main_cid = ctx.client_id(&format!("{prefix}{label}-main"));
    let main_ticket = delivery_ticket(
        target,
        main,
        main_side,
        "Limit",
        "GTC",
        Some(&price_text),
        "1",
        leverage,
        reduce_only,
        &main_cid,
    );
    let main_outcome = place_native_settle(
        &mut ctx.client,
        &main_ticket,
        &["open", "filled"],
        timeout,
        interval,
        &format!("{label} main"),
    )?;
    let main_seq = main_outcome.sequence()?;
    let other_cid = ctx.client_id(&format!("{prefix}{label}-other"));
    let other_ticket = delivery_ticket(
        target,
        other,
        other_side,
        "Limit",
        "IOC",
        Some(&price_text),
        "1",
        leverage,
        reduce_only,
        &other_cid,
    );
    let other_outcome = place_native_settle(
        &mut ctx.client,
        &other_ticket,
        &["open", "filled"],
        timeout,
        interval,
        &format!("{label} other"),
    )?;
    let other_seq = other_outcome.sequence()?;
    let _ = wait_delivery_order_status(
        &mut ctx.client,
        symbol,
        main,
        &main_cid,
        &["FILLED"],
        timeout,
        interval,
        &format!("{label} main filled"),
    )?;
    let _ = wait_delivery_order_status(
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
        &[(main_seq, Decimal::ONE), (other_seq, Decimal::ONE)],
        timeout,
        interval,
        &format!("{label} events"),
    )?;
    ensure(
        fill_price_for(&events, main_seq)? == price
            && fill_price_for(&events, other_seq)? == price,
        format!("{label}: fill price mismatch: {events:?}"),
    )?;
    Ok(price)
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let transfer_timeout = ctx.timing().transfer_timeout();
    let user = isolation_user(ctx, &[("GBP", "100000"), ("USD", "1000000"), ("USDT", "100000"), ("BTC", "100")])?;
    let counterparty = ctx.user("perp_maker")?;
    ensure(
        user != counterparty,
        "API-X-03 needs two distinct users for controlled pairs",
    )?;
    let spot = ctx.profile.symbols.spot.clone();
    let perp = ctx.profile.symbols.perp.clone();
    let delivery = ctx.profile.symbols.delivery.clone();
    let options = ctx.profile.symbols.options.clone();
    let prefix = "-x03-";

    // ------------------------------------------------------------ spot fees + balance conservation
    let spot_before = get_assets(&mut ctx.client, &spot.target, user)?;
    let spot_fee_rate = Decimal::from_str_exact("0.001").unwrap();
    let buy_cid = ctx.client_id("x03-spot-buy");
    let buy_ticket = json!({
        "target": spot.target,
        "user_id": user,
        "side": "Buy",
        "type": "Market",
        "tif": "IOC",
        "volume": "0.5",
        "volume_unit": "base",
        "maker_fee_rate": "0",
        "taker_fee_rate": "0.001",
        "client_order_id": buy_cid,
        "wait_ms": 0,
    });
    let buy_outcome = place_native_settle(
        &mut ctx.client,
        &buy_ticket,
        &["filled"],
        order_timeout,
        poll_interval,
        "x03 spot buy",
    )?;
    let buy_seq = buy_outcome.sequence()?;
    let trades = fetch_user_trades(&mut ctx.client, "/api/v3/myTrades", &spot.symbol, user, 1000)?;
    let buy_rows = sorted_trades_for_order(&trades, buy_seq);
    ensure(!buy_rows.is_empty(), "x03 spot buy produced no fills")?;
    let mut buy_fee = Decimal::ZERO;
    for row in &buy_rows {
        let commission = crate::flows::value_decimal(row, "commission")?;
        let qty = crate::flows::value_decimal(row, "qty")?;
        let expected = fixed_raw_mul(qty, spot_fee_rate)?;
        ensure(
            row.get("isMaker").and_then(Value::as_bool) == Some(false)
                && row.get("commissionAsset").and_then(Value::as_str)
                    == Some(spot.base_asset.as_str())
                && commission == expected
                && commission > Decimal::ZERO,
            format!("x03 spot buy commission mismatch: {row} expected={expected}"),
        )?;
        buy_fee += commission;
    }
    let expected_buy = crate::oracle::apply_spot_trade_rows(
        &spot_before,
        &buy_rows,
        &spot.base_asset,
        &spot.quote_asset,
    )?;
    let after_buy = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&expected_buy, &after_buy);
    ensure(diffs.is_empty(), format!("x03 spot buy balance mismatch: {diffs:?}"))?;
    let bought = expected_buy
        .get(&spot.base_asset)
        .ok_or_else(|| Failure::new("spot base missing after buy"))?
        .free
        - spot_before
            .get(&spot.base_asset)
            .ok_or_else(|| Failure::new("spot base missing before buy"))?
            .free;
    ensure(
        bought > Decimal::ZERO && bought >= buy_fee,
        format!("x03 spot bought/fee mismatch bought={bought} fee={buy_fee}"),
    )?;
    let sell_qty = crate::oracle::floor_multiple(bought, Decimal::from_str_exact("0.01").unwrap())?;
    ensure(sell_qty > Decimal::ZERO, "x03 spot sell qty is zero")?;
    let sell_cid = ctx.client_id("x03-spot-sell");
    let sell_ticket = json!({
        "target": spot.target,
        "user_id": user,
        "side": "Sell",
        "type": "Market",
        "tif": "IOC",
        "volume": decimal_text(sell_qty),
        "volume_unit": "base",
        "maker_fee_rate": "0",
        "taker_fee_rate": "0.001",
        "client_order_id": sell_cid,
        "wait_ms": 0,
    });
    let sell_outcome = place_native_settle(
        &mut ctx.client,
        &sell_ticket,
        &["filled"],
        order_timeout,
        poll_interval,
        "x03 spot sell",
    )?;
    let sell_seq = sell_outcome.sequence()?;
    let trades = fetch_user_trades(&mut ctx.client, "/api/v3/myTrades", &spot.symbol, user, 1000)?;
    let sell_rows = sorted_trades_for_order(&trades, sell_seq);
    ensure(!sell_rows.is_empty(), "x03 spot sell produced no fills")?;
    let mut sell_fee = Decimal::ZERO;
    for row in &sell_rows {
        let commission = crate::flows::value_decimal(row, "commission")?;
        let quote = crate::flows::value_decimal(row, "quoteQty")?;
        let expected = fixed_raw_mul(quote, spot_fee_rate)?;
        ensure(
            row.get("isMaker").and_then(Value::as_bool) == Some(false)
                && row.get("commissionAsset").and_then(Value::as_str)
                    == Some(spot.quote_asset.as_str())
                && commission == expected
                && commission > Decimal::ZERO,
            format!("x03 spot sell commission mismatch: {row} expected={expected}"),
        )?;
        sell_fee += commission;
    }
    let expected_sell = crate::oracle::apply_spot_trade_rows(
        &after_buy,
        &sell_rows,
        &spot.base_asset,
        &spot.quote_asset,
    )?;
    let after_sell = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&expected_sell, &after_sell);
    ensure(diffs.is_empty(), format!("x03 spot sell balance mismatch: {diffs:?}"))?;
    ensure(
        sell_fee > Decimal::ZERO
            && after_sell.values().all(|balance| balance.free >= Decimal::ZERO && balance.locked >= Decimal::ZERO),
        "x03 spot fees or non-negative balances invariant failed",
    )?;

    // ------------------------------------------------------------ perp transfer + fills + funding
    let mut perp_state = perp_account_state(ctx, &perp.target, user)?;
    if !perp_state.size.is_zero() {
        let side = if perp_state.size > Decimal::ZERO { "Sell" } else { "Buy" };
        let cid = ctx.client_id("x03-perp-normalize");
        let ticket = json!({
            "target": perp.target,
            "user_id": user,
            "side": side,
            "type": "Market",
            "tif": "IOC",
            "volume": decimal_text(perp_state.size.abs()),
            "volume_unit": "base",
            "leverage": perp.default_test_leverage,
            "reduce_only": true,
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": cid,
            "wait_ms": 0,
        });
        let _ = place_native_settle(&mut ctx.client, &ticket, &["filled"], order_timeout, poll_interval, "x03 perp normalize")?;
        poll_until("x03 perp normalize flat", order_timeout, poll_interval, || {
            let state = perp_account_state(ctx, &perp.target, user)?;
            if state.size.is_zero() && state.held.is_zero() {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })?;
    }
    perp_state = perp_account_state(ctx, &perp.target, user)?;
    if !perp_state.available.is_zero() {
        let withdraw_cid = ctx.client_id("x03-perp-normalize-withdraw");
        let response = transfer_request(
            &mut ctx.client,
            user,
            &perp.target,
            "withdraw",
            &decimal_text(perp_state.available),
            &withdraw_cid,
            true,
        )?;
        let tid = transfer_body_id(&response, "x03 perp normalize withdraw")?;
        wait_transfer_complete(
            &mut ctx.client,
            user,
            &tid,
            Some(&perp.target),
            transfer_timeout,
            poll_interval,
        )?;
    }
    let spot_pre_perp = get_assets(&mut ctx.client, &spot.target, user)?;
    let deposit_amount = Decimal::from(1000);
    let perp_deposit_cid = ctx.client_id("x03-perp-deposit");
    let deposit_response = transfer_request(
        &mut ctx.client,
        user,
        &perp.target,
        "deposit",
        "1000",
        &perp_deposit_cid,
        true,
    )?;
    let deposit_tid = transfer_body_id(&deposit_response, "x03 perp deposit")?;
    let deposit_row = wait_transfer_complete(
        &mut ctx.client,
        user,
        &deposit_tid,
        Some(&perp.target),
        transfer_timeout,
        poll_interval,
    )?;
    ensure(
        deposit_row.get("state").and_then(Value::as_str) == Some("complete")
            && crate::flows::value_decimal(&deposit_row, "amount")? == deposit_amount
            && deposit_row.get("account").and_then(Value::as_str) == Some("perp")
            && deposit_row.get("from").and_then(Value::as_str) == Some("spot")
            && deposit_row.get("to").and_then(Value::as_str) == Some("perp"),
        format!("x03 perp deposit transfer row mismatch: {deposit_row}"),
    )?;
    let spot_after_deposit = get_assets(&mut ctx.client, &spot.target, user)?;
    let expected_spot = adjust_free(&spot_pre_perp, &perp.margin_asset, -deposit_amount);
    let diffs = balance_differences(&expected_spot, &spot_after_deposit);
    ensure(diffs.is_empty(), format!("x03 perp deposit spot mismatch: {diffs:?}"))?;
    let start_state = perp_account_state(ctx, &perp.target, user)?;
    ensure(
        start_state.available == deposit_amount
            && start_state.held.is_zero()
            && start_state.size.is_zero(),
        format!("x03 perp baseline mismatch: {start_state:?}"),
    )?;
    let mut tracker = PerpTracker {
        state: PerpPosition {
            size: start_state.size,
            entry_price: start_state.entry_price,
            margin: start_state.margin,
            realized_pnl: start_state.realized_pnl,
        },
        total: start_state.available + start_state.held,
        leverage: perp.default_test_leverage,
        fee_rate: Decimal::from_str_exact("0.0005").unwrap(),
    };
    let open_fee = tracker.execute_market(
        ctx,
        user,
        "Buy",
        Decimal::from_str_exact("0.001").unwrap(),
        false,
        &ctx.client_id("x03-perp-open"),
        order_timeout,
        poll_interval,
        "x03 perp open",
    )?;
    ensure(
        open_fee > Decimal::ZERO && tracker.state.size == Decimal::from_str_exact("0.001").unwrap(),
        "x03 perp open fee/size mismatch",
    )?;

    // Controlled funding epoch on the open position.
    let funding_response = ctx.client.get(
        "/api/v1/perp/account",
        &[("target", perp.target.clone()), ("user_id", user.to_string())],
    )?;
    let funding_body = require_json_object(&funding_response, Some(200))?.clone();
    let funding = funding_body
        .get("risk")
        .and_then(|risk| risk.get("funding"))
        .ok_or_else(|| Failure::new(format!("x03 funding read missing: {funding_body:?}")))?;
    let funding_epoch = funding
        .get("epoch")
        .and_then(Value::as_u64)
        .ok_or_else(|| Failure::new("x03 funding epoch missing"))?;
    let funding_index = crate::flows::value_decimal(funding, "index")?;
    let next_epoch = (funding_epoch + 1).to_string();
    let delta = Decimal::from(2);
    let next_index = funding_index + delta;
    let index_text = decimal_text(next_index);
    let _ = perp_ledger_cli(
        ctx,
        &[
            "funding-settle",
            "--instrument",
            "1",
            "--epoch",
            &next_epoch,
            "--index",
            &index_text,
            "--chunk",
            "1",
        ],
    )?;
    let accrued = (tracker.state.size * delta).trunc_with_scale(18);
    let funding_paid = accrued.min(tracker.state.margin);
    ensure(funding_paid > Decimal::ZERO, "x03 funding accrued not positive")?;
    trailer_funding_update(&mut tracker, funding_paid);
    wait_perp_matches(
        ctx,
        user,
        &tracker,
        order_timeout,
        poll_interval,
        "x03 perp funding applied",
    )?;
    let close_fee = tracker.execute_market(
        ctx,
        user,
        "Sell",
        Decimal::from_str_exact("0.001").unwrap(),
        true,
        &ctx.client_id("x03-perp-close"),
        order_timeout,
        poll_interval,
        "x03 perp close",
    )?;
    ensure(
        close_fee > Decimal::ZERO
            && tracker.state.size.is_zero()
            && tracker.state.margin.is_zero()
            && tracker.state.entry_price.is_zero(),
        format!("x03 perp close flat mismatch: {:?}", tracker.state),
    )?;
    let flat_state = perp_account_state(ctx, &perp.target, user)?;
    let final_total = flat_state.available + flat_state.held;
    let realized_delta = tracker.state.realized_pnl - start_state.realized_pnl;
    let expected_total = deposit_amount + realized_delta - open_fee - close_fee - funding_paid;
    ensure(
        final_total == expected_total
            && flat_state.held.is_zero()
            && flat_state.available == expected_total
            && flat_state.available >= Decimal::ZERO,
        format!(
            "x03 perp conservation failed: final_total={final_total} expected={expected_total} state={flat_state:?}"
        ),
    )?;
    let withdraw_cid = ctx.client_id("x03-perp-withdraw");
    let withdraw_response = transfer_request(
        &mut ctx.client,
        user,
        &perp.target,
        "withdraw",
        &decimal_text(flat_state.available),
        &withdraw_cid,
        true,
    )?;
    let withdraw_tid = transfer_body_id(&withdraw_response, "x03 perp withdraw")?;
    wait_transfer_complete(
        &mut ctx.client,
        user,
        &withdraw_tid,
        Some(&perp.target),
        transfer_timeout,
        poll_interval,
    )?;
    let after_withdraw = get_assets(&mut ctx.client, &spot.target, user)?;
    let expected_spot_after = adjust_free(
        &spot_after_deposit,
        &perp.margin_asset,
        deposit_amount + realized_delta - open_fee - close_fee - funding_paid,
    );
    let diffs = balance_differences(&expected_spot_after, &after_withdraw);
    ensure(diffs.is_empty(), format!("x03 perp withdraw spot mismatch: {diffs:?}"))?;
    let transfers = ctx.client.get(
        "/api/v1/wallet/transfers",
        &[("user_id", user.to_string()), ("limit", "256".into())],
    )?;
    let rows = crate::assertions::require_json_array(&transfers, Some(200))?;
    ensure(
        find_transfer_row(rows, &deposit_tid).is_some()
            && find_transfer_row(rows, &withdraw_tid).is_some(),
        "x03 perp transfer rows missing from history",
    )?;

    // ------------------------------------------------------------ delivery inverse pair conservation
    for uid in [counterparty, user] {
        cleanup_delivery(
            ctx,
            &delivery.target,
            &delivery.symbol,
            uid,
            prefix,
            order_timeout,
            poll_interval,
        )?;
        let _ = withdraw_delivery(
            ctx,
            uid,
            &delivery.symbol,
            &delivery.target,
            order_timeout,
            poll_interval,
        )?;
    }
    let delivery_tick = parse_decimal_str(&delivery.price_tick, "delivery tick")?;
    let delivery_multiplier = parse_decimal_str(&delivery.multiplier, "delivery multiplier")?;
    let maker_rate = parse_decimal_str(&delivery.maker_fee_rate, "delivery maker rate")?;
    let taker_rate = parse_decimal_str(&delivery.taker_fee_rate, "delivery taker rate")?;
    let mmr = Decimal::from_str_exact("0.01").unwrap();
    let leverage = 5u32;
    let deposit_delivery_base = Decimal::from_str_exact("0.02").unwrap();
    let spot_before_delivery_main = get_assets(&mut ctx.client, &spot.target, counterparty)?;
    let spot_before_delivery_other = get_assets(&mut ctx.client, &spot.target, user)?;
    let _ = deposit_delivery(ctx, counterparty, &delivery.symbol, "0.02", "x03-dlv-main-deposit")?;
    let _ = deposit_delivery(ctx, user, &delivery.symbol, "0.02", "x03-dlv-other-deposit")?;
    let base_delivery = Decimal::from_str_exact("0.02").unwrap();
    let mut main_oracle = delivery_to_oracle(delivery_state(
        &mut ctx.client,
        &delivery.target,
        counterparty,
    )?);
    let mut other_oracle = delivery_to_oracle(delivery_state(
        &mut ctx.client,
        &delivery.target,
        user,
    )?);
    ensure(
        main_oracle.available == base_delivery
            && other_oracle.available == base_delivery
            && main_oracle.size.is_zero()
            && other_oracle.size.is_zero(),
        format!("x03 delivery baseline mismatch: {main_oracle:?} {other_oracle:?}"),
    )?;
    let mut total_delivery_fees = Decimal::ZERO;
    for (label, main_side, other_side, reduce_only, main_signed, other_signed) in [
        ("open", "Buy", "Sell", false, Decimal::ONE, -Decimal::ONE),
        ("close", "Sell", "Buy", true, -Decimal::ONE, Decimal::ONE),
    ] {
        let price = delivery_pair_fill(
            ctx,
            counterparty,
            user,
            &delivery.target,
            &delivery.symbol,
            main_side,
            other_side,
            reduce_only,
            leverage,
            delivery_tick,
            order_timeout,
            poll_interval,
            label,
            prefix,
        )?;
        let main_fee = delivery_fee_base(Decimal::ONE, delivery_multiplier, price, maker_rate)?;
        let other_fee = delivery_fee_base(Decimal::ONE, delivery_multiplier, price, taker_rate)?;
        total_delivery_fees += main_fee + other_fee;
        main_oracle = delivery_apply_fill(
            main_oracle,
            main_signed,
            price,
            leverage,
            main_fee,
            delivery_multiplier,
            mmr,
            Decimal::ZERO,
        )?;
        other_oracle = delivery_apply_fill(
            other_oracle,
            other_signed,
            price,
            leverage,
            other_fee,
            delivery_multiplier,
            mmr,
            Decimal::ZERO,
        )?;
        wait_delivery_oracle(
            ctx,
            &delivery.target,
            counterparty,
            &main_oracle,
            order_timeout,
            poll_interval,
            &format!("x03 delivery {label} main"),
        )?;
        wait_delivery_oracle(
            ctx,
            &delivery.target,
            user,
            &other_oracle,
            order_timeout,
            poll_interval,
            &format!("x03 delivery {label} other"),
        )?;
    }
    ensure(
        main_oracle.size.is_zero()
            && other_oracle.size.is_zero()
            && main_oracle.held.is_zero()
            && other_oracle.held.is_zero()
            && main_oracle.available + other_oracle.available
                == base_delivery + base_delivery - total_delivery_fees,
        format!(
            "x03 delivery fee conservation mismatch: main={main_oracle:?} other={other_oracle:?} fees={total_delivery_fees}"
        ),
    )?;
    let main_balances = delivery_account_balances(&mut ctx.client, &delivery.symbol, counterparty)?;
    let other_balances = delivery_account_balances(&mut ctx.client, &delivery.symbol, user)?;
    ensure(
        main_balances
            .get("BTC")
            .is_some_and(|b| b.free == main_oracle.available && b.locked == main_oracle.held)
            && other_balances
                .get("BTC")
                .is_some_and(|b| b.free == other_oracle.available && b.locked == other_oracle.held),
        "x03 delivery BTC balance view disagrees with oracle",
    )?;
    let main_withdrawn = withdraw_delivery(
        ctx,
        counterparty,
        &delivery.symbol,
        &delivery.target,
        order_timeout,
        poll_interval,
    )?;
    let other_withdrawn = withdraw_delivery(
        ctx,
        user,
        &delivery.symbol,
        &delivery.target,
        order_timeout,
        poll_interval,
    )?;
    ensure(
        main_withdrawn == main_oracle.available && other_withdrawn == other_oracle.available,
        format!(
            "x03 delivery withdrawal mismatch: main={main_withdrawn} vs {} other={other_withdrawn} vs {}",
            main_oracle.available, other_oracle.available
        ),
    )?;
    let spot_after_delivery_main = get_assets(&mut ctx.client, &spot.target, counterparty)?;
    let spot_after_delivery_other = get_assets(&mut ctx.client, &spot.target, user)?;
    let expected_main = adjust_free(
        &spot_before_delivery_main,
        &delivery.base_asset,
        -deposit_delivery_base + main_withdrawn,
    );
    let expected_other = adjust_free(
        &spot_before_delivery_other,
        &delivery.base_asset,
        -deposit_delivery_base + other_withdrawn,
    );
    ensure(
        balance_differences(&expected_main, &spot_after_delivery_main).is_empty()
            && balance_differences(&expected_other, &spot_after_delivery_other).is_empty(),
        "x03 delivery spot conservation mismatch after withdrawal",
    )?;

    // ------------------------------------------------------------ options premium/fee pair conservation
    let option_symbol = options.symbol.as_str();
    let option_tick = parse_decimal_str(&options.price_tick, "options tick")?;
    let multiplier = parse_decimal_str(&options.multiplier, "options multiplier")?;
    let option_taker_rate = parse_decimal_str(&options.taker_fee_rate, "options taker rate")?;
    for uid in [counterparty, user] {
        cleanup_options(
            ctx,
            option_symbol,
            uid,
            prefix,
            order_timeout,
            poll_interval,
        )?;
        let _ = withdraw_option(ctx, uid, option_symbol, order_timeout, poll_interval)?;
    }
    let spot_before_option_main = get_assets(&mut ctx.client, &spot.target, counterparty)?;
    let spot_before_option_other = get_assets(&mut ctx.client, &spot.target, user)?;
    let _ = deposit_option(ctx, counterparty, option_symbol, "40000", "x03-opt-main-deposit")?;
    let _ = deposit_option(ctx, user, option_symbol, "40000", "x03-opt-other-deposit")?;
    let mut main_option = option_account_oracle(
        &mut ctx.client,
        option_symbol,
        counterparty,
        options.contract_id,
    )?;
    let mut other_option = option_account_oracle(
        &mut ctx.client,
        option_symbol,
        user,
        options.contract_id,
    )?;
    let option_base = Decimal::from(40000);
    ensure(
        main_option.available == option_base
            && other_option.available == option_base
            && main_option.position == OptionPositionOracle::default()
            && other_option.position == OptionPositionOracle::default(),
        format!("x03 options baseline mismatch: {main_option:?} {other_option:?}"),
    )?;
    let mut total_option_fees = Decimal::ZERO;
    for (label, main_side, other_side, reduce_only, main_signed, other_signed) in [
        ("open", "Buy", "Sell", false, Decimal::ONE, -Decimal::ONE),
        ("close", "Sell", "Buy", true, -Decimal::ONE, Decimal::ONE),
    ] {
        let (bid, ask) = option_best_bid_ask(&mut ctx.client, option_symbol)?;
        let price = option_interior_price(bid, ask, option_tick)?;
        let price_text = decimal_text(price);
        let main_cid = ctx.client_id(&format!("{prefix}opt-{label}-main"));
        let main_ticket = option_ticket(
            option_symbol,
            counterparty,
            main_side,
            &price_text,
            "1",
            &main_cid,
            TicketOptions {
                tif: Some("GTC"),
                reduce_only,
                wait_ms: Some(2_000),
                ..Default::default()
            },
        );
        let (_, main_row) = place_option_bound(
            &mut ctx.client,
            option_symbol,
            &main_ticket,
            order_timeout,
            poll_interval,
            &format!("x03 option {label} main"),
        )?;
        let main_id = option_order_id(&main_row)?;
        let other_cid = ctx.client_id(&format!("{prefix}opt-{label}-other"));
        let other_ticket = option_ticket(
            option_symbol,
            user,
            other_side,
            &price_text,
            "1",
            &other_cid,
            TicketOptions {
                tif: Some("IOC"),
                reduce_only,
                wait_ms: Some(2_000),
                ..Default::default()
            },
        );
        let (_, other_row) = place_option_bound(
            &mut ctx.client,
            option_symbol,
            &other_ticket,
            order_timeout,
            poll_interval,
            &format!("x03 option {label} other"),
        )?;
        let other_id = option_order_id(&other_row)?;
        let _ = wait_option_order_status(
            &mut ctx.client,
            option_symbol,
            &main_id,
            &["FILLED"],
            order_timeout,
            poll_interval,
            &format!("x03 option {label} main filled"),
        )?;
        let other_filled = wait_option_order_status(
            &mut ctx.client,
            option_symbol,
            &other_id,
            &["FILLED"],
            order_timeout,
            poll_interval,
            &format!("x03 option {label} other filled"),
        )?;
        let im_other = crate::flows::value_decimal(&other_filled["order"], "im_per_contract")?;
        let premium = fixed_raw_mul(fixed_raw_mul(price, multiplier)?, Decimal::ONE)?;
        let other_fee = fixed_raw_mul(premium, option_taker_rate)?;
        total_option_fees += other_fee;
        main_option = normalize_option(option_apply_fill(
            main_option,
            main_signed,
            price,
            multiplier,
            Decimal::ZERO,
            Decimal::ZERO,
        )?);
        other_option = normalize_option(option_apply_fill(
            other_option,
            other_signed,
            price,
            multiplier,
            other_fee,
            im_other,
        )?);
        wait_account_oracle(
            &mut ctx.client,
            option_symbol,
            counterparty,
            options.contract_id,
            &main_option,
            order_timeout,
            poll_interval,
            &format!("x03 option {label} main account"),
        )?;
        wait_account_oracle(
            &mut ctx.client,
            option_symbol,
            user,
            options.contract_id,
            &other_option,
            order_timeout,
            poll_interval,
            &format!("x03 option {label} other account"),
        )?;
    }
    ensure(
        main_option.position == OptionPositionOracle::default()
            && other_option.position == OptionPositionOracle::default()
            && main_option.available + other_option.available
                == option_base + option_base - total_option_fees
            && main_option.available >= Decimal::ZERO
            && other_option.available >= Decimal::ZERO
            && total_option_fees > Decimal::ZERO,
        format!(
            "x03 option conservation mismatch: main={main_option:?} other={other_option:?} fees={total_option_fees}"
        ),
    )?;
    ensure(
        option_positions(&mut ctx.client, option_symbol, counterparty)?.is_empty()
            && option_positions(&mut ctx.client, option_symbol, user)?.is_empty(),
        "x03 option positions not flat after close",
    )?;
    let main_option_withdrawn =
        withdraw_option(ctx, counterparty, option_symbol, order_timeout, poll_interval)?;
    let other_option_withdrawn =
        withdraw_option(ctx, user, option_symbol, order_timeout, poll_interval)?;
    ensure(
        main_option_withdrawn == main_option.available
            && other_option_withdrawn == other_option.available,
        format!(
            "x03 option withdrawal mismatch: main={main_option_withdrawn} vs {} other={other_option_withdrawn} vs {}",
            main_option.available, other_option.available
        ),
    )?;
    let spot_after_option_main = get_assets(&mut ctx.client, &spot.target, counterparty)?;
    let spot_after_option_other = get_assets(&mut ctx.client, &spot.target, user)?;
    let expected_main_option = adjust_free(
        &spot_before_option_main,
        "USD",
        -option_base + main_option_withdrawn,
    );
    let expected_other_option = adjust_free(
        &spot_before_option_other,
        "USD",
        -option_base + other_option_withdrawn,
    );
    ensure(
        balance_differences(&expected_main_option, &spot_after_option_main).is_empty()
            && balance_differences(&expected_other_option, &spot_after_option_other).is_empty(),
        "x03 options spot conservation mismatch after withdrawal",
    )?;

    // All product account views must stay non-negative.
    let state = perp_account_state(ctx, &perp.target, user)?;
    ensure(
        state.available >= Decimal::ZERO && state.held >= Decimal::ZERO,
        format!("x03 final perp negative available/held: {state:?}"),
    )?;
    Ok(())
}

fn trailer_funding_update(tracker: &mut PerpTracker, funding_paid: Decimal) {
    tracker.state.margin -= funding_paid;
    tracker.total -= funding_paid;
}

fn delivery_to_oracle(state: PerpAccountState) -> DeliveryAccountOracle {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn option_normalize_and_delivery_conversions_are_total() {
        let mut oracle = OptionAccountOracle {
            available: Decimal::from(10),
            held: Decimal::ZERO,
            position: OptionPositionOracle {
                size: Decimal::ZERO,
                entry_price: Decimal::from(5),
                margin: Decimal::ZERO,
                realized_pnl: Decimal::from(2),
            },
        };
        assert_eq!(normalize_option(oracle).position, OptionPositionOracle::default());
        oracle.position.size = Decimal::ONE;
        assert_eq!(normalize_option(oracle).position.size, Decimal::ONE);
        let state = PerpAccountState {
            available: Decimal::from(3),
            held: Decimal::from(2),
            size: Decimal::ZERO,
            entry_price: Decimal::ZERO,
            margin: Decimal::ZERO,
            realized_pnl: Decimal::ZERO,
            liquidation_price: Decimal::ZERO,
        };
        let delivery = delivery_to_oracle(state.clone());
        assert_eq!(delivery.available, state.available);
        assert_eq!(delivery_to_state(&delivery), state);
    }

    #[test]
    fn funding_update_reduces_margin_and_total() {
        let mut tracker = PerpTracker {
            state: PerpPosition {
                size: Decimal::from(2),
                entry_price: Decimal::from(100),
                margin: Decimal::from(10),
                realized_pnl: Decimal::from(1),
            },
            total: Decimal::from(20),
            leverage: 5,
            fee_rate: Decimal::ZERO,
        };
        trailer_funding_update(&mut tracker, Decimal::from(3));
        assert_eq!(tracker.state.margin, Decimal::from(7));
        assert_eq!(tracker.total, Decimal::from(17));
    }
}
