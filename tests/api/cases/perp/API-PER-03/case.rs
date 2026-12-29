// API-PER-03: Perp leverage/margin holds, fee/PnL rows and transfer bridge.

use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::assertions::{
    Failure, TestResult, ensure, expect_legacy_error, poll_until, require_json_array,
    require_json_object, require_status,
};
use crate::flows::{place_native, transfer_request, value_decimal};
use crate::oracle::{
    PerpPosition, apply_perp_fill, balance_differences, decimal_text, parse_decimal_str,
};
use crate::stack::TestContext;
use crate::trading::{
    PerpAccountState, cleanup_open_orders_with_prefix, fetch_depth, fetch_midpoint,
    fetch_user_trades, filter_trade_rows_for_ids, freeze_asset_amount, freeze_preview,
    parse_perp_account, perp_limit_ticket, place_native_settle, sorted_trades_for_order,
    trade_total,
};

pub const CASE_ID: &str = "API-PER-03";
pub const CASE_NAME: &str = "Margin, leverage and fees";
pub const SUITE: &str = "perp";
pub const DESCRIPTION: &str =
    "Leverage validation and cap, exact initial-margin and fee holds by leverage, taker fee/PnL rows in userTrades and income, and Spot<->perp transfer idempotency plus failed withdrawal.";

fn perp_account(ctx: &mut TestContext, user: u64) -> TestResult<PerpAccountState> {
    let target = ctx.profile.symbols.perp.target.clone();
    let response = ctx.client.get(
        "/api/v1/perp/account",
        &[("target", target), ("user_id", user.to_string())],
    )?;
    let body = require_json_object(&response, Some(200))?.clone();
    parse_perp_account(&Value::Object(body))
}

fn wait_transfer_state(
    ctx: &mut TestContext,
    user: u64,
    transfer_id: &str,
    wanted: &str,
    timeout: std::time::Duration,
    interval: std::time::Duration,
) -> TestResult<Value> {
    poll_until(
        &format!("transfer {transfer_id} -> {wanted}"),
        timeout,
        interval,
        || {
            let response = ctx.client.get(
                "/api/v1/wallet/transfers",
                &[("user_id", user.to_string()), ("limit", "256".into())],
            )?;
            if response.status != 200 || !response.is_json() {
                return Ok(None);
            }
            let Some(rows) = response.body.as_array() else {
                return Ok(None);
            };
            let Some(row) = rows.iter().find(|row| {
                row.get("transfer_id")
                    .map(|value| {
                        value
                            .as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| value.to_string())
                    })
                    .as_deref()
                    == Some(transfer_id)
            }) else {
                return Ok(None);
            };
            if row.get("state").and_then(Value::as_str) == Some(wanted) {
                Ok(Some(row.clone()))
            } else {
                Ok(None)
            }
        },
    )
}

fn expected_fee(quote: Decimal, rate: Decimal) -> Decimal {
    (quote * rate).trunc_with_scale(18)
}

