// API-SPT-03: Spot market orders, exact quote/commission accounting and the pinned quote-volume gap.

use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::assertions::{
    TestResult, ensure, expect_legacy_error, expect_shared_error, require_json_object,
};
use crate::flows::{get_assets, place_native, value_decimal};
use crate::oracle::{
    apply_spot_trade_rows, balance_differences, decimal_text, parse_decimal_str,
};
use crate::stack::TestContext;
use crate::trading::{
    cleanup_open_orders_with_prefix, fetch_compat_order, fetch_open_orders, fetch_user_trades,
    filter_trade_rows_for_ids, merge_fields, place_native_settle, sorted_trades_for_order,
    spot_limit_ticket, trade_total, wait_compat_order,
};

pub const CASE_ID: &str = "API-SPT-03";
pub const CASE_NAME: &str = "Market orders";
pub const SUITE: &str = "spot";
pub const DESCRIPTION: &str =
    "Base-volume market buy/sell sweeps with exact quote spend, received-asset fees, no resting remainder, and pinned quoteOrderQty rejection in ledger mode.";

fn market_ticket(
    target: &str,
    user: u64,
    side: &str,
    volume: &str,
    volume_unit: &str,
    client_id: &str,
) -> Value {
    json!({
        "target": target,
        "user_id": user,
        "side": side,
        "type": "Market",
        "tif": "IOC",
        "volume": volume,
        "volume_unit": volume_unit,
        "maker_fee_rate": "0",
        "taker_fee_rate": "0.001",
        "client_order_id": client_id,
        "wait_ms": 0,
    })
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let user = ctx.user("spot_taker")?;
    let spot = ctx.profile.symbols.spot.clone();
    let prefix = "-spt03-";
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

    // ------------------------------------------------------------ market buy and sell
    for (side, label) in [("Buy", "buy"), ("Sell", "sell")] {
        let before = get_assets(&mut ctx.client, &spot.target, user)?;
        let cid = ctx.client_id(&format!("spt03-{label}"));
        let ticket = market_ticket(&spot.target, user, side, "0.01", "base", &cid);
        let outcome = place_native_settle(
            &mut ctx.client,
            &ticket,
            &["filled"],
            order_timeout,
            poll_interval,
            &format!("market {label} fill"),
        )?;
        let seq = outcome.sequence()?;
        let view = wait_compat_order(
            &mut ctx.client,
            "/api/v3/order",
            &spot.symbol,
            user,
            Some(seq),
            None,
            &["FILLED"],
            order_timeout,
            poll_interval,
            &format!("market {label} compat"),
        )?;
        ensure(
            view.get("type").and_then(Value::as_str) == Some("MARKET")
                && view.get("status").and_then(Value::as_str) == Some("FILLED")
                && value_decimal(&view, "origQty")? == Decimal::from_str_exact("0.01").unwrap()
                && value_decimal(&view, "executedQty")? == Decimal::from_str_exact("0.01").unwrap()
                && value_decimal(&view, "origQuoteOrderQty")? == Decimal::ZERO,
            format!("market {label} order view mismatch: {view}"),
        )?;
        let trades = fetch_user_trades(
            &mut ctx.client,
            "/api/v3/myTrades",
            &spot.symbol,
            user,
            1000,
        )?;
        let fills = sorted_trades_for_order(&trades, seq);
        ensure(!fills.is_empty(), format!("market {label} produced no trades"))?;
        let qty = trade_total(&fills, "qty")?;
        let quote = trade_total(&fills, "quoteQty")?;
        ensure(
            qty == Decimal::from_str_exact("0.01").unwrap()
                && quote > Decimal::ZERO
                && value_decimal(&view, "cummulativeQuoteQty")?
                    == quote.trunc_with_scale(18),
            format!("market {label} trade totals mismatch: {fills:?}"),
        )?;
        for row in &fills {
            ensure(
                row.get("isMaker").and_then(Value::as_bool) == Some(false),
                format!("market {label} fill must be taker: {row}"),
            )?;
            let commission = value_decimal(row, "commission")?;
            ensure(commission > Decimal::ZERO, "expected nonzero taker commission")?;
            let expected_asset = if side == "Buy" {
                &spot.base_asset
            } else {
                &spot.quote_asset
            };
            ensure(
                row.get("commissionAsset").and_then(Value::as_str)
                    == Some(expected_asset.as_str()),
                format!("market {label} fee asset mismatch: {row}"),
            )?;
        }
        let expected =
            apply_spot_trade_rows(&before, &fills, &spot.base_asset, &spot.quote_asset)?;
        let after = get_assets(&mut ctx.client, &spot.target, user)?;
        let diffs = balance_differences(&expected, &after);
        ensure(
            diffs.is_empty(),
            format!("market {label} balance mismatch: {diffs:?}"),
        )?;
        let open = fetch_open_orders(&mut ctx.client, "/api/v3/openOrders", &spot.symbol, user)?;
        ensure(
            open.iter().all(|row| {
                row.get("clientOrderId").and_then(Value::as_str) != Some(cid.as_str())
            }),
            format!("market {label} left resting order"),
        )?;
        let _ = crate::trading::fetch_user_trades;
        let _ = filter_trade_rows_for_ids;
    }

    // ------------------------------------------------------------ quote-volume contract gap
    ensure(
        ctx.manifest
            .known_gaps
            .iter()
            .any(|gap| gap.id == "spot-quote-volume-rejected-in-ledger-mode"),
        "manifest must record spot-quote-volume-rejected-in-ledger-mode",
    )?;
    let before_quote = get_assets(&mut ctx.client, &spot.target, user)?;
    let native_quote_cid = ctx.client_id("spt03-quote-native");
    let native_quote = place_native(
        &mut ctx.client,
        &market_ticket(
            &spot.target,
            user,
            "Buy",
            "0.05",
            "quote",
            &native_quote_cid,
        ),
    )?;
    expect_legacy_error(
        &native_quote,
        400,
        -1100,
        "bad_request",
        Some("base-volume"),
    )?;
    let v3_quote = ctx.client.post_form(
        "/api/v3/order",
        &[
            ("symbol", spot.symbol.clone()),
            ("side", "BUY".into()),
            ("type", "MARKET".into()),
            ("quoteOrderQty", "0.05".into()),
            ("userId", user.to_string()),
            ("newClientOrderId", ctx.client_id("spt03-quote-v3")),
            ("newOrderRespType", "RESULT".into()),
        ],
    )?;
    expect_shared_error(
        &v3_quote,
        400,
        -1100,
        "bad_request",
        Some("base-volume"),
    )?;
    let after_quote = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&before_quote, &after_quote);
    ensure(
        diffs.is_empty(),
        format!("quote-volume rejection mutated balances: {diffs:?}"),
    )?;
    let open = fetch_open_orders(&mut ctx.client, "/api/v3/openOrders", &spot.symbol, user)?;
    ensure(
        open.iter().all(|row| {
            !row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_some_and(|cid| cid.contains(prefix))
        }),
        "SPT-03 left an open order",
    )?;
    let _ = fetch_compat_order;
    let _ = merge_fields;
    let _ = spot_limit_ticket;
    let _ = decimal_text;
    let _ = parse_decimal_str;
    let _ = require_json_object;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn market_ticket_is_base_first_and_taker_fee_bearing() {
        let ticket = market_ticket("gbpusd", 7, "Buy", "0.01", "base", "cid");
        assert_eq!(ticket["type"], "Market");
        assert_eq!(ticket["tif"], "IOC");
        assert_eq!(ticket["volume_unit"], "base");
        assert_eq!(ticket["taker_fee_rate"], "0.001");
        assert_eq!(ticket["client_order_id"], "cid");
    }
}
