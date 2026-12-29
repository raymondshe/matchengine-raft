// API-OPT-08: Options batch place/cancel, scoped mass cancel and listen keys.

use serde_json::{Value, json};

use crate::assertions::{
    Failure, TestResult, ensure, expect_legacy_error, expect_shared_error, require_json_object,
    require_status,
};
use crate::fixtures::isolation_user;
use crate::options::{
    account_oracle, best_bid_ask, cancel_order, cleanup_options, deposit_collateral,
    interior_price, orders, place_bound, ticket, wait_account_oracle, wait_order_status,
    withdraw_all_collateral, TicketOptions,
};
use crate::oracle::{decimal_text, parse_decimal_str};
use crate::stack::TestContext;

pub const CASE_ID: &str = "API-OPT-08";
pub const CASE_NAME: &str = "Batch, mass cancel and listen-key REST lifecycle";
pub const SUITE: &str = "options";
pub const DESCRIPTION: &str =
    "Native options batch place with item-local partial failure, mixed-contract request order, duplicate/empty validation, explicit batch cancel with unknown item and request order, scoped mass cancel by symbol and underlying that never touches another contract or user, exact hold release, native listen-key create/keepalive/delete/rotation validation, and unsigned eapi batch/allOpenOrders/listenKey auth rejection.";

fn batch_ticket(
    symbol: &str,
    user: u64,
    side: &str,
    price: &str,
    volume: &str,
    cid: &str,
) -> Value {
    ticket(
        symbol,
        user,
        side,
        price,
        volume,
        cid,
        TicketOptions {
            tif: Some("GTC"),
            wait_ms: Some(2_000),
            ..Default::default()
        },
    )
}

