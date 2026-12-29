// API-DLV-07: Delivery spot bridge, amendment/cancellation and read agreement.

use std::time::Duration;

use rust_decimal::Decimal;
use serde_json::Value;

use crate::assertions::{
    Failure, TestResult, ensure, expect_legacy_error, poll_until, require_json_object,
};
use crate::delivery::{
    account_balances, cleanup_delivery, conditionals, deposit_collateral, interior_price,
    next_interior_tick, orders, positions, shared_account_body, shared_account_state, ticket,
    wait_best_bid_ask, wait_order_status, withdraw_all_collateral,
};
use crate::flows::{
    amend_native, cancel_native, get_assets, transfer_request, value_decimal, value_str,
    wait_transfer_complete,
};
use crate::oracle::{
    adjust_free, balance_differences, decimal_text, delivery_fee_base, delivery_initial_margin,
    parse_decimal_str,
};
use crate::stack::TestContext;
use crate::trading::{
    PerpAccountState, fetch_open_orders, parse_perp_account, place_native_settle,
};

pub const CASE_ID: &str = "API-DLV-07";
pub const CASE_NAME: &str = "Spot-delivery bridge and cancellation";
pub const SUITE: &str = "delivery";
pub const DESCRIPTION: &str =
    "Spot<->delivery deposit/withdraw with duplicate client_transfer_id idempotency, insufficient withdrawal failure with no balance mutation, exact native amend hold delta, failed amend term restoration, cancel and terminal amend rejection, shared/delivery account-position-order read agreement, and final withdraw reconciliation.";

