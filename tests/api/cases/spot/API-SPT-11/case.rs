// API-SPT-11: Spot balance reconciliation, holds and conservation.

use std::time::Duration;

use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::assertions::{Failure, TestResult, ensure};
use crate::flows::{
    get_assets, transfer_request, wait_transfer_complete,
};
use crate::oracle::{
    Balance, apply_spot_trade_rows, balance_differences, decimal_text, lock_and_reduce_free,
    parse_decimal_str,
};
use crate::stack::TestContext;
use crate::trading::{
    cleanup_open_orders_with_prefix, combined_asset_totals, fetch_compat_order, fetch_depth,
    fetch_midpoint, fetch_open_orders, fetch_user_trades, filter_trade_rows_for_ids,
    freeze_asset_amount, freeze_preview, merge_fields, place_native_settle, spot_limit_ticket,
};

pub const CASE_ID: &str = "API-SPT-11";
pub const CASE_NAME: &str = "Spot reconciliation and conservation";
pub const SUITE: &str = "spot";
pub const DESCRIPTION: &str =
    "Per-asset balance conservation across resting holds, a fill and transfer round-trip; open-order holds equal freeze estimates and no accepted operation makes a balance negative.";

fn depth_bid_ask(depth: &Value) -> TestResult<(Decimal, Decimal)> {
    let bid = depth
        .get("bids")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get(0))
        .ok_or_else(|| Failure::new("depth missing bid"))?;
    let ask = depth
        .get("asks")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get(0))
        .ok_or_else(|| Failure::new("depth missing ask"))?;
    Ok((
        crate::oracle::parse_decimal_value(bid, "bid")?,
        crate::oracle::parse_decimal_value(ask, "ask")?,
    ))
}

fn check_non_negative(balances: &std::collections::BTreeMap<String, Balance>) -> TestResult<()> {
    for (asset, balance) in balances {
        ensure(
            balance.free >= Decimal::ZERO && balance.locked >= Decimal::ZERO,
            format!(
                "{asset} negative balance: free={} locked={}",
                decimal_text(balance.free),
                decimal_text(balance.locked)
            ),
        )?;
    }
    Ok(())
}

fn expect_balances(
    expected: &std::collections::BTreeMap<String, Balance>,
    actual: &std::collections::BTreeMap<String, Balance>,
    label: &str,
) -> TestResult<()> {
    let diffs = balance_differences(expected, actual);
    ensure(diffs.is_empty(), format!("{label}: {diffs:?}"))
}

fn expect_totals(
    expected: &std::collections::BTreeMap<String, Decimal>,
    actual: &std::collections::BTreeMap<String, Balance>,
    label: &str,
) -> TestResult<()> {
    let totals = combined_asset_totals(actual);
    for (asset, want) in expected {
        let got = totals.get(asset).copied().unwrap_or(Decimal::ZERO);
        ensure(
            got == *want,
            format!(
                "{label}: {asset} total expected {}, got {}",
                decimal_text(*want),
                decimal_text(got)
            ),
        )?;
    }
    Ok(())
}

