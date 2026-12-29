// API-X-02: Read-after-restart continuity for BFF replica replacement.

use std::time::{Duration, Instant};

use rust_decimal::Decimal;
use serde_json::Value;

use crate::assertions::{
    Failure, TestResult, ensure, poll_until, require_json_array, require_json_object,
};
use crate::client::Client;
use crate::fixtures::restart_order_system_replica;
use crate::flows::{
    find_transfer_row, get_assets, place_native, transfer_request, value_str,
    wait_transfer_complete,
};
use crate::options::{
    account_oracle, cancel_order, cleanup_options, deposit_collateral, order as options_order,
    orders as options_orders, place_bound as place_options_bound,
    ticket as options_ticket, wait_order_terminal, withdraw_all_collateral, TicketOptions,
};
use crate::oracle::decimal_text;
use crate::stack::TestContext;
use crate::trading::{
    NativeOutcome, cancel_compat_order, cleanup_open_orders_with_prefix, fetch_compat_order,
    fetch_midpoint, parse_perp_account, perp_limit_ticket, place_native_settle, spot_limit_ticket,
    wait_compat_order,
};

pub const CASE_ID: &str = "API-X-02";
pub const CASE_NAME: &str = "Read-after-restart continuity";
pub const SUITE: &str = "cross_product";
pub const DESCRIPTION: &str =
    "Deletes one ready replica of the two-replica quick-orders deployment as a fixture-only restart trigger, waits for replacement readiness and public /ready, then verifies open/partially-filled spot, perp and options orders, native status URLs, client-key idempotency without duplicate effects, exact balances/positions, completed transfer records, and historical settlement records via public REST; worker/ledger/dispatcher restart states are pinned as a fixture gap.";

fn perp_state(client: &mut Client, target: &str, user: u64) -> TestResult<crate::trading::PerpAccountState> {
    let response = client.get(
        "/api/v1/perp/account",
        &[("target", target.to_string()), ("user_id", user.to_string())],
    )?;
    let body = require_json_object(&response, Some(200))?.clone();
    parse_perp_account(&Value::Object(body))
}

fn transfer_id(response: &crate::client::Response, context: &str) -> TestResult<String> {
    let body = require_json_object(response, Some(202))?.clone();
    Ok(body
        .get("transfer_id")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::new(format!("{context}: missing transfer_id: {body:?}")))?
        .to_string())
}

fn status_shape(body: &Value) -> TestResult<(String, String, u64)> {
    let state = crate::assertions::extract_lifecycle_state(body)
        .ok_or_else(|| Failure::new(format!("intent view missing lifecycle state: {body}")))?;
    let status = body
        .get("status")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::new(format!("intent view missing status: {body}")))?
        .to_string();
    let sequence = body
        .get("engine_sequence")
        .and_then(Value::as_u64)
        .ok_or_else(|| Failure::new(format!("intent view missing engine_sequence: {body}")))?;
    Ok((state, status, sequence))
}

fn option_top_price(
    client: &mut Client,
    symbol: &str,
    side: &str,
    timeout: Duration,
    interval: Duration,
) -> TestResult<Decimal> {
    poll_until(&format!("options depth {side}"), timeout, interval, || {
        let response = client.get(
            "/eapi/v1/depth",
            &[("symbol", symbol.to_string()), ("limit", "10".to_string())],
        )?;
        let body = require_json_object(&response, Some(200))?;
        let price = body
            .get(side)
            .and_then(Value::as_array)
            .and_then(|rows| rows.first())
            .and_then(|row| row.get(0))
            .ok_or_else(|| Failure::new(format!("options depth missing {side}: {body:?}")))?;
        Ok(Some(crate::oracle::parse_decimal_value(
            price,
            "options top price",
        )?))
    })
}

fn transfer_rows(client: &mut Client, user: u64) -> TestResult<Vec<Value>> {
    let response = client.get(
        "/api/v1/wallet/transfers",
        &[("user_id", user.to_string()), ("limit", "256".to_string())],
    )?;
    Ok(require_json_array(&response, Some(200))?.clone())
}

