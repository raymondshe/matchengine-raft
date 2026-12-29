// API-SPT-10: Spot wallet/escrow transfers to perp, options and delivery.

use rust_decimal::Decimal;
use serde_json::Value;

use crate::assertions::{
    Failure, TestResult, ensure, poll_until, require_json_array, require_json_object,
};
use crate::flows::{
    find_transfer_row, get_assets, transfer_request, value_str, wait_transfer_complete,
    wait_transfer_history,
};
use crate::oracle::{
    adjust_free, balance_differences, balances_from_assets_body, parse_decimal_value,
};
use crate::stack::TestContext;

pub const CASE_ID: &str = "API-SPT-10";
pub const CASE_NAME: &str = "Wallet and escrow transfers";
pub const SUITE: &str = "spot";
pub const DESCRIPTION: &str =
    "Spot->perp/options/delivery deposit and withdrawal with exact balances, duplicate client IDs, failed insufficient withdrawal, and transfer/income history reconciliation.";

fn perp_available(body: &Value) -> TestResult<Decimal> {
    let value = body
        .get("account")
        .and_then(|account| account.get("available"))
        .ok_or_else(|| Failure::new(format!("perp account missing available: {body}")))?;
    parse_decimal_value(value, "perp.available")
}

fn options_available(body: &Value) -> TestResult<Decimal> {
    let value = body
        .get("account")
        .and_then(|account| account.get("available"))
        .ok_or_else(|| Failure::new(format!("options account missing available: {body}")))?;
    parse_decimal_value(value, "options.available")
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
        &format!("transfer {transfer_id} state {wanted}"),
        timeout,
        interval,
        || {
            let response = ctx.client.get(
                "/api/v1/wallet/transfers",
                &[
                    ("user_id", user.to_string()),
                    ("limit", "256".to_string()),
                ],
            )?;
            if response.status != 200 || !response.is_json() {
                return Ok(None);
            }
            let Some(rows) = response.body.as_array() else {
                return Ok(None);
            };
            let Some(row) = find_transfer_row(rows, transfer_id) else {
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

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let poll_interval = ctx.timing().poll_interval();
    let transfer_timeout = ctx.timing().transfer_timeout();
    let user = ctx.user("spot_taker")?;
    let spot = ctx.profile.symbols.spot.clone();
    let perp = ctx.profile.symbols.perp.clone();
    let options = ctx.profile.symbols.options.clone();
    let delivery = ctx.profile.symbols.delivery.clone();

    // ------------------------------------------------------------ perp deposit/withdraw + retry
    let before_spot = get_assets(&mut ctx.client, &spot.target, user)?;
    let account_before_response = ctx.client.get(
        "/api/v1/perp/account",
        &[("target", perp.target.clone()), ("user_id", user.to_string())],
    )?;
    let account_before =
        Value::Object(require_json_object(&account_before_response, Some(200))?.clone());
    let available_before = perp_available(&account_before)?;
    let deposit_id = ctx.client_id("spt10-perp-deposit");
    let deposit = transfer_request(
        &mut ctx.client,
        user,
        &perp.target,
        "deposit",
        "5",
        &deposit_id,
        true,
    )?;
    let deposit_body = Value::Object(require_json_object(&deposit, Some(202))?.clone());
    let transfer_id = value_str(&deposit_body, "transfer_id")?.to_string();
    let retry = transfer_request(
        &mut ctx.client,
        user,
        &perp.target,
        "deposit",
        "5",
        &deposit_id,
        true,
    )?;
    let retry_body = Value::Object(require_json_object(&retry, Some(202))?.clone());
    ensure(
        value_str(&retry_body, "transfer_id")? == transfer_id,
        "deposit retry returned a different transfer_id",
    )?;
    let complete = wait_transfer_complete(
        &mut ctx.client,
        user,
        &transfer_id,
        Some(&perp.target),
        transfer_timeout,
        poll_interval,
    )?;
    ensure(
        complete.get("account").and_then(Value::as_str) == Some("perp")
            && complete.get("from").and_then(Value::as_str) == Some("spot")
            && complete.get("to").and_then(Value::as_str) == Some("perp")
            && parse_decimal_value(&complete["amount"], "amount")? == Decimal::from(5),
        format!("perp deposit history mismatch: {complete}"),
    )?;
    let after_deposit_spot = get_assets(&mut ctx.client, &spot.target, user)?;
    let expected = adjust_free(&before_spot, &perp.margin_asset, Decimal::from(-5));
    let diffs = balance_differences(&expected, &after_deposit_spot);
    ensure(diffs.is_empty(), format!("perp deposit spot mismatch: {diffs:?}"))?;
    let account_after_response = ctx.client.get(
        "/api/v1/perp/account",
        &[("target", perp.target.clone()), ("user_id", user.to_string())],
    )?;
    let account_after =
        Value::Object(require_json_object(&account_after_response, Some(200))?.clone());
    ensure(
        perp_available(&account_after)? == available_before + Decimal::from(5),
        "perp available did not increase by deposit",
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
    let deposit_income = income
        .iter()
        .filter(|row| {
            row.get("transactionId").and_then(Value::as_str) == Some(transfer_id.as_str())
                && row.get("incomeType").and_then(Value::as_str) == Some("TRANSFER")
        })
        .count();
    ensure(deposit_income == 1, "deposit TRANSFER income row missing or duplicated")?;
    let after_deposit = after_deposit_spot;

    let withdraw_id = ctx.client_id("spt10-perp-withdraw");
    let withdraw = transfer_request(
        &mut ctx.client,
        user,
        &perp.target,
        "withdraw",
        "2",
        &withdraw_id,
        true,
    )?;
    let withdraw_body = Value::Object(require_json_object(&withdraw, Some(202))?.clone());
    let withdraw_tid = value_str(&withdraw_body, "transfer_id")?.to_string();
    wait_transfer_complete(
        &mut ctx.client,
        user,
        &withdraw_tid,
        Some(&perp.target),
        transfer_timeout,
        poll_interval,
    )?;
    let after_withdraw = get_assets(&mut ctx.client, &spot.target, user)?;
    let expected = adjust_free(&after_deposit, &perp.margin_asset, Decimal::from(2));
    let diffs = balance_differences(&expected, &after_withdraw);
    ensure(diffs.is_empty(), format!("perp withdraw spot mismatch: {diffs:?}"))?;
    let account_withdraw_response = ctx.client.get(
        "/api/v1/perp/account",
        &[("target", perp.target.clone()), ("user_id", user.to_string())],
    )?;
    let account_withdraw =
        Value::Object(require_json_object(&account_withdraw_response, Some(200))?.clone());
    ensure(
        perp_available(&account_withdraw)? == available_before + Decimal::from(3),
        "perp available mismatch after withdraw",
    )?;

    // Insufficient withdrawal is accepted durably and then fails without balance change.
    let fail_id = ctx.client_id("spt10-perp-insufficient");
    let failing = transfer_request(
        &mut ctx.client,
        user,
        &perp.target,
        "withdraw",
        "999999999",
        &fail_id,
        true,
    )?;
    let failing_body = Value::Object(require_json_object(&failing, Some(202))?.clone());
    let failing_tid = value_str(&failing_body, "transfer_id")?.to_string();
    let failed = wait_transfer_state(
        ctx,
        user,
        &failing_tid,
        "failed",
        transfer_timeout,
        poll_interval,
    )?;
    ensure(
        failed
            .get("reason")
            .and_then(Value::as_str)
            .is_some_and(|reason| reason.contains("insufficient_collateral")),
        format!("failed withdrawal reason mismatch: {failed}"),
    )?;
    let after_failed = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&after_withdraw, &after_failed);
    ensure(
        diffs.is_empty(),
        format!("failed withdrawal changed spot balances: {diffs:?}"),
    )?;
    let account_failed_response = ctx.client.get(
        "/api/v1/perp/account",
        &[("target", perp.target.clone()), ("user_id", user.to_string())],
    )?;
    let account_failed =
        Value::Object(require_json_object(&account_failed_response, Some(200))?.clone());
    ensure(
        perp_available(&account_failed)? == perp_available(&account_withdraw)?,
        "failed withdrawal changed perp available",
    )?;

    // ------------------------------------------------------------ options deposit/withdraw
    let before_options_spot = get_assets(&mut ctx.client, &spot.target, user)?;
    let options_before_response = ctx.client.get(
        "/options/v1/account",
        &[("user_id", user.to_string())],
    )?;
    let options_before =
        Value::Object(require_json_object(&options_before_response, Some(200))?.clone());
    let opt_dep_id = ctx.client_id("spt10-opt-deposit");
    let opt_dep = transfer_request(
        &mut ctx.client,
        user,
        &options.symbol,
        "deposit",
        "1",
        &opt_dep_id,
        true,
    )?;
    let opt_dep_body = Value::Object(require_json_object(&opt_dep, Some(202))?.clone());
    let opt_dep_tid = value_str(&opt_dep_body, "transfer_id")?.to_string();
    let opt_dep_row = wait_transfer_complete(
        &mut ctx.client,
        user,
        &opt_dep_tid,
        Some(&options.symbol),
        transfer_timeout,
        poll_interval,
    )?;
    ensure(
        opt_dep_row.get("account").and_then(Value::as_str) == Some("options")
            && opt_dep_row.get("from").and_then(Value::as_str) == Some("spot")
            && opt_dep_row.get("to").and_then(Value::as_str) == Some("options"),
        format!("options deposit history mismatch: {opt_dep_row}"),
    )?;
    let options_after_response = ctx.client.get(
        "/options/v1/account",
        &[("user_id", user.to_string())],
    )?;
    let options_after =
        Value::Object(require_json_object(&options_after_response, Some(200))?.clone());
    ensure(
        options_available(&options_after)? == options_available(&options_before)? + Decimal::from(1),
        "options available did not increase by deposit",
    )?;
    let after_opt_spot = get_assets(&mut ctx.client, &spot.target, user)?;
    let expected = adjust_free(&before_options_spot, &options.quote_asset, Decimal::from(-1));
    let diffs = balance_differences(&expected, &after_opt_spot);
    ensure(
        diffs.is_empty(),
        format!("options deposit spot mismatch: {diffs:?}"),
    )?;
    let opt_wd_id = ctx.client_id("spt10-opt-withdraw");
    let opt_wd = transfer_request(
        &mut ctx.client,
        user,
        &options.symbol,
        "withdraw",
        "1",
        &opt_wd_id,
        true,
    )?;
    let opt_wd_body = Value::Object(require_json_object(&opt_wd, Some(202))?.clone());
    let opt_wd_tid = value_str(&opt_wd_body, "transfer_id")?.to_string();
    wait_transfer_complete(
        &mut ctx.client,
        user,
        &opt_wd_tid,
        None,
        transfer_timeout,
        poll_interval,
    )?;
    let after_opt_wd_spot = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&before_options_spot, &after_opt_wd_spot);
    ensure(
        diffs.is_empty(),
        format!("options round-trip spot mismatch: {diffs:?}"),
    )?;
    let options_final_response = ctx.client.get(
        "/options/v1/account",
        &[("user_id", user.to_string())],
    )?;
    let options_final =
        Value::Object(require_json_object(&options_final_response, Some(200))?.clone());
    ensure(
        options_available(&options_final)? == options_available(&options_before)?,
        "options round-trip available mismatch",
    )?;

    // ------------------------------------------------------------ delivery deposit/withdraw
    let before_delivery_spot = get_assets(&mut ctx.client, &spot.target, user)?;
    let delivery_before_response = ctx.client.get(
        "/delivery/v1/account",
        &[
            ("user_id", user.to_string()),
            ("symbol", delivery.symbol.clone()),
        ],
    )?;
    let delivery_before_body =
        require_json_object(&delivery_before_response, Some(200))?.clone();
    let delivery_before =
        balances_from_assets_body(&Value::Object(delivery_before_body))?;
    let delivery_before_btc = delivery_before
        .get(&delivery.base_asset)
        .map(|balance| balance.free)
        .unwrap_or(Decimal::ZERO);
    let dlv_dep_id = ctx.client_id("spt10-dlv-deposit");
    let dlv_dep = transfer_request(
        &mut ctx.client,
        user,
        &delivery.symbol,
        "deposit",
        "0.1",
        &dlv_dep_id,
        true,
    )?;
    let dlv_dep_body = Value::Object(require_json_object(&dlv_dep, Some(202))?.clone());
    let dlv_dep_tid = value_str(&dlv_dep_body, "transfer_id")?.to_string();
    let dlv_row = wait_transfer_complete(
        &mut ctx.client,
        user,
        &dlv_dep_tid,
        None,
        transfer_timeout,
        poll_interval,
    )?;
    let reported_target = dlv_row.get("target").and_then(Value::as_str).unwrap_or("");
    if reported_target != delivery.symbol {
        ensure(
            ctx.manifest
                .known_gaps
                .iter()
                .any(|gap| gap.id == "delivery-wallet-transfer-history-target-quirk")
                && (reported_target == delivery.expired_target
                    || reported_target.eq_ignore_ascii_case(&delivery.expired_symbol)),
            format!("unexpected delivery history target quirk: {dlv_row}"),
        )?;
    }
    let delivery_after_body = require_json_object(
        &ctx.client.get(
            "/delivery/v1/account",
            &[
                ("user_id", user.to_string()),
                ("symbol", delivery.symbol.clone()),
            ],
        )?,
        Some(200),
    )?
    .clone();
    let delivery_after = balances_from_assets_body(&Value::Object(delivery_after_body))?;
    let delivery_after_btc = delivery_after
        .get(&delivery.base_asset)
        .map(|balance| balance.free)
        .unwrap_or(Decimal::ZERO);
    ensure(
        delivery_after_btc
            == delivery_before_btc + Decimal::from_str_exact("0.1").unwrap(),
        format!(
            "delivery collateral did not increase: before={delivery_before_btc} after={delivery_after_btc}"
        ),
    )?;
    let after_dlv_spot = get_assets(&mut ctx.client, &spot.target, user)?;
    let expected = adjust_free(
        &before_delivery_spot,
        &delivery.base_asset,
        Decimal::from_str_exact("-0.1").unwrap(),
    );
    let diffs = balance_differences(&expected, &after_dlv_spot);
    ensure(
        diffs.is_empty(),
        format!("delivery deposit spot mismatch: {diffs:?}"),
    )?;
    let dlv_wd_id = ctx.client_id("spt10-dlv-withdraw");
    let dlv_wd = transfer_request(
        &mut ctx.client,
        user,
        &delivery.symbol,
        "withdraw",
        "0.1",
        &dlv_wd_id,
        true,
    )?;
    let dlv_wd_body = Value::Object(require_json_object(&dlv_wd, Some(202))?.clone());
    let dlv_wd_tid = value_str(&dlv_wd_body, "transfer_id")?.to_string();
    wait_transfer_complete(
        &mut ctx.client,
        user,
        &dlv_wd_tid,
        None,
        transfer_timeout,
        poll_interval,
    )?;
    let after_dlv_wd_spot = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&before_delivery_spot, &after_dlv_wd_spot);
    ensure(
        diffs.is_empty(),
        format!("delivery round-trip spot mismatch: {diffs:?}"),
    )?;
    let delivery_final_body = require_json_object(
        &ctx.client.get(
            "/delivery/v1/account",
            &[
                ("user_id", user.to_string()),
                ("symbol", delivery.symbol.clone()),
            ],
        )?,
        Some(200),
    )?
    .clone();
    let delivery_final = balances_from_assets_body(&Value::Object(delivery_final_body))?;
    let delivery_final_btc = delivery_final
        .get(&delivery.base_asset)
        .map(|balance| balance.free)
        .unwrap_or(Decimal::ZERO);
    ensure(
        delivery_final_btc == delivery_before_btc,
        "delivery round-trip collateral mismatch",
    )?;

    // All successful transfer rows are complete and unique.
    let ids = [
        transfer_id.as_str(),
        withdraw_tid.as_str(),
        opt_dep_tid.as_str(),
        opt_wd_tid.as_str(),
        dlv_dep_tid.as_str(),
        dlv_wd_tid.as_str(),
    ];
    let rows = wait_transfer_history(
        &mut ctx.client,
        user,
        &ids,
        transfer_timeout,
        poll_interval,
    )?;
    for id in ids {
        ensure(
            rows.iter()
                .filter(|row| find_transfer_row(std::slice::from_ref(row), id).is_some())
                .count()
                == 1,
            format!("transfer {id} missing or duplicated in history"),
        )?;
    }
    let failed_row = find_transfer_row(&rows, &failing_tid)
        .ok_or_else(|| Failure::new("failed transfer row missing from history"))?;
    ensure(
        failed_row.get("state").and_then(Value::as_str) == Some("failed"),
        "failed transfer row state mismatch",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn account_available_helpers_require_nested_account_block() {
        let body = json!({"account": {"available": "10.5"}, "positions": []});
        assert_eq!(perp_available(&body).unwrap(), Decimal::from_str_exact("10.5").unwrap());
        assert_eq!(options_available(&body).unwrap(), Decimal::from_str_exact("10.5").unwrap());
        assert!(perp_available(&json!({})).is_err());
        assert!(options_available(&json!({"account": {"available": 10}})).is_err());
    }
}