fn batch_result_id(result: &Value) -> TestResult<String> {
    result
        .get("intent_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .ok_or_else(|| Failure::new(format!("batch result missing intent_id: {result}")))
}

fn cancel_report_has(report: &Value, client_id: &str) -> TestResult<bool> {
    let rows = report
        .get("cancelled")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new(format!("cancel report missing cancelled: {report}")))?;
    Ok(rows.iter().any(|row| {
        row.get("clientOrderId").and_then(Value::as_str) == Some(client_id)
            && row.get("code").and_then(Value::as_i64) == Some(0)
            && row.get("msg").and_then(Value::as_str) == Some("cancel accepted")
    }))
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let profile = ctx.profile.symbols.options.clone();
    let symbol = profile.symbol.as_str();
    let put_symbol = profile.put_symbol.as_str();
    let contract_id = profile.contract_id;
    let tick = parse_decimal_str(&profile.price_tick, "options tick")?;
    let user = ctx.user("options")?;
    let other = isolation_user(ctx, &[("USD", "1000000")])?;
    let prefix = "-opt08-";

    for uid in [user, other] {
        for cleanup_symbol in [symbol, put_symbol] {
            cleanup_options(
                ctx,
                cleanup_symbol,
                uid,
                prefix,
                order_timeout,
                poll_interval,
            )?;
        }
        let _ = withdraw_all_collateral(ctx, uid, symbol, order_timeout, poll_interval)?;
    }
    ensure(
        ctx.profile.known_gaps.options_private_auth_unconfigured_on_quickstart
            || ctx.eapi_credentials().is_some(),
        "options private auth expectation mismatch",
    )?;
    for path in [
        "/eapi/v1/allOpenOrders",
        "/eapi/v1/allOpenOrdersByUnderlying",
        "/eapi/v1/batchOrders",
        "/eapi/v1/listenKey",
        "/eapi/v1/order",
    ] {
        let response = ctx.client.delete(path, &[])?;
        expect_shared_error(&response, 401, -2014, "bad_api_key", None)?;
    }
    for path in [
        "/eapi/v1/batchOrders",
        "/eapi/v1/listenKey",
        "/eapi/v1/order",
    ] {
        let response = ctx.client.post_form(path, &[])?;
        expect_shared_error(&response, 401, -2014, "bad_api_key", None)?;
    }
    let eapi_put = ctx.client.put_form("/eapi/v1/listenKey", &[])?;
    expect_shared_error(&eapi_put, 401, -2014, "bad_api_key", None)?;
    for path in [
        "/eapi/v1/commission",
        "/eapi/v1/position",
        "/eapi/v1/exerciseRecord",
        "/eapi/v1/order",
        "/eapi/v1/openOrders",
        "/eapi/v1/userTrades",
        "/eapi/v1/historyOrders",
        "/eapi/v1/marginAccount",
        "/eapi/v1/account",
        "/eapi/v1/bill",
    ] {
        let response = ctx.client.get(path, &[])?;
        expect_shared_error(&response, 401, -2014, "bad_api_key", None)?;
    }

    deposit_collateral(ctx, user, symbol, "30000", "opt08-user-deposit")?;
    deposit_collateral(ctx, other, symbol, "10000", "opt08-other-deposit")?;
    let base_user = account_oracle(&mut ctx.client, symbol, user, contract_id)?;
    let base_other = account_oracle(&mut ctx.client, symbol, other, contract_id)?;

    let (call_bid, call_ask) = best_bid_ask(&mut ctx.client, symbol)?;
    let call_price = interior_price(call_bid, call_ask, tick)?;
    let call_text = decimal_text(call_price);
    let (put_bid, put_ask) = best_bid_ask(&mut ctx.client, put_symbol)?;
    let put_price = interior_price(put_bid, put_ask, tick)?;
    let put_text = decimal_text(put_price);

    // ------------------------------------------------------------ batch place partial failure
    let valid_cid = ctx.client_id("opt08-batch-ok");
    let bad_cid = ctx.client_id("opt08-batch-bad");
    let batch = ctx.client.post_json(
        "/options/v1/orders/batch",
        &json!({"orders": [
            batch_ticket(symbol, user, "Buy", &call_text, "1", &valid_cid),
            batch_ticket(symbol, user, "Buy", "1.234", "1", &bad_cid),
        ]}),
        true,
    )?;
    let batch_body = require_json_object(&batch, Some(200))?.clone();
    let results = batch_body
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new(format!("options batch missing results: {batch_body:?}")))?;
    ensure(
        results.len() == 2
            && batch_body.get("product").and_then(Value::as_str) == Some("options")
            && batch_body.get("target").and_then(Value::as_str) == Some(symbol),
        format!("options partial batch envelope mismatch: {batch_body:?}"),
    )?;
    let first_id = batch_result_id(&results[0])?;
    ensure(
        results[0].get("error").is_none_or(Value::is_null)
            && results[0].get("status").and_then(Value::as_str) == Some("NEW")
            && results[0].get("client_order_id").and_then(Value::as_str)
                == Some(valid_cid.as_str())
            && results[1]
                .get("error")
                .and_then(Value::as_str)
                .is_some_and(|error| error.starts_with("batch item 1:"))
            && results[1].get("status").and_then(Value::as_str) == Some("REJECTED")
            && results[1].get("client_order_id").and_then(Value::as_str)
                == Some(bad_cid.as_str())
            && results[1].get("intent_id").and_then(Value::as_str) == Some(""),
        format!("options partial batch results mismatch: {results:?}"),
    )?;
    ensure(
        orders(&mut ctx.client, symbol, user, true, 256)?
            .iter()
            .any(|row| row["order"].get("id").and_then(Value::as_str) == Some(first_id.as_str())),
        "valid partial-batch order not open",
    )?;
    let _ = cancel_order(
        &mut ctx.client,
        symbol,
        &first_id,
        order_timeout,
        poll_interval,
        "opt08 cancel partial valid",
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        user,
        contract_id,
        &base_user,
        order_timeout,
        poll_interval,
        "opt08 partial batch cancel release",
    )?;

    // Duplicate client ids and empty batch validation.
    let dup_ticket = batch_ticket(symbol, user, "Buy", &call_text, "1", &ctx.client_id("opt08-dup"));
    let duplicate = ctx
        .client
        .post_json(
            "/options/v1/orders/batch",
            &json!({"orders": [dup_ticket.clone(), dup_ticket]}),
            true,
        )?;
    expect_legacy_error(
        &duplicate,
        400,
        -1100,
        "bad_request",
        Some("duplicate client_order_id"),
    )?;
    let empty = ctx
        .client
        .post_json("/options/v1/orders/batch", &json!({"orders": []}), true)?;
    expect_legacy_error(
        &empty,
        400,
        -1100,
        "bad_request",
        Some("at least one order"),
    )?;
    ensure(
        account_oracle(&mut ctx.client, symbol, user, contract_id)? == base_user,
        "invalid options batch mutated account",
    )?;

    // ------------------------------------------------------------ mixed-contract batch order
    let call_cid = ctx.client_id("opt08-mixed-call");
    let put_cid = ctx.client_id("opt08-mixed-put");
    let mixed = ctx.client.post_json(
        "/options/v1/orders/batch",
        &json!({"orders": [
            batch_ticket(symbol, user, "Buy", &call_text, "1", &call_cid),
            batch_ticket(put_symbol, user, "Buy", &put_text, "1", &put_cid),
        ]}),
        true,
    )?;
    let mixed_body = require_json_object(&mixed, Some(200))?.clone();
    let mixed_results = mixed_body
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new("options mixed batch missing results"))?;
    ensure(
        mixed_results.len() == 2
            && mixed_body.get("target").and_then(Value::as_str) == Some("")
            && mixed_results[0].get("target").and_then(Value::as_str) == Some(symbol)
            && mixed_results[1].get("target").and_then(Value::as_str) == Some(put_symbol)
            && mixed_results[0].get("client_order_id").and_then(Value::as_str)
                == Some(call_cid.as_str())
            && mixed_results[1].get("client_order_id").and_then(Value::as_str)
                == Some(put_cid.as_str())
            && mixed_results.iter().all(|row| {
                row.get("error").is_none_or(Value::is_null)
                    && row.get("status").and_then(Value::as_str) == Some("NEW")
            }),
        format!("options mixed batch mismatch: {mixed_body:?}"),
    )?;
    let call_order_id = batch_result_id(&mixed_results[0])?;
    let put_order_id = batch_result_id(&mixed_results[1])?;
    ensure(
        orders(&mut ctx.client, symbol, user, true, 256)?.iter().any(|row| {
            row["order"].get("id").and_then(Value::as_str) == Some(call_order_id.as_str())
        }) && orders(&mut ctx.client, put_symbol, user, true, 256)?.iter().any(|row| {
            row["order"].get("id").and_then(Value::as_str) == Some(put_order_id.as_str())
        }),
        "mixed batch orders not both open on their contracts",
    )?;
    ensure(
        account_oracle(&mut ctx.client, symbol, user, contract_id)?.held > base_user.held,
        "mixed batch did not reserve holds",
    )?;

    // ------------------------------------------------------------ explicit batch cancel
    let extra_cid = ctx.client_id("opt08-batch-cancel");
    let extra_ticket = batch_ticket(symbol, user, "Buy", &call_text, "1", &extra_cid);
    let (_, extra_row) = place_bound(
        &mut ctx.client,
        symbol,
        &extra_ticket,
        order_timeout,
        poll_interval,
        "opt08 batch cancel extra",
    )?;
    let extra_id = extra_row["order"]["id"]
        .as_str()
        .ok_or_else(|| Failure::new("opt08 extra missing id"))?
        .to_string();
    let cancel_batch = ctx.client.post_json(
        "/options/v1/orders/cancel/batch",
        &json!({
            "user_id": user,
            "wait_ms": 2000,
            "symbol": symbol,
            "orders": [
                {"order_id": extra_id},
                {"order_id": "999999999999999999999999"}
            ]
        }),
        true,
    )?;
    let cancel_body = require_json_object(&cancel_batch, Some(200))?.clone();
    let cancel_results = cancel_body
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new(format!("options cancel batch missing results: {cancel_body:?}")))?;
    ensure(
        cancel_results.len() == 2
            && cancel_results[0].get("error").is_none_or(Value::is_null)
            && cancel_results[0].get("status").and_then(Value::as_str) == Some("CANCELED")
            && cancel_results[0].get("client_order_id").and_then(Value::as_str)
                == Some(extra_cid.as_str())
            && cancel_results[1]
                .get("error")
                .and_then(Value::as_str)
                .is_some_and(|error| error.contains("unknown options order"))
            && cancel_results[1].get("status").and_then(Value::as_str) == Some("REJECTED"),
        format!("options cancel batch results mismatch: {cancel_body:?}"),
    )?;
    let duplicate_cancel = ctx.client.post_json(
        "/options/v1/orders/cancel/batch",
        &json!({
            "user_id": user,
            "symbol": symbol,
            "orders": [{"order_id": extra_id}, {"order_id": extra_id}]
        }),
        true,
    )?;
    expect_legacy_error(
        &duplicate_cancel,
        400,
        -1100,
        "bad_request",
        Some("duplicate order_id"),
    )?;
    let empty_cancel = ctx.client.post_json(
        "/options/v1/orders/cancel/batch",
        &json!({"user_id": user, "symbol": symbol, "orders": []}),
        true,
    )?;
    expect_legacy_error(
        &empty_cancel,
        400,
        -1100,
        "bad_request",
        Some("at least one cancel"),
    )?;

    // Other user has an open order on the same call contract.
    let other_cid = ctx.client_id("opt08-other-call");
    let other_ticket = batch_ticket(symbol, other, "Buy", &call_text, "1", &other_cid);
    let (_, other_row) = place_bound(
        &mut ctx.client,
        symbol,
        &other_ticket,
        order_timeout,
        poll_interval,
        "opt08 other call rest",
    )?;
    let other_order_id = other_row["order"]["id"]
        .as_str()
        .ok_or_else(|| Failure::new("opt08 other missing id"))?
        .to_string();

    // Missing scope filters reject without mutation.
    let missing_scope = ctx
        .client
        .delete("/options/v1/orders", &[("user_id", user.to_string())])?;
    expect_legacy_error(
        &missing_scope,
        400,
        -1100,
        "bad_request",
        Some("at least one of symbol"),
    )?;
    let missing_scope_post = ctx.client.post_json(
        &format!("/options/v1/orders/cancel-all?user_id={user}"),
        &json!({}),
        true,
    )?;
    expect_legacy_error(
        &missing_scope_post,
        400,
        -1100,
        "bad_request",
        Some("at least one of symbol"),
    )?;

    // Scoped mass cancel by symbol cancels only the main user's call orders.
    let mass_symbol = ctx.client.post_json(
        &format!("/options/v1/orders/cancel-all?user_id={user}&symbol={symbol}"),
        &json!({}),
        true,
    )?;
    let mass_symbol_body = Value::Object(require_json_object(&mass_symbol, Some(202))?.clone());
    ensure(
        cancel_report_has(&mass_symbol_body, &call_cid)?
            && mass_symbol_body
                .get("errors")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty),
        format!("options symbol mass cancel mismatch: {mass_symbol_body}"),
    )?;
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        &call_order_id,
        &["CANCELED"],
        order_timeout,
        poll_interval,
        "opt08 symbol mass canceled call order",
    )?;
    ensure(
        orders(&mut ctx.client, put_symbol, user, true, 256)?.iter().any(|row| {
            row["order"].get("id").and_then(Value::as_str) == Some(put_order_id.as_str())
        }) && orders(&mut ctx.client, symbol, other, true, 256)?.iter().any(|row| {
            row["order"].get("id").and_then(Value::as_str) == Some(other_order_id.as_str())
        }),
        "symbol mass cancel crossed contract or user scope",
    )?;

    // Scoped mass cancel by underlying cancels the main user's remaining put order.
    let mass_underlying = ctx.client.delete(
        "/options/v1/orders",
        &[
            ("user_id", user.to_string()),
            ("underlying", "QQQ".to_string()),
        ],
    )?;
    let mass_underlying_body = Value::Object(require_json_object(&mass_underlying, Some(200))?.clone());
    ensure(
        cancel_report_has(&mass_underlying_body, &put_cid)?,
        format!("options underlying mass cancel mismatch: {mass_underlying_body}"),
    )?;
    let _ = wait_order_status(
        &mut ctx.client,
        put_symbol,
        &put_order_id,
        &["CANCELED"],
        order_timeout,
        poll_interval,
        "opt08 underlying mass canceled put order",
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        user,
        contract_id,
        &base_user,
        order_timeout,
        poll_interval,
        "opt08 main account restored after mass cancels",
    )?;
    ensure(
        orders(&mut ctx.client, symbol, other, true, 256)?.iter().any(|row| {
            row["order"].get("id").and_then(Value::as_str) == Some(other_order_id.as_str())
        }),
        "underlying mass cancel affected other user",
    )?;

    // Other user mass cancel by symbol touches only their order.
    let other_mass = ctx.client.delete(
        "/options/v1/orders",
        &[
            ("user_id", other.to_string()),
            ("symbol", symbol.to_string()),
        ],
    )?;
    let other_mass_body = Value::Object(require_json_object(&other_mass, Some(200))?.clone());
    ensure(
        cancel_report_has(&other_mass_body, &other_cid)?,
        format!("options other-user mass cancel mismatch: {other_mass_body}"),
    )?;
    let _ = wait_order_status(
        &mut ctx.client,
        symbol,
        &other_order_id,
        &["CANCELED"],
        order_timeout,
        poll_interval,
        "opt08 other mass canceled",
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        other,
        contract_id,
        &base_other,
        order_timeout,
        poll_interval,
        "opt08 other account restored",
    )?;

    // ------------------------------------------------------------ native listen-key REST lifecycle
    let create = ctx
        .client
        .post_json("/options/v1/private/listen-key", &json!({"userId": user}), true)?;
    let create_body = require_json_object(&create, Some(200))?.clone();
    let key1 = create_body
        .get("listenKey")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
        .ok_or_else(|| Failure::new(format!("options listen key create mismatch: {create_body:?}")))?
        .to_string();
    let keepalive = ctx.client.request_raw(
        "PUT",
        &format!("/options/v1/private/listen-key?userId={user}"),
        &[],
        None,
        &[],
    )?;
    let keepalive_body = require_json_object(&keepalive, Some(200))?.clone();
    ensure(
        keepalive_body.get("listenKey").and_then(Value::as_str) == Some(key1.as_str()),
        format!("options listen key keepalive changed key: {keepalive_body:?}"),
    )?;
    let delete = ctx
        .client
        .delete("/options/v1/private/listen-key", &[("listenKey", key1.clone())])?;
    let delete_body = Value::Object(require_json_object(&delete, Some(200))?.clone());
    ensure(
        delete_body.as_object().is_some_and(|object| object.is_empty()),
        format!("options listen key delete mismatch: {delete_body:?}"),
    )?;
    let rotated = ctx.client.request_raw(
        "PUT",
        &format!("/options/v1/private/listen-key?userId={user}"),
        &[],
        None,
        &[],
    )?;
    let rotated_body = require_json_object(&rotated, Some(200))?.clone();
    let key2 = rotated_body
        .get("listenKey")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::new("options listen key rotation missing key"))?;
    ensure(
        !key2.is_empty() && key2 != key1,
        format!("options listen key rotation did not invalidate old key: {rotated_body:?}"),
    )?;
    let invalid_create = ctx
        .client
        .post_json("/options/v1/private/listen-key", &json!({"userId": 0}), true)?;
    ensure(
        invalid_create.status == 400,
        format!("options listen key userId=0 should be 400: {}", invalid_create.summary()),
    )?;
    let invalid_keepalive = ctx.client.request_raw(
        "PUT",
        "/options/v1/private/listen-key",
        &[],
        None,
        &[],
    )?;
    ensure(
        invalid_keepalive.status == 400,
        format!(
            "options listen key missing userId should be 400: {}",
            invalid_keepalive.summary()
        ),
    )?;
    let cleanup_delete = ctx
        .client
        .delete("/options/v1/private/listen-key", &[("userId", user.to_string())])?;
    require_status(&cleanup_delete, &[200])?;

    // ------------------------------------------------------------ desk listen-key REST lifecycle
    let spot_create = ctx
        .client
        .post_form("/api/v3/userDataStream", &[("userId", user.to_string())])?;
    let spot_create_body = Value::Object(require_json_object(&spot_create, Some(200))?.clone());
    let spot_key = spot_create_body
        .get("listenKey")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
        .ok_or_else(|| Failure::new(format!("spot listen key create mismatch: {spot_create_body:?}")))?
        .to_string();
    let spot_keepalive = ctx
        .client
        .put_form("/api/v3/userDataStream", &[("listenKey", spot_key.clone())])?;
    require_json_object(&spot_keepalive, Some(200))?;
    // The shared desk store validates a spot-created key on the perp route.
    let cross_keepalive = ctx
        .client
        .put_form("/fapi/v1/listenKey", &[("listenKey", spot_key.clone())])?;
    require_json_object(&cross_keepalive, Some(200))?;
    let spot_delete = ctx
        .client
        .delete("/api/v3/userDataStream", &[("listenKey", spot_key.clone())])?;
    require_json_object(&spot_delete, Some(200))?;
    let deleted_keepalive = ctx
        .client
        .put_form("/api/v3/userDataStream", &[("listenKey", spot_key.clone())])?;
    expect_shared_error(&deleted_keepalive, 400, -1100, "bad_request", None)?;
    let spot_again = ctx
        .client
        .post_form("/api/v3/userDataStream", &[("userId", user.to_string())])?;
    let spot_again_body = Value::Object(require_json_object(&spot_again, Some(200))?.clone());
    ensure(
        spot_again_body.get("listenKey").and_then(Value::as_str) != Some(spot_key.as_str()),
        "deleted spot listen key was reused",
    )?;
    let spot_cleanup = ctx
        .client
        .delete("/api/v3/userDataStream", &[("userId", user.to_string())])?;
    require_json_object(&spot_cleanup, Some(200))?;

    let perp_create = ctx
        .client
        .post_form("/fapi/v1/listenKey", &[("userId", user.to_string())])?;
    let perp_create_body = Value::Object(require_json_object(&perp_create, Some(200))?.clone());
    let perp_key = perp_create_body
        .get("listenKey")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
        .ok_or_else(|| Failure::new(format!("perp listen key create mismatch: {perp_create_body:?}")))?
        .to_string();
    let perp_keepalive = ctx
        .client
        .put_form("/fapi/v1/listenKey", &[("userId", user.to_string())])?;
    require_json_object(&perp_keepalive, Some(200))?;
    let perp_delete = ctx
        .client
        .delete("/fapi/v1/listenKey", &[("userId", user.to_string())])?;
    require_json_object(&perp_delete, Some(200))?;
    let perp_after_delete = ctx
        .client
        .put_form("/fapi/v1/listenKey", &[("userId", user.to_string())])?;
    expect_shared_error(&perp_after_delete, 400, -1125, "invalid_listen_key", None)?;
    ensure(
        !perp_key.is_empty(),
        "perp listen key should be non-empty",
    )?;
    let missing_user = ctx.client.post_form("/fapi/v1/listenKey", &[])?;
    expect_shared_error(&missing_user, 400, -1100, "bad_request", None)?;
    let cleanup_spot = ctx
        .client
        .delete("/api/v3/userDataStream", &[("userId", user.to_string())])?;
    require_status(&cleanup_spot, &[200])?;
    let cleanup_perp = ctx
        .client
        .delete("/fapi/v1/listenKey", &[("userId", user.to_string())])?;
    require_status(&cleanup_perp, &[200])?;

    let _ = withdraw_all_collateral(ctx, user, symbol, order_timeout, poll_interval)?;
    let _ = withdraw_all_collateral(ctx, other, symbol, order_timeout, poll_interval)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_ticket_and_cancel_report_helpers_shape() {
        let ticket = batch_ticket("QQQ-270212-650-C", 7, "Buy", "38.00", "1", "cid");
        assert_eq!(ticket["wait_ms"], 2000);
        assert_eq!(ticket["tif"], "GTC");
        let report = json!({"cancelled": [{
            "clientOrderId": "cid", "code": 0, "msg": "cancel accepted"
        }]});
        assert!(cancel_report_has(&report, "cid").unwrap());
        assert!(!cancel_report_has(&report, "other").unwrap());
        assert!(cancel_report_has(&json!({}), "cid").is_err());
        assert!(batch_result_id(&json!({"intent_id": "123"})).is_ok());
        assert!(batch_result_id(&json!({"intent_id": ""})).is_err());
    }
}
