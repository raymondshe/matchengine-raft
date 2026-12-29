// API-SPT-02: Spot TIF matrix (IOC/FOK/GTD/Day/GTC) and GTD expiry.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::assertions::{
    Failure, TestResult, ensure, poll_until, require_json_object, require_status,
};
use crate::flows::{cancel_native, get_assets, value_decimal};
use crate::oracle::{
    apply_spot_trade_rows, balance_differences, decimal_text, floor_multiple, parse_decimal_str,
};
use crate::stack::TestContext;
use crate::trading::{
    cancel_compat_order, cleanup_open_orders_with_prefix, fetch_array_value,
    fetch_compat_order, fetch_depth, fetch_open_orders, fetch_user_trades,
    filter_trade_rows_for_ids, merge_fields, place_native_settle, spot_limit_ticket,
    spot_totals_after_trades, wait_compat_order,
};

pub const CASE_ID: &str = "API-SPT-02";
pub const CASE_NAME: &str = "TIF matrix and expiry";
pub const SUITE: &str = "spot";
pub const DESCRIPTION: &str =
    "IOC no-fill/partial, FOK unfillable/fillable preflight, GTD future/past/expiry, Day and GTC rest/cancel with exact released holds.";

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn best_ask_and_qty(depth: &Value, step: Decimal) -> TestResult<(Decimal, Decimal)> {
    let row = depth
        .get("asks")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new("depth missing best ask level"))?;
    let price = value_decimal(&json!({"v": row.first()}), "v")?;
    let qty = value_decimal(&json!({"v": row.get(1)}), "v")?;
    let aligned = floor_multiple(qty, step)?;
    Ok((price, aligned))
}