fn settlements_for(client: &mut Client, symbol: &str) -> TestResult<Value> {
    let response = client.get(
        "/delivery/v1/settlements",
        &[("symbol", symbol.to_string()), ("limit", "100".to_string())],
    )?;
    Ok(Value::Object(
        require_json_object(&response, Some(200))?.clone(),
    ))
}

fn assert_same_fields(
    before: &Value,
    after: &Value,
    fields: &[&str],
    label: &str,
) -> TestResult<()> {
    for field in fields {
        ensure(
            before.get(*field) == after.get(*field),
            format!(
                "{label}: field {field} changed across restart: before={} after={}",
                before.get(*field).cloned().unwrap_or(Value::Null),
                after.get(*field).cloned().unwrap_or(Value::Null)
            ),
        )?;
    }
    Ok(())
}

fn order_occurrences(rows: &[Value], client_id: &str) -> usize {
    rows.iter()
        .filter(|row| row.get("clientOrderId").and_then(Value::as_str) == Some(client_id))
        .count()
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let transfer_timeout = ctx.timing().transfer_timeout();
    let user = ctx.user("idempotency")?;
    let spot = ctx.profile.symbols.spot.clone();
    let perp = ctx.profile.symbols.perp.clone();
    let delivery = ctx.profile.symbols.delivery.clone();
    let options = ctx.profile.symbols.options.clone();
    let symbol = options.symbol.as_str();
    let prefix = "-x02-";

    ensure(
        ctx.manifest
            .known_gaps
            .iter()
            .any(|gap| gap.id == "restart-worker-ledger-continuity-fixture-required"),
        "manifest missing restart worker/ledger fixture gap",
    )?;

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
    cleanup_options(ctx, symbol, user, prefix, order_timeout, poll_interval)?;
    let _ = withdraw_all_collateral(ctx, user, symbol, order_timeout, poll_interval)?;

    // ------------------------------------------------------------ options position + resting order
    let option_deposit_cid = ctx.client_id("x02-options-deposit");
    let option_deposit_response = transfer_request(
        &mut ctx.client,
        user,
        symbol,
        "deposit",
        "30000",
        &option_deposit_cid,
        true,
    )?;
    let option_deposit_id = transfer_id(&option_deposit_response, "x02 options deposit")?;
    wait_transfer_complete(
        &mut ctx.client,
        user,
        &option_deposit_id,
        Some(symbol),
        transfer_timeout,
        poll_interval,
    )?;
    let option_tick = crate::oracle::parse_decimal_str(&options.price_tick, "options tick")?;
    let mut open_attempt = 0usize;
    while open_attempt < 10 {
        open_attempt += 1;
        let ask = option_top_price(&mut ctx.client, symbol, "asks", order_timeout, poll_interval)?;
        let ticket = options_ticket(
            symbol,
            user,
            "Buy",
            &decimal_text(ask),
            "1",
            &ctx.client_id(&format!("x02-options-open-{open_attempt}")),
            TicketOptions {
                tif: Some("IOC"),
                wait_ms: Some(2_000),
                ..Default::default()
            },
        );
        let (_, row) = place_options_bound(
            &mut ctx.client,
            symbol,
            &ticket,
            order_timeout,
            poll_interval,
            "x02 options open",
        )?;
        let id = row["order"]["id"]
            .as_str()
            .ok_or_else(|| Failure::new("x02 options open missing id"))?
            .to_string();
        let terminal = wait_order_terminal(
            &mut ctx.client,
            symbol,
            &id,
            order_timeout,
            poll_interval,
            "x02 options open terminal",
        )?;
        match terminal.get("status").and_then(Value::as_str) {
            Some("FILLED") => break,
            Some("CANCELED" | "EXPIRED") => continue,
            other => {
                return Err(Failure::new(format!(
                    "x02 options open unexpected terminal status {other:?}: {terminal}"
                )));
            }
        }
    }
    let opened = account_oracle(&mut ctx.client, symbol, user, options.contract_id)?;
    ensure(
        opened.position.size == Decimal::ONE,
        format!("x02 options open did not leave +1 position after retries: {opened:?}"),
    )?;
    let option_mark = crate::options::mark(&mut ctx.client, symbol)?;
    let option_low = crate::flows::value_decimal(&option_mark, "lowPriceLimit")?;
    let option_rest_price = crate::oracle::floor_multiple(
        option_low + option_tick * Decimal::from(10),
        option_tick,
    )?;
    let option_rest_ticket = options_ticket(
        symbol,
        user,
        "Buy",
        &decimal_text(option_rest_price),
        "1",
        &ctx.client_id("x02-options-rest"),
        TicketOptions {
            tif: Some("GTC"),
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, option_rest_before) = place_options_bound(
        &mut ctx.client,
        symbol,
        &option_rest_ticket,
        order_timeout,
        poll_interval,
        "x02 options rest",
    )?;
    let option_rest_id = option_rest_before["order"]["id"]
        .as_str()
        .ok_or_else(|| Failure::new("x02 options rest missing id"))?
        .to_string();
    ensure(
        option_rest_before.get("status").and_then(Value::as_str) == Some("NEW"),
        format!("x02 options rest order not NEW: {option_rest_before}"),
    )?;
    let option_account_before = account_oracle(&mut ctx.client, symbol, user, options.contract_id)?;
    let option_positions_before =
        crate::options::positions(&mut ctx.client, symbol, user)?;
    ensure(
        option_account_before.position.size == Decimal::ONE,
        format!("x02 option position should be +1: {option_account_before:?}"),
    )?;

    // ------------------------------------------------------------ spot partial-fill order
    let spot_tick = crate::oracle::parse_decimal_str(&spot.price_tick, "spot tick")?;
    let spot_mid = fetch_midpoint(&mut ctx.client, "/api/v3/depth", &spot.symbol, spot_tick)?;
    let spot_maker_cid = ctx.client_id("x02-spot-maker");
    let spot_maker_ticket = spot_limit_ticket(
        &spot.target,
        user,
        "Buy",
        &decimal_text(spot_mid),
        "0.02",
        &spot_maker_cid,
    );
    let spot_maker = place_native_settle(
        &mut ctx.client,
        &spot_maker_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "x02 spot maker open",
    )?;
    let spot_maker_id = spot_maker.intent_id()?;
    let spot_maker_url = spot_maker.status_url()?;
    let spot_maker_seq = spot_maker.sequence()?;
    let spot_taker_ticket = spot_limit_ticket(
        &spot.target,
        user,
        "Sell",
        &decimal_text(spot_mid),
        "0.01",
        &ctx.client_id("x02-spot-taker"),
    );
    let _spot_taker = place_native_settle(
        &mut ctx.client,
        &spot_taker_ticket,
        &["filled"],
        order_timeout,
        poll_interval,
        "x02 spot taker fill",
    )?;
    let spot_partial = wait_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        None,
        Some(&spot_maker_cid),
        &["PARTIALLY_FILLED"],
        order_timeout,
        poll_interval,
        "x02 spot maker partial",
    )?;
    ensure(
        spot_partial.get("executedQty").and_then(Value::as_str) == Some("0.01")
            && spot_partial.get("origQty").and_then(Value::as_str) == Some("0.02"),
        format!("x02 spot partial mismatch: {spot_partial}"),
    )?;
    // Cancel the remainder before the restart so moving external quotes cannot
    // finish the resting partial while the BFF replica is replaced.
    let _ = cancel_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        None,
        Some(&spot_maker_cid),
        order_timeout,
        poll_interval,
        "x02 spot partial cancel remainder",
    )?;
    let spot_maker_before = wait_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        None,
        Some(&spot_maker_cid),
        &["CANCELED"],
        order_timeout,
        poll_interval,
        "x02 spot partial canceled",
    )?;
    ensure(
        spot_maker_before.get("executedQty").and_then(Value::as_str) == Some("0.01")
            && spot_maker_before.get("origQty").and_then(Value::as_str) == Some("0.02"),
        format!("x02 spot partial/cancel mismatch: {spot_maker_before}"),
    )?;
    let spot_intent_before = poll_until(
        "x02 spot native intent cancelled",
        order_timeout,
        poll_interval,
        || {
            let response = ctx.client.get(&spot_maker_url, &[])?;
            if response.status != 200 || !response.is_json() {
                return Ok(None);
            }
            let body = Value::Object(require_json_object(&response, Some(200))?.clone());
            if crate::assertions::extract_lifecycle_state(&body).as_deref() == Some("cancelled") {
                Ok(Some(body))
            } else {
                Ok(None)
            }
        },
    )?;
    let spot_status_before = status_shape(&spot_intent_before)?;
    let spot_assets_before = get_assets(&mut ctx.client, &spot.target, user)?;

    // ------------------------------------------------------------ perp resting order
    let mut perp_deposited = false;
    if perp_state(&mut ctx.client, &perp.target, user)?.available < Decimal::from(10) {
        let perp_deposit_cid = ctx.client_id("x02-perp-deposit");
        let response = transfer_request(
            &mut ctx.client,
            user,
            &perp.target,
            "deposit",
            "10",
            &perp_deposit_cid,
            true,
        )?;
        let tid = transfer_id(&response, "x02 perp deposit")?;
        wait_transfer_complete(
            &mut ctx.client,
            user,
            &tid,
            Some(&perp.target),
            transfer_timeout,
            poll_interval,
        )?;
        perp_deposited = true;
    }
    let perp_tick = crate::oracle::parse_decimal_str(&perp.price_tick, "perp tick")?;
    let perp_mid = fetch_midpoint(&mut ctx.client, "/fapi/v1/depth", &perp.symbol, perp_tick)?;
    // Rest 2% below mid (inside the 500 bps price band) so live quotes cannot
    // fill the resting order while the BFF replica is replaced.
    let perp_rest_price = crate::oracle::floor_multiple(
        (perp_mid * Decimal::from_str_exact("0.98").unwrap()).trunc_with_scale(18),
        perp_tick,
    )?;
    let perp_cid = ctx.client_id("x02-perp-rest");
    let perp_ticket = perp_limit_ticket(
        &perp.target,
        user,
        "Buy",
        &decimal_text(perp_rest_price),
        "0.0001",
        perp.default_test_leverage,
        &perp_cid,
    );
    let perp_rest = place_native_settle(
        &mut ctx.client,
        &perp_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "x02 perp rest",
    )?;
    let perp_intent_id = perp_rest.intent_id()?;
    let perp_status_url = perp_rest.status_url()?;
    let perp_seq = perp_rest.sequence()?;
    let perp_intent_before = {
        let response = ctx.client.get(&perp_status_url, &[])?;
        Value::Object(require_json_object(&response, Some(200))?.clone())
    };
    let perp_status_before = status_shape(&perp_intent_before)?;
    let perp_account_before = perp_state(&mut ctx.client, &perp.target, user)?;

    // ------------------------------------------------------------ transfer + settlement snapshots
    let transfer_rows_before = transfer_rows(&mut ctx.client, user)?;
    let transfer_row_before = find_transfer_row(&transfer_rows_before, &option_deposit_id)
        .ok_or_else(|| Failure::new("x02 options deposit transfer row missing before restart"))?
        .clone();
    let settlement_before = settlements_for(&mut ctx.client, &delivery.expired_symbol)?;

    // ------------------------------------------------------------ fixture-only BFF replica restart
    let old_pod = restart_order_system_replica(ctx, Duration::from_secs(90))?;
    ensure(
        !old_pod.is_empty(),
        "restart fixture did not identify the replaced order-system pod",
    )?;
    poll_until(
        "public /ready after BFF replica restart",
        Duration::from_secs(60),
        Duration::from_millis(250),
        || {
            let response = ctx.client.get("/ready", &[])?;
            if response.status == 200 {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        },
    )?;
    ctx.notes.push(format!(
        "API-X-02 restarted quick-orders replica {old_pod}"
    ));

    // ------------------------------------------------------------ spot reads + idempotency after restart
    let spot_maker_after = fetch_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        None,
        Some(&spot_maker_cid),
    )?;
    let spot_maker_after_body = Value::Object(require_json_object(&spot_maker_after, Some(200))?.clone());
    assert_same_fields(
        &spot_maker_before,
        &spot_maker_after_body,
        &[
            "orderId",
            "clientOrderId",
            "status",
            "price",
            "origQty",
            "executedQty",
            "side",
            "type",
        ],
        "spot partial order",
    )?;
    let spot_open_after = ctx.client.get(
        "/api/v3/openOrders",
        &[
            ("symbol", spot.symbol.clone()),
            ("userId", user.to_string()),
        ],
    )?;
    ensure(
        require_json_array(&spot_open_after, Some(200))?
            .iter()
            .all(|row| {
                row.get("clientOrderId").and_then(Value::as_str)
                    != Some(spot_maker_cid.as_str())
            }),
        "restarted spot openOrders included canceled partial remainder",
    )?;
    let spot_intent_after = {
        let response = ctx.client.get(&spot_maker_url, &[])?;
        Value::Object(require_json_object(&response, Some(200))?.clone())
    };
    ensure(
        status_shape(&spot_intent_after)? == spot_status_before
            && spot_intent_after.get("engine_sequence").and_then(Value::as_u64)
                == Some(spot_maker_seq),
        format!(
            "spot status URL changed across restart: before={spot_status_before:?} after={:?}",
            status_shape(&spot_intent_after)?
        ),
    )?;
    ensure(
        get_assets(&mut ctx.client, &spot.target, user)? == spot_assets_before,
        "spot balances changed across restart without an economic effect",
    )?;
    let spot_replay = place_native(&mut ctx.client, &spot_maker_ticket)?;
    ensure(
        matches!(spot_replay.status, 200 | 202),
        format!("spot idempotent replay after restart failed: {}", spot_replay.summary()),
    )?;
    let spot_replay_body = require_json_object(&spot_replay, None)?.clone();
    ensure(
        spot_replay_body.get("intent_id").and_then(Value::as_str)
            == Some(spot_maker_id.as_str()),
        format!("spot replay after restart returned a different intent: {spot_replay_body:?}"),
    )?;
    let spot_orders_after = ctx.client.get(
        "/api/v3/allOrders",
        &[
            ("symbol", spot.symbol.clone()),
            ("userId", user.to_string()),
            ("limit", "200".to_string()),
        ],
    )?;
    let spot_rows_after = require_json_array(&spot_orders_after, Some(200))?;
    ensure(
        order_occurrences(spot_rows_after, &spot_maker_cid) == 1,
        "spot restart retry duplicated the client order id",
    )?;
    ensure(
        get_assets(&mut ctx.client, &spot.target, user)? == spot_assets_before,
        "spot replay after restart mutated balances",
    )?;

    // ------------------------------------------------------------ perp reads + idempotency after restart
    let perp_order_after = fetch_compat_order(
        &mut ctx.client,
        "/fapi/v1/order",
        &perp.symbol,
        user,
        None,
        Some(&perp_cid),
    )?;
    let perp_order_body = Value::Object(require_json_object(&perp_order_after, Some(200))?.clone());
    ensure(
        perp_order_body.get("orderId").and_then(Value::as_u64) == Some(perp_seq)
            && perp_order_body.get("status").and_then(Value::as_str) == Some("NEW")
            && perp_order_body.get("clientOrderId").and_then(Value::as_str) == Some(perp_cid.as_str()),
        format!("perp resting order changed across restart: {perp_order_body}"),
    )?;
    let perp_intent_after = {
        let response = ctx.client.get(&perp_status_url, &[])?;
        Value::Object(require_json_object(&response, Some(200))?.clone())
    };
    ensure(
        status_shape(&perp_intent_after)? == perp_status_before,
        format!(
            "perp status URL changed across restart: before={perp_status_before:?} after={:?}",
            status_shape(&perp_intent_after)?
        ),
    )?;
    ensure(
        perp_state(&mut ctx.client, &perp.target, user)? == perp_account_before,
        "perp account changed across restart without an economic effect",
    )?;
    let perp_replay = place_native(&mut ctx.client, &perp_ticket)?;
    ensure(
        matches!(perp_replay.status, 200 | 202),
        format!("perp idempotent replay after restart failed: {}", perp_replay.summary()),
    )?;
    let perp_replay_body = require_json_object(&perp_replay, None)?.clone();
    ensure(
        perp_replay_body.get("intent_id").and_then(Value::as_str)
            == Some(perp_intent_id.as_str()),
        format!("perp replay after restart returned a different intent: {perp_replay_body:?}"),
    )?;
    let perp_orders_after = ctx.client.get(
        "/fapi/v1/allOrders",
        &[
            ("symbol", perp.symbol.clone()),
            ("userId", user.to_string()),
            ("limit", "200".to_string()),
        ],
    )?;
    let perp_rows_after = require_json_array(&perp_orders_after, Some(200))?;
    ensure(
        order_occurrences(perp_rows_after, &perp_cid) == 1,
        "perp restart retry duplicated the client order id",
    )?;
    ensure(
        perp_state(&mut ctx.client, &perp.target, user)? == perp_account_before,
        "perp replay after restart mutated the account",
    )?;

    // ------------------------------------------------------------ options reads after restart
    let option_account_after = account_oracle(&mut ctx.client, symbol, user, options.contract_id)?;
    ensure(
        option_account_after == option_account_before,
        format!(
            "options account changed across restart: before={option_account_before:?} after={option_account_after:?}"
        ),
    )?;
    let option_positions_after = crate::options::positions(&mut ctx.client, symbol, user)?;
    let option_position_after =
        crate::options::position_oracle(&option_positions_after, options.contract_id)?;
    let option_position_before =
        crate::options::position_oracle(&option_positions_before, options.contract_id)?;
    ensure(
        option_position_after == option_position_before
            && option_position_after == option_account_before.position,
        format!(
            "options position changed across restart: before={option_position_before:?} after={option_position_after:?}"
        ),
    )?;
    let option_rest_after = options_order(&mut ctx.client, symbol, &option_rest_id)?;
    ensure(
        option_rest_after.get("status").and_then(Value::as_str) == Some("NEW")
            && option_rest_after["order"].get("price") == option_rest_before["order"].get("price")
            && option_rest_after["order"].get("volume") == option_rest_before["order"].get("volume"),
        format!("options resting order changed across restart: {option_rest_after}"),
    )?;
    ensure(
        options_orders(&mut ctx.client, symbol, user, true, 256)?
            .iter()
            .any(|row| row["order"].get("id").and_then(Value::as_str) == Some(option_rest_id.as_str())),
        "options open orders missing resting order after restart",
    )?;

    // ------------------------------------------------------------ transfer + settlement continuity
    let transfer_rows_after = transfer_rows(&mut ctx.client, user)?;
    let transfer_row_after = find_transfer_row(&transfer_rows_after, &option_deposit_id)
        .ok_or_else(|| Failure::new("x02 options deposit transfer row missing after restart"))?
        .clone();
    ensure(
        transfer_row_after == transfer_row_before,
        format!(
            "completed transfer record changed across restart: before={transfer_row_before} after={transfer_row_after}"
        ),
    )?;
    let transfer_replay = transfer_request(
        &mut ctx.client,
        user,
        symbol,
        "deposit",
        "30000",
        &option_deposit_cid,
        true,
    )?;
    let transfer_replay_id = transfer_id(&transfer_replay, "x02 transfer replay")?;
    ensure(
        transfer_replay_id == option_deposit_id,
        "transfer replay after restart created a new transfer id",
    )?;
    wait_transfer_complete(
        &mut ctx.client,
        user,
        &transfer_replay_id,
        Some(symbol),
        transfer_timeout,
        poll_interval,
    )?;
    let transfer_rows_replayed = transfer_rows(&mut ctx.client, user)?;
    ensure(
        transfer_rows_replayed
            .iter()
            .filter(|row| {
                find_transfer_row(std::slice::from_ref(row), &option_deposit_id).is_some()
            })
            .count()
            == 1,
        "transfer replay after restart duplicated transfer history rows",
    )?;
    let settlement_after = settlements_for(&mut ctx.client, &delivery.expired_symbol)?;
    ensure(
        settlement_after == settlement_before,
        "historical settlement response changed across restart",
    )?;

    // ------------------------------------------------------------ cleanup and restore balances
    let _ = cancel_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        None,
        Some(&spot_maker_cid),
        order_timeout,
        poll_interval,
        "x02 spot cancel remainder",
    )?;
    let _ = cancel_compat_order(
        &mut ctx.client,
        "/fapi/v1/order",
        &perp.symbol,
        user,
        None,
        Some(&perp_cid),
        order_timeout,
        poll_interval,
        "x02 perp cancel",
    )?;
    let _ = cancel_order(
        &mut ctx.client,
        symbol,
        &option_rest_id,
        order_timeout,
        poll_interval,
        "x02 options resting cancel",
    )?;
    let close_deadline = Instant::now() + order_timeout * 3;
    let mut close_attempt = 0usize;
    loop {
        let current = account_oracle(&mut ctx.client, symbol, user, options.contract_id)?;
        if current.position.size.is_zero() && current.position.margin.is_zero() {
            break;
        }
        if Instant::now() >= close_deadline {
            return Err(Failure::new(format!(
                "x02 options close retries timed out: {current:?}"
            )));
        }
        close_attempt += 1;
        let selling = current.position.size > Decimal::ZERO;
        let depth_side = if selling { "bids" } else { "asks" };
        let order_side = if selling { "Sell" } else { "Buy" };
        let price = option_top_price(
            &mut ctx.client,
            symbol,
            depth_side,
            order_timeout,
            poll_interval,
        )?;
        let ticket = options_ticket(
            symbol,
            user,
            order_side,
            &decimal_text(price),
            &decimal_text(current.position.size.abs()),
            &ctx.client_id(&format!("x02-options-close-{close_attempt}")),
            TicketOptions {
                tif: Some("IOC"),
                reduce_only: true,
                wait_ms: Some(2_000),
                ..Default::default()
            },
        );
        let (_, close_row) = place_options_bound(
            &mut ctx.client,
            symbol,
            &ticket,
            order_timeout,
            poll_interval,
            "x02 options close",
        )?;
        let close_id = close_row["order"]["id"]
            .as_str()
            .ok_or_else(|| Failure::new("x02 options close missing id"))?
            .to_string();
        let terminal = wait_order_terminal(
            &mut ctx.client,
            symbol,
            &close_id,
            order_timeout,
            poll_interval,
            "x02 options close terminal",
        )?;
        match terminal.get("status").and_then(Value::as_str) {
            Some("FILLED") => {}
            Some("CANCELED" | "EXPIRED") => continue,
            other => {
                return Err(Failure::new(format!(
                    "x02 options close unexpected terminal status {other:?}: {terminal}"
                )));
            }
        }
    }
    ensure(
        crate::options::positions(&mut ctx.client, symbol, user)?.is_empty(),
        "x02 options position not flat after close",
    )?;
    let _ = withdraw_all_collateral(ctx, user, symbol, order_timeout, poll_interval)?;
    if perp_deposited {
        let perp_withdraw_cid = ctx.client_id("x02-perp-withdraw");
        let response = transfer_request(
            &mut ctx.client,
            user,
            &perp.target,
            "withdraw",
            "10",
            &perp_withdraw_cid,
            true,
        )?;
        let tid = transfer_id(&response, "x02 perp withdraw")?;
        wait_transfer_complete(
            &mut ctx.client,
            user,
            &tid,
            Some(&perp.target),
            transfer_timeout,
            poll_interval,
        )?;
    }
    let _ = NativeOutcome::state;
    let _ = value_str;
    let _ = deposit_collateral;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn field_and_count_helpers_detect_changes() {
        let before = json!({"orderId": 1, "status": "NEW", "nested": {"a": 1}});
        let same = json!({"orderId": 1, "status": "NEW", "nested": {"b": 2}});
        assert!(assert_same_fields(&before, &same, &["orderId", "status"], "x").is_ok());
        let changed = json!({"orderId": 2, "status": "NEW"});
        assert!(assert_same_fields(&before, &changed, &["orderId"], "x").is_err());
        let rows = vec![
            json!({"clientOrderId": "a"}),
            json!({"clientOrderId": "a"}),
            json!({"clientOrderId": "b"}),
        ];
        assert_eq!(order_occurrences(&rows, "a"), 2);
        assert_eq!(order_occurrences(&rows, "c"), 0);
        let shape = json!({"state": "open", "status": "NEW", "engine_sequence": 7});
        assert_eq!(
            status_shape(&shape).unwrap(),
            ("open".to_string(), "NEW".to_string(), 7)
        );
        assert!(status_shape(&json!({"state": "open"})).is_err());
    }
}
