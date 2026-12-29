// API-SPT-08: Self-trade prevention / owner identity REST gap and same-owner execution.

use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::assertions::{TestResult, ensure, require_json_object};
use crate::flows::{get_assets, value_decimal};
use crate::oracle::{
    apply_spot_trade_rows, balance_differences, decimal_text, parse_decimal_str,
};
use crate::stack::TestContext;
use crate::trading::{
    cancel_compat_order, cleanup_open_orders_with_prefix, fetch_compat_order, fetch_midpoint,
    fetch_user_trades, filter_trade_rows_for_ids, merge_fields, place_native_settle,
    spot_limit_ticket, wait_compat_order,
};

pub const CASE_ID: &str = "API-SPT-08";
pub const CASE_NAME: &str = "Self-trade prevention and owner identity";
pub const SUITE: &str = "spot";
pub const DESCRIPTION: &str =
    "REST PlaceTicket exposes no STP owner/mode control: same-owner orders self-trade with selfTradePreventionMode NONE and an unknown STP field is ignored; the engine-only gap is pinned.";

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let user = ctx.user("spot_maker")?;
    let spot = ctx.profile.symbols.spot.clone();
    let tick = parse_decimal_str(&spot.price_tick, "spot tick")?;
    let prefix = "-spt08-";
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

    ensure(
        ctx.manifest
            .known_gaps
            .iter()
            .any(|gap| gap.id == "rest-stp-owner-identity-not-exposed"),
        "manifest must record rest-stp-owner-identity-not-exposed",
    )?;
    let baseline = get_assets(&mut ctx.client, &spot.target, user)?;
    let mid = fetch_midpoint(&mut ctx.client, "/api/v3/depth", &spot.symbol, tick)?;
    let mid_text = decimal_text(mid);
    let maker_id = ctx.client_id("spt08-maker");
    let maker_ticket = merge_fields(
        &spot_limit_ticket(&spot.target, user, "Buy", &mid_text, "0.02", &maker_id),
        &[("self_trade_prevention_mode", json!("EXPIRE_BOTH"))],
    );
    let maker = place_native_settle(
        &mut ctx.client,
        &maker_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "stp maker open",
    )?;
    let maker_seq = maker.sequence()?;
    let taker_id = ctx.client_id("spt08-taker");
    let taker_ticket = merge_fields(
        &spot_limit_ticket(&spot.target, user, "Sell", &mid_text, "0.01", &taker_id),
        &[
            ("tif", json!("IOC")),
            ("self_trade_prevention_mode", json!("EXPIRE_BOTH")),
        ],
    );
    let taker = place_native_settle(
        &mut ctx.client,
        &taker_ticket,
        &["filled"],
        order_timeout,
        poll_interval,
        "stp taker fill",
    )?;
    let taker_seq = taker.sequence()?;

    for (label, seq) in [("maker", maker_seq), ("taker", taker_seq)] {
        let response = fetch_compat_order(
            &mut ctx.client,
            "/api/v3/order",
            &spot.symbol,
            user,
            Some(seq),
            None,
        )?;
        let body = require_json_object(&response, Some(200))?.clone();
        ensure(
            body.get("selfTradePreventionMode").and_then(Value::as_str) == Some("NONE"),
            format!("{label} STP projection mismatch: {body:?}"),
        )?;
    }
    let maker_partial = wait_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(maker_seq),
        None,
        &["PARTIALLY_FILLED"],
        order_timeout,
        poll_interval,
        "stp maker partial",
    )?;
    ensure(
        value_decimal(&maker_partial, "executedQty")? == Decimal::from_str_exact("0.01").unwrap(),
        format!("same-owner self-trade did not fill: {maker_partial}"),
    )?;
    let trades = fetch_user_trades(
        &mut ctx.client,
        "/api/v3/myTrades",
        &spot.symbol,
        user,
        1000,
    )?;
    let rows = filter_trade_rows_for_ids(&trades, &[maker_seq, taker_seq]);
    ensure(
        rows.len() == 2,
        format!("expected maker+taker self-trade rows, got {}", rows.len()),
    )?;
    let is_maker_count = rows
        .iter()
        .filter(|row| row.get("isMaker").and_then(Value::as_bool) == Some(true))
        .count();
    ensure(
        is_maker_count == 1,
        format!("self-trade should have exactly one maker row: {rows:?}"),
    )?;
    let expected = apply_spot_trade_rows(&baseline, &rows, &spot.base_asset, &spot.quote_asset)?;
    let after_fill = get_assets(&mut ctx.client, &spot.target, user)?;
    let _ = choose_release(&mut ctx.client, &spot, user, maker_seq, order_timeout, poll_interval)?;
    let after_cancel = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&expected, &after_cancel);
    ensure(
        diffs.is_empty(),
        format!("self-trade balance mismatch: {diffs:?} after_fill_diff={:?}", balance_differences(&expected, &after_fill)),
    )?;
    let _ = cancel_compat_order;
    Ok(())
}

fn choose_release(
    client: &mut crate::client::Client,
    spot: &crate::stack::SpotProfile,
    user: u64,
    seq: u64,
    timeout: std::time::Duration,
    interval: std::time::Duration,
) -> TestResult<Value> {
    cancel_compat_order(
        client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(seq),
        None,
        timeout,
        interval,
        "stp maker cancel remainder",
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn stp_gap_is_pinned_in_manifest_contract() {
        let root = crate::routes::default_repo_root();
        let (errors, manifest) = crate::routes::check_repo_contract(&root).unwrap();
        assert!(errors.is_empty());
        assert!(
            manifest
                .known_gaps
                .iter()
                .any(|gap| gap.id == "rest-stp-owner-identity-not-exposed")
        );
    }
}