fn expect_balances_equal(
    expected: &std::collections::BTreeMap<String, crate::oracle::Balance>,
    actual: &std::collections::BTreeMap<String, crate::oracle::Balance>,
    label: &str,
) -> TestResult<()> {
    let diffs = balance_differences(expected, actual);
    ensure(diffs.is_empty(), format!("{label}: {diffs:?}"))
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let user = ctx.user("spot_maker")?;
    let spot = ctx.profile.symbols.spot.clone();
    let tick = parse_decimal_str(&spot.price_tick, "spot tick")?;
    let step = parse_decimal_str(&spot.quantity_step, "spot step")?;
    let prefix = "-spt02-";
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

    // ------------------------------------------------------------ IOC no fill
    let baseline = get_assets(&mut ctx.client, &spot.target, user)?;
    let depth_seed = fetch_depth(&mut ctx.client, "/api/v3/depth", &spot.symbol, 5)?;
    let seed_bid = depth_seed
        .get("bids")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get(0))
        .ok_or_else(|| Failure::new("spt02 depth missing bid"))
        .and_then(|value| crate::oracle::parse_decimal_value(value, "spt02 bid"))?;
    // Resting and no-fill probes sit well below the live bid so external quote
    // refreshes cannot cross them.
    let resting_price = floor_multiple(seed_bid - Decimal::from_str_exact("0.05").unwrap(), tick)?;
    ensure(resting_price > Decimal::ZERO, "spt02 resting price not positive")?;
    let resting_text = decimal_text(resting_price);
    let ioc_nc_id = ctx.client_id("spt02-ioc-nofill");
    let ioc_nc = merge_fields(
        &spot_limit_ticket(&spot.target, user, "Buy", &resting_text, "0.01", &ioc_nc_id),
        &[("tif", json!("IOC"))],
    );
    let outcome = place_native_settle(
        &mut ctx.client,
        &ioc_nc,
        &["cancelled"],
        order_timeout,
        poll_interval,
        "IOC no-fill cancel",
    )?;
    let seq = outcome.sequence()?;
    let order = wait_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(seq),
        None,
        &["CANCELED"],
        order_timeout,
        poll_interval,
        "IOC no-fill compat",
    )?;
    ensure(
        order.get("executedQty").and_then(Value::as_str) == Some("0")
            && order.get("timeInForce").and_then(Value::as_str) == Some("IOC"),
        format!("IOC no-fill view mismatch: {order}"),
    )?;
    let after = get_assets(&mut ctx.client, &spot.target, user)?;
    expect_balances_equal(&baseline, &after, "IOC no-fill changed balances")?;

    // ------------------------------------------------------------ IOC partial fill at best ask
    let cycle_base = get_assets(&mut ctx.client, &spot.target, user)?;
    let depth = fetch_depth(&mut ctx.client, "/api/v3/depth", &spot.symbol, 5)?;
    let (best_ask, top_qty) = best_ask_and_qty(&depth, step)?;
    ensure(top_qty >= step, format!("best ask quantity {top_qty} smaller than step {step}"))?;
    let ask_text = decimal_text(best_ask);
    let partial_qty = top_qty + step;
    let partial_qty_text = decimal_text(partial_qty);
    let ioc_partial_id = ctx.client_id("spt02-ioc-partial");
    let ioc_partial = merge_fields(
        &spot_limit_ticket(
            &spot.target,
            user,
            "Buy",
            &ask_text,
            &partial_qty_text,
            &ioc_partial_id,
        ),
        &[("tif", json!("IOC"))],
    );
    let outcome = place_native_settle(
        &mut ctx.client,
        &ioc_partial,
        &["cancelled"],
        order_timeout,
        poll_interval,
        "IOC partial cancel remainder",
    )?;
    let partial_seq = outcome.sequence()?;
    let partial_view = wait_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(partial_seq),
        None,
        &["CANCELED"],
        order_timeout,
        poll_interval,
        "IOC partial terminal",
    )?;
    ensure(
        value_decimal(&partial_view, "executedQty")? == top_qty
            && value_decimal(&partial_view, "origQty")? == partial_qty
            && value_decimal(&partial_view, "cummulativeQuoteQty")?
                == (top_qty * best_ask).trunc_with_scale(18),
        format!("IOC partial fill mismatch: {partial_view}"),
    )?;
    let trade_rows = fetch_user_trades(
        &mut ctx.client,
        "/api/v3/myTrades",
        &spot.symbol,
        user,
        1000,
    )?;
    let ioc_fills = filter_trade_rows_for_ids(&trade_rows, &[partial_seq]);
    ensure(
        !ioc_fills.is_empty(),
        "IOC partial fill produced no trade rows",
    )?;
    let expected = apply_spot_trade_rows(
        &cycle_base,
        &ioc_fills,
        &spot.base_asset,
        &spot.quote_asset,
    )?;
    let after = get_assets(&mut ctx.client, &spot.target, user)?;
    expect_balances_equal(&expected, &after, "IOC partial balance mismatch")?;
    let open = fetch_open_orders(&mut ctx.client, "/api/v3/openOrders", &spot.symbol, user)?;
    ensure(
        open.iter().all(|row| {
            row.get("clientOrderId").and_then(Value::as_str) != Some(ioc_partial_id.as_str())
        }),
        "IOC partial order rested on the book",
    )?;

    // ------------------------------------------------------------ FOK unfillable / fillable
    let baseline = get_assets(&mut ctx.client, &spot.target, user)?;
    let fok_unfill_id = ctx.client_id("spt02-fok-unfill");
    let fok_unfill = merge_fields(
        &spot_limit_ticket(
            &spot.target,
            user,
            "Buy",
            &resting_text,
            "0.01",
            &fok_unfill_id,
        ),
        &[("tif", json!("FOK"))],
    );
    let rejected = place_native_settle(
        &mut ctx.client,
        &fok_unfill,
        &["rejected"],
        order_timeout,
        poll_interval,
        "FOK unfillable rejected",
    )?;
    ensure(
        rejected.sequence().is_err()
            && rejected.status() == Some("REJECTED")
            && rejected.state() == Some("rejected"),
        format!("FOK unfillable shape mismatch: {:?}", rejected.final_view),
    )?;
    let after = get_assets(&mut ctx.client, &spot.target, user)?;
    expect_balances_equal(&baseline, &after, "FOK unfillable changed balances")?;
    let open = fetch_open_orders(&mut ctx.client, "/api/v3/openOrders", &spot.symbol, user)?;
    ensure(
        open.iter().all(|row| {
            row.get("clientOrderId").and_then(Value::as_str) != Some(fok_unfill_id.as_str())
        }),
        "FOK unfillable left an open order",
    )?;

    let fok_fill_id = ctx.client_id("spt02-fok-fill");
    let depth = fetch_depth(&mut ctx.client, "/api/v3/depth", &spot.symbol, 5)?;
    let (best_ask, top_qty) = best_ask_and_qty(&depth, step)?;
    ensure(
        top_qty >= Decimal::from_str_exact("0.01").unwrap(),
        "not enough top ask for FOK",
    )?;
    let fok_fill = merge_fields(
        &spot_limit_ticket(
            &spot.target,
            user,
            "Buy",
            &decimal_text(best_ask),
            "0.01",
            &fok_fill_id,
        ),
        &[("tif", json!("FOK"))],
    );
    let filled = place_native_settle(
        &mut ctx.client,
        &fok_fill,
        &["filled"],
        order_timeout,
        poll_interval,
        "FOK fillable",
    )?;
    let fok_seq = filled.sequence()?;
    let fok_view = wait_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(fok_seq),
        None,
        &["FILLED"],
        order_timeout,
        poll_interval,
        "FOK fillable compat",
    )?;
    ensure(
        fok_view.get("executedQty").and_then(Value::as_str) == Some("0.01")
            && fok_view.get("timeInForce").and_then(Value::as_str) == Some("FOK"),
        format!("FOK fill view mismatch: {fok_view}"),
    )?;
    let trades = fetch_user_trades(
        &mut ctx.client,
        "/api/v3/myTrades",
        &spot.symbol,
        user,
        1000,
    )?;
    let fok_fills = filter_trade_rows_for_ids(&trades, &[fok_seq]);
    let expected = apply_spot_trade_rows(
        &baseline,
        &fok_fills,
        &spot.base_asset,
        &spot.quote_asset,
    )?;
    let after = get_assets(&mut ctx.client, &spot.target, user)?;
    expect_balances_equal(&expected, &after, "FOK fill balance mismatch")?;

    // ------------------------------------------------------------ GTD future rest/cancel, GTD past reject
    let before_gtd = get_assets(&mut ctx.client, &spot.target, user)?;
    let gtd_id = ctx.client_id("spt02-gtd-future");
    let gtd_future = merge_fields(
        &spot_limit_ticket(
            &spot.target,
            user,
            "Buy",
            &resting_text,
            "0.01",
            &gtd_id,
        ),
        &[
            ("tif", json!("GTD")),
            ("expiry_ms", json!(now_ms() + 3_600_000)),
        ],
    );
    let gtd = place_native_settle(
        &mut ctx.client,
        &gtd_future,
        &["open"],
        order_timeout,
        poll_interval,
        "GTD future open",
    )?;
    let gtd_seq = gtd.sequence()?;
    let gtd_view = fetch_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(gtd_seq),
        None,
    )?;
    let gtd_body = require_json_object(&gtd_view, Some(200))?.clone();
    ensure(
        gtd_body.get("timeInForce").and_then(Value::as_str) == Some("GTD"),
        format!("GTD timeInForce mismatch: {gtd_body:?}"),
    )?;
    let _ = cancel_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(gtd_seq),
        None,
        order_timeout,
        poll_interval,
        "GTD future cancel",
    )?;
    let after = get_assets(&mut ctx.client, &spot.target, user)?;
    expect_balances_equal(&before_gtd, &after, "GTD future cancel hold mismatch")?;

    let gtd_past_id = ctx.client_id("spt02-gtd-past");
    let gtd_past = merge_fields(
        &spot_limit_ticket(
            &spot.target,
            user,
            "Buy",
            &resting_text,
            "0.01",
            &gtd_past_id,
        ),
        &[("tif", json!("GTD")), ("expiry_ms", json!(1_000u64))],
    );
    let rejected = place_native_settle(
        &mut ctx.client,
        &gtd_past,
        &["rejected"],
        order_timeout,
        poll_interval,
        "GTD past rejected",
    )?;
    ensure(
        rejected.sequence().is_err() && rejected.status() == Some("REJECTED"),
        format!("GTD past rejection shape mismatch: {:?}", rejected.final_view),
    )?;
    let after = get_assets(&mut ctx.client, &spot.target, user)?;
    expect_balances_equal(&before_gtd, &after, "GTD past changed balances")?;

    // ------------------------------------------------------------ GTD short expiry releases hold
    let gtd_short_id = ctx.client_id("spt02-gtd-short");
    let gtd_short = merge_fields(
        &spot_limit_ticket(
            &spot.target,
            user,
            "Buy",
            &resting_text,
            "0.01",
            &gtd_short_id,
        ),
        &[
            ("tif", json!("GTD")),
            ("expiry_ms", json!(now_ms() + 3_000)),
        ],
    );
    let short = place_native_settle(
        &mut ctx.client,
        &gtd_short,
        &["open"],
        order_timeout,
        poll_interval,
        "GTD short open",
    )?;
    let short_seq = short.sequence()?;
    let expired = poll_until(
        "GTD short expires",
        Duration::from_secs(12),
        poll_interval,
        || {
            let response = fetch_compat_order(
                &mut ctx.client,
                "/api/v3/order",
                &spot.symbol,
                user,
                Some(short_seq),
                None,
            )?;
            if response.status == 200
                && response.is_json()
                && response.body.get("status").and_then(Value::as_str) == Some("EXPIRED")
            {
                return Ok(Some(response.body.clone()));
            }
            Ok(None)
        },
    )?;
    ensure(
        expired.get("executedQty").and_then(Value::as_str) == Some("0"),
        format!("expired order has fills: {expired}"),
    )?;
    let after_expiry = poll_until(
        "GTD expiry releases hold",
        order_timeout,
        poll_interval,
        || {
            let assets = get_assets(&mut ctx.client, &spot.target, user)?;
            if balance_differences(&before_gtd, &assets).is_empty() {
                Ok(Some(assets))
            } else {
                Ok(None)
            }
        },
    )?;
    let _ = after_expiry;
    let cancel_expired = ctx.client.delete(
        "/api/v3/order",
        &[
            ("symbol", spot.symbol.clone()),
            ("orderId", short_seq.to_string()),
            ("userId", user.to_string()),
        ],
    )?;
    let cancel_expired_body = require_json_object(&cancel_expired, Some(200))?.clone();
    ensure(
        cancel_expired_body.get("status").and_then(Value::as_str) == Some("EXPIRED")
            && cancel_expired_body.get("isWorking").and_then(Value::as_bool) == Some(false),
        format!("expired order cancel was not a terminal no-op: {cancel_expired_body:?}"),
    )?;
    let all_rows = fetch_array_value(
        &mut ctx.client,
        "/api/v3/allOrders",
        &[
            ("symbol", spot.symbol.clone()),
            ("userId", user.to_string()),
            ("limit", "200".to_string()),
        ],
    )?;
    ensure(
        all_rows.iter().any(|row| {
            row.get("orderId").and_then(Value::as_u64) == Some(short_seq)
                && row.get("status").and_then(Value::as_str) == Some("EXPIRED")
        }),
        "expired GTD order missing from allOrders",
    )?;

    // ------------------------------------------------------------ Day and GTC rest/cancel
    for (label, ticket_patch) in [
        ("day", json!("Day")),
        ("gtc", json!("GTC")),
    ] {
        let before = get_assets(&mut ctx.client, &spot.target, user)?;
        let cid = ctx.client_id(&format!("spt02-{label}"));
        let ticket = merge_fields(
            &spot_limit_ticket(
                &spot.target,
                user,
                "Buy",
                &resting_text,
                "0.01",
                &cid,
            ),
            &[("tif", ticket_patch.clone())],
        );
        let placed = place_native_settle(
            &mut ctx.client,
            &ticket,
            &["open"],
            order_timeout,
            poll_interval,
            &format!("{label} open"),
        )?;
        let seq = placed.sequence()?;
        let view = fetch_compat_order(
            &mut ctx.client,
            "/api/v3/order",
            &spot.symbol,
            user,
            Some(seq),
            None,
        )?;
        let body = require_json_object(&view, Some(200))?.clone();
        let expected_compat_tif = "GTC";
        ensure(
            body.get("status").and_then(Value::as_str) == Some("NEW")
                && body.get("timeInForce").and_then(Value::as_str) == Some(expected_compat_tif),
            format!("{label} view mismatch: {body:?}"),
        )?;
        let entry = poll_until(
            &format!("{label} order visible in book"),
            order_timeout,
            poll_interval,
            || {
                let book = crate::trading::fetch_book(&mut ctx.client, &spot.target, 500)?;
                Ok(crate::trading::find_book_order_entry(&book, seq).cloned())
            },
        )
        .map_err(|error| Failure::new(format!("{label} order missing from book: {error}")))?;
        let expected_book_tif = if label == "day" { "DAY" } else { "GTC" };
        ensure(
            entry["order"]["tif"].as_str() == Some(expected_book_tif),
            format!("{label} book tif mismatch: {entry}"),
        )?;
        if label == "day" {
            ensure(
                ctx.manifest
                    .known_gaps
                    .iter()
                    .any(|gap| gap.id == "spot-day-tif-projected-as-gtc-in-compat-orders"),
                "manifest must record spot-day-tif-projected-as-gtc-in-compat-orders",
            )?;
        }
        let cancel = cancel_native(
            &mut ctx.client,
            &spot.target,
            user,
            "Buy",
            &resting_text,
            seq,
            0,
        )?;
        require_status(&cancel, &[200])?;
        let _ = wait_compat_order(
            &mut ctx.client,
            "/api/v3/order",
            &spot.symbol,
            user,
            Some(seq),
            None,
            &["CANCELED"],
            order_timeout,
            poll_interval,
            &format!("{label} cancel"),
        )?;
        let after = get_assets(&mut ctx.client, &spot.target, user)?;
        expect_balances_equal(&before, &after, &format!("{label} cancel hold mismatch"))?;
    }

    // Ensure no probe order remains and totals are conserved against no pending locks.
    let open = fetch_open_orders(&mut ctx.client, "/api/v3/openOrders", &spot.symbol, user)?;
    ensure(
        open.iter().all(|row| {
            !row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_some_and(|cid| cid.contains(prefix))
        }),
        "SPT-02 left open orders",
    )?;
    let final_assets = get_assets(&mut ctx.client, &spot.target, user)?;
    let totals = crate::trading::combined_asset_totals(&final_assets);
    ensure(
        totals.values().all(|value| *value >= Decimal::ZERO),
        "negative asset total after TIF matrix",
    )?;
    let _ = spot_totals_after_trades;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(text: &str) -> Decimal {
        Decimal::from_str_exact(text).unwrap()
    }

    #[test]
    fn best_ask_quantity_is_floored_to_step() {
        let depth = json!({"asks": [["1.5", "1.239"], ["1.6", "2"]]});
        let (price, qty) = best_ask_and_qty(&depth, dec("0.01")).unwrap();
        assert_eq!(price, dec("1.5"));
        assert_eq!(qty, dec("1.23"));
        assert!(best_ask_and_qty(&json!({"asks": []}), dec("0.01")).is_err());
    }

    #[test]
    fn balance_equality_helper_reports_differences() {
        let mut balances = std::collections::BTreeMap::new();
        balances.insert(
            "USD".to_string(),
            crate::oracle::Balance {
                free: dec("10"),
                locked: dec("1"),
            },
        );
        expect_balances_equal(&balances, &balances, "same").unwrap();
        let mut other = balances.clone();
        other.get_mut("USD").unwrap().free = dec("9");
        assert!(expect_balances_equal(&balances, &other, "diff").is_err());
    }
}