fn wait_transfer_state(
    ctx: &mut TestContext,
    user: u64,
    transfer_id: &str,
    wanted: &str,
    timeout: Duration,
    interval: Duration,
) -> TestResult<Value> {
    poll_until(
        &format!("delivery transfer {transfer_id} -> {wanted}"),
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
            let state = row.get("state").and_then(Value::as_str).unwrap_or("");
            if state == wanted {
                Ok(Some(row.clone()))
            } else if state == "failed" && wanted != "failed" {
                Err(Failure::new(format!(
                    "delivery transfer {transfer_id} failed: {row}"
                )))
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
    let user = ctx.user("perp_maker")?;
    let delivery = ctx.profile.symbols.delivery.clone();
    let spot = ctx.profile.symbols.spot.clone();
    let target = delivery.target.as_str();
    let symbol = delivery.symbol.as_str();
    let tick = parse_decimal_str(&delivery.price_tick, "delivery tick")?;
    let multiplier = parse_decimal_str(&delivery.multiplier, "delivery multiplier")?;
    let taker_rate = parse_decimal_str(&delivery.taker_fee_rate, "taker rate")?;
    let leverage = 5u32;
    let prefix = "-dlv07-";

    cleanup_delivery(
        ctx,
        target,
        symbol,
        user,
        prefix,
        order_timeout,
        poll_interval,
    )?;
    let _ = withdraw_all_collateral(
        ctx,
        user,
        &delivery.symbol,
        target,
        order_timeout,
        poll_interval,
    )?;
    ensure(
        ctx.manifest
            .known_gaps
            .iter()
            .any(|gap| gap.id == "delivery-bridge-down-fixture-required"),
        "manifest missing delivery bridge-down fixture gap",
    )?;

    let spot_before = get_assets(&mut ctx.client, &spot.target, user)?;
    let deposit_amount = Decimal::from_str_exact("0.01").unwrap();
    let deposit_id = ctx.client_id("dlv07-deposit");
    let deposit = transfer_request(
        &mut ctx.client,
        user,
        &delivery.symbol,
        "deposit",
        "0.01",
        &deposit_id,
        true,
    )?;
    let deposit_body = require_json_object(&deposit, Some(202))?.clone();
    let transfer_id = value_str(&Value::Object(deposit_body.clone()), "transfer_id")?.to_string();
    let retry = transfer_request(
        &mut ctx.client,
        user,
        &delivery.symbol,
        "deposit",
        "0.01",
        &deposit_id,
        true,
    )?;
    let retry_body = require_json_object(&retry, Some(202))?.clone();
    ensure(
        retry_body.get("transfer_id").and_then(Value::as_str) == Some(transfer_id.as_str()),
        format!("delivery deposit duplicate changed transfer_id: {retry_body:?}"),
    )?;
    let complete = wait_transfer_complete(
        &mut ctx.client,
        user,
        &transfer_id,
        None,
        transfer_timeout,
        poll_interval,
    )?;
    ensure(
        complete.get("account").and_then(Value::as_str) == Some("delivery")
            && complete.get("from").and_then(Value::as_str) == Some("spot")
            && complete.get("to").and_then(Value::as_str) == Some("delivery")
            && value_decimal(&complete, "amount")? == deposit_amount
            && complete.get("state").and_then(Value::as_str) == Some("complete"),
        format!("delivery deposit history mismatch: {complete}"),
    )?;
    let spot_after_deposit = get_assets(&mut ctx.client, &spot.target, user)?;
    let expected_spot =
        adjust_free(&spot_before, &delivery.base_asset, -deposit_amount);
    let diffs = balance_differences(&expected_spot, &spot_after_deposit);
    ensure(
        diffs.is_empty(),
        format!("delivery deposit spot balance mismatch (duplicate must not double debit): {diffs:?}"),
    )?;
    let baseline = shared_account_state(&mut ctx.client, target, user)?;
    ensure(
        baseline.available == deposit_amount
            && baseline.held.is_zero()
            && baseline.size.is_zero(),
        format!("delivery deposit account mismatch: {baseline:?}"),
    )?;
    let history_rows = ctx
        .client
        .get(
            "/api/v1/wallet/transfers",
            &[("user_id", user.to_string()), ("limit", "256".into())],
        )?;
    let history = crate::assertions::require_json_array(&history_rows, Some(200))?;
    ensure(
        history
            .iter()
            .filter(|row| row.get("transfer_id").and_then(Value::as_str) == Some(transfer_id.as_str()))
            .count()
            == 1,
        "duplicate delivery deposit created duplicate history rows",
    )?;

    // Insufficient withdrawal is durably accepted then fails without mutation.
    let before_failed_spot = get_assets(&mut ctx.client, &spot.target, user)?;
    let before_failed_delivery = account_balances(&mut ctx.client, symbol, user)?;
    let fail_id = ctx.client_id("dlv07-insufficient");
    let failing = transfer_request(
        &mut ctx.client,
        user,
        &delivery.symbol,
        "withdraw",
        "999",
        &fail_id,
        true,
    )?;
    let failing_body = require_json_object(&failing, Some(202))?.clone();
    let failing_tid = value_str(&Value::Object(failing_body), "transfer_id")?.to_string();
    let failed = wait_transfer_state(
        ctx,
        user,
        &failing_tid,
        "failed",
        transfer_timeout,
        poll_interval,
    )?;
    let reason = failed.get("reason").and_then(Value::as_str).unwrap_or("");
    ensure(
        reason.to_ascii_lowercase().contains("insufficient"),
        format!("delivery insufficient withdrawal reason mismatch: {failed}"),
    )?;
    let after_failed_spot = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&before_failed_spot, &after_failed_spot);
    ensure(
        diffs.is_empty(),
        format!("failed delivery withdrawal mutated spot: {diffs:?}"),
    )?;
    let after_failed_delivery = account_balances(&mut ctx.client, symbol, user)?;
    ensure(
        after_failed_delivery == before_failed_delivery,
        "failed delivery withdrawal mutated collateral",
    )?;

    // Native resting order, account read agreement, amend and terminal cancel.
    let (bid, ask) = wait_best_bid_ask(
        &mut ctx.client,
        target,
        5,
        order_timeout,
        poll_interval,
        "dlv07 two-sided book",
    )?;
    let p1 = interior_price(bid, ask, tick)?;
    let p2 = next_interior_tick(p1, bid, ask, tick)?;
    let cid = ctx.client_id("dlv07-order");
    let order_ticket = ticket(
        target,
        user,
        "Buy",
        "Limit",
        "GTC",
        Some(&decimal_text(p1)),
        "1",
        leverage,
        false,
        &cid,
    );
    let placed = place_native_settle(
        &mut ctx.client,
        &order_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "dlv07 resting order",
    )?;
    let _first_seq = placed.sequence()?;
    let hold = delivery_initial_margin(Decimal::ONE, multiplier, p1, leverage)?
        + delivery_fee_base(Decimal::ONE, multiplier, p1, taker_rate)?;
    let expected_rest = PerpAccountState {
        available: baseline.available - hold,
        held: baseline.held + hold,
        ..baseline
    };
    let rest_state = poll_until(
        "dlv07 rest hold",
        order_timeout,
        poll_interval,
        || {
            let state = shared_account_state(&mut ctx.client, target, user)?;
            if state == expected_rest {
                Ok(Some(state))
            } else {
                Ok(None)
            }
        },
    )?;
    poll_until(
        "dlv07 delivery/shared account read agreement",
        order_timeout,
        poll_interval,
        || {
            let balances = account_balances(&mut ctx.client, symbol, user)?;
            let btc = balances
                .get("BTC")
                .ok_or_else(|| Failure::new("delivery account missing BTC"))?;
            if btc.free == rest_state.available && btc.locked == rest_state.held {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        },
    )
    .map_err(|error| {
        Failure::new(format!(
            "delivery/shared account read disagreement: expected free={} locked={}; {error}",
            rest_state.available, rest_state.held
        ))
    })?;
    let history_row = orders(&mut ctx.client, symbol, user, 100)?
        .into_iter()
        .find(|row| row.get("clientOrderId").and_then(Value::as_str) == Some(cid.as_str()))
        .ok_or_else(|| Failure::new("delivery order missing from /delivery/v1/orders"))?;
    ensure(
        history_row.get("status").and_then(Value::as_str) == Some("NEW")
            && history_row.get("side").and_then(Value::as_str) == Some("buy")
            && value_decimal(&history_row, "price")? == p1
            && value_decimal(&history_row, "volume")? == Decimal::ONE
            && value_decimal(&history_row, "filledVolume")?.is_zero(),
        format!("delivery history row mismatch: {history_row}"),
    )?;
    let open_orders = fetch_open_orders(&mut ctx.client, "/fapi/v1/openOrders", symbol, user)?;
    let open_row = open_orders
        .iter()
        .find(|row| row.get("clientOrderId").and_then(Value::as_str) == Some(cid.as_str()))
        .ok_or_else(|| Failure::new("delivery order missing from openOrders"))?;
    ensure(
        open_row.get("side").and_then(Value::as_str) == Some("BUY")
            && value_decimal(open_row, "price")? == p1
            && value_decimal(open_row, "origQty")? == Decimal::ONE
            && open_row.get("status").and_then(Value::as_str) == Some("NEW"),
        format!("delivery openOrders row mismatch: {open_row}"),
    )?;
    let flat_positions = positions(&mut ctx.client, symbol, user)?;
    ensure(
        flat_positions.iter().all(|row| {
            row.get("position")
                .and_then(|position| position.get("size"))
                .and_then(Value::as_str)
                .is_some_and(|size| {
                    parse_decimal_str(size, "position.size")
                        .is_ok_and(|value| value.is_zero())
                })
        }) && conditionals(&mut ctx.client, target, user)?.iter().all(|row| {
            row.get("state").and_then(Value::as_str) != Some("pending")
        }),
        "delivery order unexpectedly created positions/conditionals",
    )?;

    // Amend to p2 and volume 2.
    let amend = amend_native(
        &mut ctx.client,
        target,
        user,
        "Buy",
        &decimal_text(p1),
        _first_seq,
        Some(&decimal_text(p2)),
        Some("2"),
        2_000,
    )?;
    let amend_body = require_json_object(&amend, Some(200))?.clone();
    ensure(
        amend_body.get("error").is_none_or(Value::is_null),
        format!("delivery amend failed: {amend_body:?}"),
    )?;
    let amended_row = poll_until(
        "dlv07 amended order terms",
        order_timeout,
        poll_interval,
        || {
            let rows = fetch_open_orders(&mut ctx.client, "/fapi/v1/openOrders", symbol, user)?;
            Ok(rows.into_iter().find(|row| {
                row.get("clientOrderId").and_then(Value::as_str) == Some(cid.as_str())
                    && value_decimal(row, "price").ok() == Some(p2)
                    && value_decimal(row, "origQty").ok() == Some(Decimal::from(2))
            }))
        },
    )?;
    let amended_seq = amended_row
        .get("orderId")
        .and_then(Value::as_u64)
        .ok_or_else(|| Failure::new("amended delivery order missing orderId"))?;
    let new_hold = delivery_initial_margin(Decimal::from(2), multiplier, p2, leverage)?
        + delivery_fee_base(Decimal::from(2), multiplier, p2, taker_rate)?;
    let expected_amended = PerpAccountState {
        available: baseline.available - new_hold,
        held: baseline.held + new_hold,
        ..baseline
    };
    poll_until(
        "dlv07 amended hold",
        order_timeout,
        poll_interval,
        || {
            let state = shared_account_state(&mut ctx.client, target, user)?;
            if state == expected_amended {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        },
    )?;
    let amended_history = orders(&mut ctx.client, symbol, user, 100)?
        .into_iter()
        .find(|row| row.get("clientOrderId").and_then(Value::as_str) == Some(cid.as_str()))
        .ok_or_else(|| Failure::new("amended delivery order missing history row"))?;
    ensure(
        amended_history.get("status").and_then(Value::as_str) == Some("NEW")
            && value_decimal(&amended_history, "price")? == p2
            && value_decimal(&amended_history, "volume")? == Decimal::from(2),
        format!("delivery amended history mismatch: {amended_history}"),
    )?;

    // Failed amend restores/keeps terms and account unchanged.
    let bad_amend = amend_native(
        &mut ctx.client,
        target,
        user,
        "Buy",
        &decimal_text(p2),
        amended_seq,
        Some("1.23456"),
        None,
        2_000,
    )?;
    expect_legacy_error(&bad_amend, 400, -1100, "bad_request", Some("price tick"))?;
    ensure(
        shared_account_state(&mut ctx.client, target, user)? == expected_amended,
        "failed delivery amend mutated account",
    )?;
    let after_bad = fetch_open_orders(&mut ctx.client, "/fapi/v1/openOrders", symbol, user)?;
    let after_bad_row = after_bad
        .iter()
        .find(|row| row.get("clientOrderId").and_then(Value::as_str) == Some(cid.as_str()))
        .ok_or_else(|| Failure::new("order disappeared after failed amend"))?;
    ensure(
        value_decimal(after_bad_row, "price")? == p2
            && value_decimal(after_bad_row, "origQty")? == Decimal::from(2),
        format!("failed delivery amend changed terms: {after_bad_row}"),
    )?;

    // Cancel and terminal amend rejection.
    let cancel = cancel_native(
        &mut ctx.client,
        target,
        user,
        "Buy",
        &decimal_text(p2),
        amended_seq,
        2_000,
    )?;
    let cancel_body = require_json_object(&cancel, None)?;
    ensure(
        cancel_body.get("state").and_then(Value::as_str) == Some("cancelled")
            && cancel_body.get("status").and_then(Value::as_str) == Some("CANCELED"),
        format!("delivery cancel mismatch: {cancel_body:?}"),
    )?;
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        user,
        &cid,
        &["CANCELED"],
        order_timeout,
        poll_interval,
        "dlv07 canceled history",
    )?;
    let after_cancel = poll_until(
        "dlv07 cancel releases hold",
        order_timeout,
        poll_interval,
        || {
            let state = shared_account_state(&mut ctx.client, target, user)?;
            if state == baseline {
                Ok(Some(state))
            } else {
                Ok(None)
            }
        },
    )?;
    ensure(
        after_cancel == baseline,
        format!("delivery cancel account mismatch: {after_cancel:?}"),
    )?;
    ensure(
        fetch_open_orders(&mut ctx.client, "/fapi/v1/openOrders", symbol, user)?.is_empty(),
        "delivery canceled order remained in openOrders",
    )?;
    // Pinned gap: terminal native amend by engine sequence returns 404
    // order_not_found for delivery (sequence lookup no longer resolves a
    // canceled order) instead of 409 order_terminal like spot/perp.
    ensure(
        ctx.manifest
            .known_gaps
            .iter()
            .any(|gap| gap.id == "delivery-terminal-amend-returns-not-found"),
        "manifest missing delivery terminal amend gap",
    )?;
    let terminal_amend = amend_native(
        &mut ctx.client,
        target,
        user,
        "Buy",
        &decimal_text(p2),
        amended_seq,
        Some(&decimal_text(p1)),
        None,
        2_000,
    )?;
    expect_legacy_error(&terminal_amend, 404, -2011, "order_not_found", None)?;

    // Read agreement on positions after flat history.
    let flat_body = shared_account_body(&mut ctx.client, target, user)?;
    let flat_state = parse_perp_account(&flat_body)?;
    ensure(
        flat_state.size.is_zero() && flat_state.held.is_zero(),
        "delivery shared account not flat after cancel",
    )?;
    let pos_response = ctx.client.get(
        "/delivery/v1/positions",
        &[("symbol", symbol.to_string()), ("user_id", user.to_string())],
    )?;
    let _ = crate::assertions::require_json_array(&pos_response, Some(200))?;

    // Withdraw all remaining collateral; spot returns to its exact pre-test value.
    let withdrawn = withdraw_all_collateral(
        ctx,
        user,
        &delivery.symbol,
        target,
        order_timeout,
        poll_interval,
    )?;
    ensure(
        withdrawn == baseline.available,
        format!("delivery final withdraw mismatch: {withdrawn} vs {}", baseline.available),
    )?;
    let spot_after = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&spot_before, &spot_after);
    ensure(
        diffs.is_empty(),
        format!("delivery round-trip spot mismatch: {diffs:?}"),
    )?;
    let _ = deposit_collateral;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_and_balance_helpers_shape() {
        let t = ticket(
            "btcusd-270326",
            7,
            "Buy",
            "Limit",
            "GTC",
            Some("48000.1"),
            "1",
            5,
            false,
            "cid",
        );
        assert_eq!(t["price"], "48000.1");
        let merged = crate::trading::merge_fields(&t, &[("volume", serde_json::json!("2"))]);
        assert_eq!(merged["volume"], "2");
        let balances = std::collections::BTreeMap::new();
        let adjusted = adjust_free(&balances, "BTC", Decimal::from(1));
        assert_eq!(adjusted.get("BTC").unwrap().free, Decimal::from(1));
    }
}