fn flatten_if_needed(
    ctx: &mut TestContext,
    user: u64,
    leverage: u32,
    timeout: std::time::Duration,
    interval: std::time::Duration,
) -> TestResult<PerpAccountState> {
    let perp = ctx.profile.symbols.perp.clone();
    let account = perp_account(ctx, user)?;
    if account.size.is_zero() {
        return Ok(account);
    }
    let side = if account.size > Decimal::ZERO {
        "Sell"
    } else {
        "Buy"
    };
    let ticket = json!({
        "target": perp.target,
        "user_id": user,
        "side": side,
        "type": "Market",
        "tif": "IOC",
        "volume": decimal_text(account.size.abs()),
        "volume_unit": "base",
        "leverage": leverage,
        "reduce_only": true,
        "maker_fee_rate": "0",
        "taker_fee_rate": "0",
        "client_order_id": ctx.client_id("per03-flatten"),
        "wait_ms": 0,
    });
    let outcome = place_native_settle(
        &mut ctx.client,
        &ticket,
        &["filled"],
        timeout,
        interval,
        "flatten perp position",
    )?;
    let _ = outcome.sequence()?;
    poll_until(
        "flatten reaches flat",
        timeout,
        interval,
        || {
            let account = perp_account(ctx, user)?;
            if account.size.is_zero() && account.held.is_zero() {
                Ok(Some(account))
            } else {
                Ok(None)
            }
        },
    )
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let transfer_timeout = ctx.timing().transfer_timeout();
    let user = ctx.user("perp_taker")?;
    let perp = ctx.profile.symbols.perp.clone();
    let spot = ctx.profile.symbols.spot.clone();
    let leverage = perp.default_test_leverage;
    let tick = parse_decimal_str(&perp.price_tick, "perp tick")?;
    let prefix = "-per03-";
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

    // ------------------------------------------------------------ leverage validation
    let baseline = flatten_if_needed(ctx, user, leverage, order_timeout, poll_interval)?;
    ensure(
        baseline.size.is_zero() && baseline.held.is_zero(),
        format!("PER-03 baseline must be flat: {baseline:?}"),
    )?;
    let mid = fetch_midpoint(&mut ctx.client, "/fapi/v1/depth", &perp.symbol, tick)?;
    let mid_text = decimal_text(mid);
    let hold_price = crate::oracle::floor_multiple(
        (mid * Decimal::from_str_exact("0.98").unwrap()).trunc_with_scale(18),
        tick,
    )?;
    let hold_text = decimal_text(hold_price);
    for (label, leverage_value) in [
        ("zero", json!(0)),
        ("above-max", json!(perp.max_leverage + 1)),
        ("non-integer", json!(2.5)),
    ] {
        let payload = json!({
            "target": perp.target,
            "user_id": user,
            "side": "Buy",
            "type": "Limit",
            "tif": "GTC",
            "price": mid_text,
            "volume": "0.0001",
            "volume_unit": "base",
            "leverage": leverage_value,
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": ctx.client_id(&format!("per03-bad-lev-{label}")),
            "wait_ms": 0,
        });
        let response = place_native(&mut ctx.client, &payload)?;
        if response.is_json() {
            expect_legacy_error(&response, 400, -1100, "bad_request", None)?;
        } else {
            ensure(
                response.status == 400,
                format!("non-JSON leverage rejection gap changed: {}", response.summary()),
            )?;
        }
        ensure(
            perp_account(ctx, user)? == baseline,
            format!("bad leverage {label} mutated account"),
        )?;
    }

    // ------------------------------------------------------------ holds by leverage and fee reserve
    let mut holds = Vec::new();
    for (label, lev) in [("lev1", 1u32), ("levmax", perp.max_leverage)] {
        let before = perp_account(ctx, user)?;
        let cid = ctx.client_id(&format!("per03-hold-{label}"));
        let ticket = crate::trading::merge_fields(
            &perp_limit_ticket(
                &perp.target,
                user,
                "Buy",
                &hold_text,
                "0.0001",
                lev,
                &cid,
            ),
            &[
                ("maker_fee_rate", json!("0.0002")),
                ("taker_fee_rate", json!("0.0005")),
            ],
        );
        let freeze = freeze_preview(&mut ctx.client, &ticket)?;
        let (asset, amount) = freeze_asset_amount(&freeze)?;
        ensure(asset == perp.margin_asset, "perp fee hold asset mismatch")?;
        let placed = place_native_settle(
            &mut ctx.client,
            &ticket,
            &["open"],
            order_timeout,
            poll_interval,
            &format!("perp hold {label} open"),
        )?;
        let seq = placed.sequence()?;
        let account = perp_account(ctx, user)?;
        ensure(
            account.available == before.available - amount
                && account.held == before.held + amount,
            format!(
                "{label} hold mismatch: expected {} got avail={} held={}",
                decimal_text(amount),
                decimal_text(account.available),
                decimal_text(account.held)
            ),
        )?;
        holds.push((lev, amount));
        let _ = crate::trading::cancel_compat_order(
            &mut ctx.client,
            "/fapi/v1/order",
            &perp.symbol,
            user,
            Some(seq),
            None,
            order_timeout,
            poll_interval,
            &format!("perp hold {label} cancel"),
        )?;
        let restored = perp_account(ctx, user)?;
        ensure(
            restored == before,
            format!("{label} cancel did not restore account"),
        )?;
    }
    ensure(
        holds[0].1 > holds[1].1,
        format!("higher leverage should reduce margin hold: {holds:?}"),
    )?;

    // ------------------------------------------------------------ fees and PnL in userTrades/income
    let account_flat = perp_account(ctx, user)?;
    let fee_rate = Decimal::from_str_exact("0.001").unwrap();
    let open_ticket = json!({
        "target": perp.target,
        "user_id": user,
        "side": "Buy",
        "type": "Market",
        "tif": "IOC",
        "volume": "0.0005",
        "volume_unit": "base",
        "leverage": leverage,
        "maker_fee_rate": "0.001",
        "taker_fee_rate": "0.001",
        "client_order_id": ctx.client_id("per03-open"),
        "wait_ms": 0,
    });
    let open = place_native_settle(
        &mut ctx.client,
        &open_ticket,
        &["filled"],
        order_timeout,
        poll_interval,
        "perp fee open",
    )?;
    let open_seq = open.sequence()?;
    let open_trades_all = fetch_user_trades(
        &mut ctx.client,
        "/fapi/v1/userTrades",
        &perp.symbol,
        user,
        1000,
    )?;
    let open_fills = sorted_trades_for_order(&open_trades_all, open_seq);
    ensure(!open_fills.is_empty(), "open produced no userTrades rows")?;
    ensure(
        trade_total(&open_fills, "qty")? == Decimal::from_str_exact("0.0005").unwrap(),
        "open filled quantity mismatch",
    )?;
    let mut position = PerpPosition {
        size: Decimal::ZERO,
        entry_price: Decimal::ZERO,
        margin: Decimal::ZERO,
        realized_pnl: account_flat.realized_pnl,
    };
    let mut open_fees = Decimal::ZERO;
    for row in &open_fills {
        let qty = value_decimal(row, "qty")?;
        let quote = value_decimal(row, "quoteQty")?;
        let commission = value_decimal(row, "commission")?;
        let fee = expected_fee(quote, fee_rate);
        ensure(
            commission == fee && fee > Decimal::ZERO,
            format!("open commission mismatch: {row}"),
        )?;
        open_fees += commission;
        position = apply_perp_fill(position, qty, value_decimal(row, "price")?, leverage)?;
    }
    let account_open = perp_account(ctx, user)?;
    ensure(
        account_open.size == position.size
            && account_open.entry_price == position.entry_price
            && account_open.margin == position.margin
            && account_open.realized_pnl == position.realized_pnl
            && account_open.held == position.margin,
        format!(
            "ledger position mismatch after fee open: account={account_open:?} oracle={position:?}"
        ),
    )?;

    let close_ticket = json!({
        "target": perp.target,
        "user_id": user,
        "side": "Sell",
        "type": "Market",
        "tif": "IOC",
        "volume": "0.0005",
        "volume_unit": "base",
        "leverage": leverage,
        "reduce_only": true,
        "maker_fee_rate": "0.001",
        "taker_fee_rate": "0.001",
        "client_order_id": ctx.client_id("per03-close"),
        "wait_ms": 0,
    });
    let close = place_native_settle(
        &mut ctx.client,
        &close_ticket,
        &["filled"],
        order_timeout,
        poll_interval,
        "perp fee close",
    )?;
    let close_seq = close.sequence()?;
    let all_trades = fetch_user_trades(
        &mut ctx.client,
        "/fapi/v1/userTrades",
        &perp.symbol,
        user,
        1000,
    )?;
    let close_fills = sorted_trades_for_order(&all_trades, close_seq);
    ensure(!close_fills.is_empty(), "close produced no userTrades rows")?;
    let mut close_fees = Decimal::ZERO;
    for row in &close_fills {
        let qty = value_decimal(row, "qty")?;
        let quote = value_decimal(row, "quoteQty")?;
        let commission = value_decimal(row, "commission")?;
        let fee = expected_fee(quote, fee_rate);
        ensure(
            commission == fee && fee > Decimal::ZERO,
            format!("close commission mismatch: {row}"),
        )?;
        close_fees += commission;
        position = apply_perp_fill(position, -qty, value_decimal(row, "price")?, leverage)?;
    }
    ensure(
        position.size.is_zero() && position.margin.is_zero(),
        format!("fee close did not flatten oracle: {position:?}"),
    )?;
    let account_closed = perp_account(ctx, user)?;
    ensure(
        account_closed.size == position.size
            && account_closed.entry_price == position.entry_price
            && account_closed.margin == position.margin
            && account_closed.realized_pnl == position.realized_pnl
            && account_closed.held.is_zero(),
        format!(
            "ledger position mismatch after fee close: account={account_closed:?} oracle={position:?}"
        ),
    )?;

    let income_response = ctx.client.get(
        "/fapi/v1/income",
        &[
            ("symbol", perp.symbol.clone()),
            ("userId", user.to_string()),
            ("limit", "500".into()),
        ],
    )?;
    let income = require_json_array(&income_response, Some(200))?;
    for (label, seq, fees, trades) in [
        ("open", open_seq, open_fees, &open_fills),
        ("close", close_seq, close_fees, &close_fills),
    ] {
        let commission_income: Decimal = income
            .iter()
            .filter(|row| {
                row.get("orderId").and_then(Value::as_u64) == Some(seq)
                    && row.get("incomeType").and_then(Value::as_str) == Some("COMMISSION")
            })
            .map(|row| value_decimal(row, "income"))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .sum();
        ensure(
            commission_income == -fees,
            format!("{label} income COMMISSION mismatch: {commission_income} vs {}", -fees),
        )?;
        let projected_pnl: Decimal = trades
            .iter()
            .map(|row| value_decimal(row, "realizedPnl"))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .sum();
        let pnl_income: Decimal = income
            .iter()
            .filter(|row| {
                row.get("orderId").and_then(Value::as_u64) == Some(seq)
                    && row.get("incomeType").and_then(Value::as_str) == Some("REALIZED_PNL")
            })
            .map(|row| value_decimal(row, "income"))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .sum();
        ensure(
            pnl_income == projected_pnl,
            format!("{label} income REALIZED_PNL mismatch: {pnl_income} vs {projected_pnl}"),
        )?;
    }

    // ------------------------------------------------------------ bridge idempotency and withdrawal failure
    let assets_before = crate::flows::get_assets(&mut ctx.client, &spot.target, user)?;
    let account_before = perp_account(ctx, user)?;
    let deposit_id = ctx.client_id("per03-deposit");
    let deposit = transfer_request(
        &mut ctx.client,
        user,
        &perp.target,
        "deposit",
        "1",
        &deposit_id,
        true,
    )?;
    require_status(&deposit, &[202])?;
    let deposit_body = require_json_object(&deposit, Some(202))?.clone();
    let tid = deposit_body["transfer_id"]
        .as_str()
        .ok_or_else(|| Failure::new("deposit missing transfer_id"))?
        .to_string();
    let retry = transfer_request(
        &mut ctx.client,
        user,
        &perp.target,
        "deposit",
        "1",
        &deposit_id,
        true,
    )?;
    let retry_body = require_json_object(&retry, Some(202))?.clone();
    ensure(
        retry_body.get("transfer_id").and_then(Value::as_str) == Some(tid.as_str()),
        "deposit retry changed transfer_id",
    )?;
    wait_transfer_state(
        ctx,
        user,
        &tid,
        "complete",
        transfer_timeout,
        poll_interval,
    )?;
    let assets_after = crate::flows::get_assets(&mut ctx.client, &spot.target, user)?;
    let expected = crate::oracle::adjust_free(
        &assets_before,
        &perp.margin_asset,
        Decimal::from(-1),
    );
    let diffs = balance_differences(&expected, &assets_after);
    ensure(diffs.is_empty(), format!("deposit spot mismatch: {diffs:?}"))?;
    let account_after_deposit = perp_account(ctx, user)?;
    ensure(
        account_after_deposit.available == account_before.available + Decimal::from(1)
            && account_after_deposit.held == account_before.held,
        "deposit perp available mismatch",
    )?;
    let withdraw_id = ctx.client_id("per03-withdraw");
    let withdraw = transfer_request(
        &mut ctx.client,
        user,
        &perp.target,
        "withdraw",
        "1",
        &withdraw_id,
        true,
    )?;
    let withdraw_body = require_json_object(&withdraw, Some(202))?.clone();
    let wtid = withdraw_body["transfer_id"]
        .as_str()
        .ok_or_else(|| Failure::new("withdraw missing transfer_id"))?
        .to_string();
    wait_transfer_state(
        ctx,
        user,
        &wtid,
        "complete",
        transfer_timeout,
        poll_interval,
    )?;
    let account_after_withdraw = perp_account(ctx, user)?;
    ensure(
        account_after_withdraw == account_before,
        "withdraw did not restore perp account",
    )?;
    let failing_id = ctx.client_id("per03-insufficient");
    let failing = transfer_request(
        &mut ctx.client,
        user,
        &perp.target,
        "withdraw",
        "999999999",
        &failing_id,
        true,
    )?;
    let failing_body = require_json_object(&failing, Some(202))?.clone();
    let ftid = failing_body["transfer_id"]
        .as_str()
        .ok_or_else(|| Failure::new("failing transfer missing transfer_id"))?
        .to_string();
    let failed = wait_transfer_state(
        ctx,
        user,
        &ftid,
        "failed",
        transfer_timeout,
        poll_interval,
    )?;
    ensure(
        failed
            .get("reason")
            .and_then(Value::as_str)
            .is_some_and(|reason| reason.contains("insufficient_collateral")),
        format!("failed withdraw reason mismatch: {failed}"),
    )?;
    ensure(
        perp_account(ctx, user)? == account_before,
        "failed withdrawal mutated perp account",
    )?;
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
            .filter(|row| {
                row.get("transactionId").and_then(Value::as_str) == Some(tid.as_str())
                    && row.get("incomeType").and_then(Value::as_str) == Some("TRANSFER")
            })
            .count()
            == 1,
        "deposit TRANSFER income row mismatch",
    )?;
    let open = crate::trading::fetch_open_orders(
        &mut ctx.client,
        "/fapi/v1/openOrders",
        &perp.symbol,
        user,
    )?;
    ensure(
        open.iter().all(|row| {
            !row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_some_and(|cid| cid.contains(prefix))
        }),
        "PER-03 left open orders",
    )?;
    let _ = filter_trade_rows_for_ids;
    let _ = fetch_depth;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expected_fee_truncates_to_18_decimals() {
        assert_eq!(
            expected_fee(
                Decimal::from_str_exact("10").unwrap(),
                Decimal::from_str_exact("0.001").unwrap()
            ),
            Decimal::from_str_exact("0.01").unwrap()
        );
        assert_eq!(
            expected_fee(
                Decimal::from_str_exact("0.00001").unwrap(),
                Decimal::from_str_exact("0.001").unwrap()
            ),
            Decimal::from_str_exact("0.000000010000000000").unwrap()
        );
    }
}