fn account_matches_assets(
    ctx: &mut TestContext,
    user: u64,
    assets: &std::collections::BTreeMap<String, Balance>,
) -> TestResult<()> {
    let response = ctx.client.get("/api/v3/account", &[("userId", user.to_string())])?;
    let body = crate::assertions::require_json_object(&response, Some(200))?.clone();
    let balances =
        crate::oracle::balances_from_account_body(&Value::Object(body))?;
    expect_balances(assets, &balances, "v3 account vs /api/v1/assets")
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let transfer_timeout = ctx.timing().transfer_timeout();
    let user = ctx.user("pagination")?;
    let spot = ctx.profile.symbols.spot.clone();
    let perp = ctx.profile.symbols.perp.clone();
    let tick = parse_decimal_str(&spot.price_tick, "spot tick")?;
    let prefix = "-spt11-";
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

    // ------------------------------------------------------------ holds exactly match freeze estimates
    let baseline = get_assets(&mut ctx.client, &spot.target, user)?;
    check_non_negative(&baseline)?;
    let depth = fetch_depth(&mut ctx.client, "/api/v3/depth", &spot.symbol, 5)?;
    let (bid, ask) = depth_bid_ask(&depth)?;
    let low = crate::oracle::floor_multiple(
        bid - Decimal::from_str_exact("0.05").unwrap(),
        tick,
    )?;
    let high = crate::oracle::floor_multiple(
        ask + Decimal::from_str_exact("0.05").unwrap(),
        tick,
    )?;
    ensure(low > Decimal::ZERO, "spt11 resting buy price not positive")?;
    let low_text = decimal_text(low);
    let high_text = decimal_text(high);

    let buy_id = ctx.client_id("spt11-buy");
    let sell_id = ctx.client_id("spt11-sell");
    let buy_ticket = merge_fields(
        &spot_limit_ticket(&spot.target, user, "Buy", &low_text, "0.02", &buy_id),
        &[
            ("maker_fee_rate", json!("0.001")),
            ("taker_fee_rate", json!("0.002")),
        ],
    );
    let sell_ticket = merge_fields(
        &spot_limit_ticket(&spot.target, user, "Sell", &high_text, "0.02", &sell_id),
        &[
            ("maker_fee_rate", json!("0.001")),
            ("taker_fee_rate", json!("0.002")),
        ],
    );
    let buy_freeze = freeze_preview(&mut ctx.client, &buy_ticket)?;
    let (buy_asset, buy_amount) = freeze_asset_amount(&buy_freeze)?;
    let sell_freeze = freeze_preview(&mut ctx.client, &sell_ticket)?;
    let (sell_asset, sell_amount) = freeze_asset_amount(&sell_freeze)?;
    let mut expected = lock_and_reduce_free(&baseline, &buy_asset, buy_amount);
    expected = lock_and_reduce_free(&expected, &sell_asset, sell_amount);

    let buy = place_native_settle(
        &mut ctx.client,
        &buy_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "reconciliation buy rest",
    )?;
    let buy_seq = buy.sequence()?;
    let sell = place_native_settle(
        &mut ctx.client,
        &sell_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "reconciliation sell rest",
    )?;
    let sell_seq = sell.sequence()?;
    let after_holds = get_assets(&mut ctx.client, &spot.target, user)?;
    check_non_negative(&after_holds)?;
    expect_balances(&expected, &after_holds, "resting holds mismatch")?;
    account_matches_assets(ctx, user, &after_holds)?;
    let baseline_totals = combined_asset_totals(&baseline);
    expect_totals(&baseline_totals, &after_holds, "holds must only move free<->locked")?;
    for seq in [buy_seq, sell_seq] {
        let _ = crate::trading::cancel_compat_order(
            &mut ctx.client,
            "/api/v3/order",
            &spot.symbol,
            user,
            Some(seq),
            None,
            order_timeout,
            poll_interval,
            "reconciliation hold cancel",
        )?;
    }
    crate::assertions::poll_until(
        "spt11 holds released",
        order_timeout,
        poll_interval,
        || {
            let assets = get_assets(&mut ctx.client, &spot.target, user)?;
            Ok(balance_differences(&baseline, &assets).is_empty().then_some(()))
        },
    )?;

    // ------------------------------------------------------------ market fill conservation
    let fill_id = ctx.client_id("spt11-fill");
    let fill_ticket = json!({
        "target": spot.target,
        "user_id": user,
        "side": "Buy",
        "type": "Market",
        "tif": "IOC",
        "volume": "0.01",
        "volume_unit": "base",
        "maker_fee_rate": "0",
        "taker_fee_rate": "0.001",
        "client_order_id": fill_id,
        "wait_ms": 0,
    });
    let fill = place_native_settle(
        &mut ctx.client,
        &fill_ticket,
        &["filled"],
        order_timeout,
        poll_interval,
        "reconciliation market fill",
    )?;
    let fill_seq = fill.sequence()?;
    let trades = fetch_user_trades(
        &mut ctx.client,
        "/api/v3/myTrades",
        &spot.symbol,
        user,
        1000,
    )?;
    let fills = filter_trade_rows_for_ids(&trades, &[fill_seq]);
    ensure(!fills.is_empty(), "expected market fill trade rows")?;
    let after_fill = get_assets(&mut ctx.client, &spot.target, user)?;
    check_non_negative(&after_fill)?;
    let expected_after_fill =
        apply_spot_trade_rows(&baseline, &fills, &spot.base_asset, &spot.quote_asset)?;
    expect_balances(&expected_after_fill, &after_fill, "fill conservation mismatch")?;
    account_matches_assets(ctx, user, &after_fill)?;

    // ------------------------------------------------------------ transfer round-trip conservation
    let before_transfer = after_fill.clone();
    let deposit_id = ctx.client_id("spt11-deposit");
    let deposit = transfer_request(
        &mut ctx.client,
        user,
        &perp.target,
        "deposit",
        "1",
        &deposit_id,
        true,
    )?;
    let deposit_body =
        Value::Object(crate::assertions::require_json_object(&deposit, Some(202))?.clone());
    let tid = crate::flows::value_str(&deposit_body, "transfer_id")?.to_string();
    wait_transfer_complete(
        &mut ctx.client,
        user,
        &tid,
        Some(&perp.target),
        transfer_timeout,
        poll_interval,
    )?;
    let after_deposit = get_assets(&mut ctx.client, &spot.target, user)?;
    let expected_deposit =
        crate::oracle::adjust_free(&before_transfer, &perp.margin_asset, Decimal::from(-1));
    expect_balances(
        &expected_deposit,
        &after_deposit,
        "deposit conservation mismatch",
    )?;
    let withdraw_id = ctx.client_id("spt11-withdraw");
    let withdraw = transfer_request(
        &mut ctx.client,
        user,
        &perp.target,
        "withdraw",
        "1",
        &withdraw_id,
        true,
    )?;
    let withdraw_body =
        Value::Object(crate::assertions::require_json_object(&withdraw, Some(202))?.clone());
    let wtid = crate::flows::value_str(&withdraw_body, "transfer_id")?.to_string();
    wait_transfer_complete(
        &mut ctx.client,
        user,
        &wtid,
        Some(&perp.target),
        transfer_timeout,
        poll_interval,
    )?;
    let after_roundtrip = crate::assertions::poll_until(
        "transfer round-trip restores balances",
        transfer_timeout,
        poll_interval,
        || {
            let assets = get_assets(&mut ctx.client, &spot.target, user)?;
            if balance_differences(&before_transfer, &assets).is_empty() {
                Ok(Some(assets))
            } else {
                Ok(None)
            }
        },
    )?;
    check_non_negative(&after_roundtrip)?;
    expect_balances(
        &before_transfer,
        &after_roundtrip,
        "round-trip transfer conservation",
    )?;
    account_matches_assets(ctx, user, &after_roundtrip)?;

    // No probe orders remain.
    let open = fetch_open_orders(&mut ctx.client, "/api/v3/openOrders", &spot.symbol, user)?;
    ensure(
        open.iter().all(|row| {
            !row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_some_and(|cid| cid.contains(prefix))
        }),
        "SPT-11 left open orders",
    )?;
    let _ = Duration::from_secs(1);
    let _ = fetch_compat_order;
    let _ = fetch_midpoint;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(text: &str) -> Decimal {
        Decimal::from_str_exact(text).unwrap()
    }

    #[test]
    fn non_negative_and_balance_table_checks_detect_violations() {
        let mut balances = std::collections::BTreeMap::new();
        balances.insert(
            "USD".to_string(),
            Balance {
                free: dec("1"),
                locked: dec("2"),
            },
        );
        check_non_negative(&balances).unwrap();
        expect_balances(&balances, &balances, "same").unwrap();
        let mut negative = balances.clone();
        negative.get_mut("USD").unwrap().free = dec("-0.01");
        assert!(check_non_negative(&negative).is_err());
        let totals = combined_asset_totals(&balances);
        expect_totals(&totals, &balances, "totals").unwrap();
        let mut worse = balances.clone();
        worse.get_mut("USD").unwrap().locked = dec("3");
        assert!(expect_totals(&totals, &worse, "totals").is_err());
        assert!(depth_bid_ask(&json!({"bids": []})).is_err());
    }
}
