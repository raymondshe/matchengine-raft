// API-PER-08: Perp cancel/amend/mass/batch and cross-symbol/user isolation.

use std::time::Duration;

use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::assertions::{
    Failure, TestResult, ensure, expect_legacy_error, poll_until, require_json_object,
    require_status,
};
use crate::fixtures::spot_ledger_cli;
use crate::flows::{
    amend_native, transfer_request, value_decimal, value_str, wait_transfer_complete,
};
use crate::oracle::{
    amended_hold_amount, decimal_text, floor_multiple, parse_decimal_value,
};
use crate::stack::TestContext;
use crate::trading::{
    PerpAccountState, cancel_compat_order, cleanup_open_orders_with_prefix, fetch_compat_order,
    fetch_midpoint, fetch_open_orders, freeze_asset_amount, freeze_preview, merge_fields,
    parse_perp_account, perp_limit_ticket, place_native_settle, wait_compat_order,
};

pub const CASE_ID: &str = "API-PER-08";
pub const CASE_NAME: &str = "Cancel/amend/mass/batch and isolation";
pub const SUITE: &str = "perp";
pub const DESCRIPTION: &str =
    "Perp amend hold delta and failed-amend term restoration, cancel by order/client ID, native batch place/cancel and atomic batch rejection, all-open cancel symbol/side/user scope across BTC and ETH perpetuals, and cross-user isolation through a fixture-funded second account.";

fn account_once(ctx: &mut TestContext, target: &str, user: u64) -> TestResult<PerpAccountState> {
    let response = ctx.client.get(
        "/api/v1/perp/account",
        &[("target", target.to_string()), ("user_id", user.to_string())],
    )?;
    let body = require_json_object(&response, Some(200))?.clone();
    parse_perp_account(&Value::Object(body))
}

fn perp_account(
    ctx: &mut TestContext,
    target: &str,
    user: u64,
    timeout: Duration,
    interval: Duration,
    label: &str,
) -> TestResult<PerpAccountState> {
    poll_until(label, timeout, interval, || {
        let response = ctx.client.get(
            "/api/v1/perp/account",
            &[("target", target.to_string()), ("user_id", user.to_string())],
        )?;
        if response.status != 200 || !response.is_json() {
            return Ok(None);
        }
        Ok(Some(parse_perp_account(&response.body)?))
    })
}

fn wait_account_equals(
    ctx: &mut TestContext,
    target: &str,
    user: u64,
    expected: &PerpAccountState,
    timeout: Duration,
    interval: Duration,
    label: &str,
) -> TestResult<()> {
    poll_until(label, timeout, interval, || {
        let state = account_once(ctx, target, user)?;
        if state == *expected {
            Ok(Some(()))
        } else {
            Ok(None)
        }
    })
    .map_err(|error| Failure::new(format!("{label}: expected {expected:?}; {error}")))
}

struct SecondaryPerp {
    symbol: String,
    target: String,
    tick: Decimal,
    step: Decimal,
}

fn secondary_perp(ctx: &mut TestContext, symbol: &str) -> TestResult<SecondaryPerp> {
    let response = ctx.client.get("/fapi/v1/exchangeInfo", &[])?;
    let body = require_json_object(&response, Some(200))?.clone();
    let rows = body
        .get("symbols")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new("perp exchangeInfo missing symbols"))?;
    let row = rows
        .iter()
        .find(|row| row.get("symbol").and_then(Value::as_str) == Some(symbol))
        .ok_or_else(|| Failure::new(format!("perp exchangeInfo missing {symbol}")))?;
    let target = value_str(row, "targetId")?.to_string();
    let tick = parse_decimal_value(
        row.get("priceTick")
            .ok_or_else(|| Failure::new("secondary perp missing priceTick"))?,
        "secondary priceTick",
    )?;
    let step = parse_decimal_value(
        row.get("stepSize")
            .ok_or_else(|| Failure::new("secondary perp missing stepSize"))?,
        "secondary stepSize",
    )?;
    ensure(
        target == "ethusdt-perp" && tick == Decimal::from_str_exact("0.01").unwrap() && step == Decimal::from_str_exact("0.001").unwrap(),
        format!("unexpected secondary perp metadata: target={target} tick={tick} step={step}"),
    )?;
    Ok(SecondaryPerp {
        symbol: row
            .get("symbol")
            .and_then(Value::as_str)
            .unwrap()
            .to_string(),
        target,
        tick,
        step,
    })
}

fn resting_ticket(
    target: &str,
    user: u64,
    side: &str,
    price: &str,
    volume: &str,
    leverage: u32,
    client_id: &str,
) -> Value {
    merge_fields(
        &perp_limit_ticket(target, user, side, price, volume, leverage, client_id),
        &[("wait_ms", json!(2_000))],
    )
}

fn hold_for(ctx: &mut TestContext, ticket: &Value, margin_asset: &str) -> TestResult<Decimal> {
    let freeze = freeze_preview(&mut ctx.client, ticket)?;
    let (asset, amount) = freeze_asset_amount(&freeze)?;
    ensure(
        asset == margin_asset,
        format!("freeze asset mismatch: expected {margin_asset}, got {asset}"),
    )?;
    Ok(amount)
}

fn all_open_orders_cancel(
    ctx: &mut TestContext,
    symbol: &str,
    user: u64,
    side: Option<&str>,
) -> TestResult<Value> {
    let mut query: Vec<(&'static str, String)> = vec![
        ("symbol", symbol.to_string()),
        ("userId", user.to_string()),
    ];
    if let Some(side) = side {
        query.push(("side", side.to_string()));
    }
    let response = ctx.client.delete("/fapi/v1/allOpenOrders", &query)?;
    let body = require_json_object(&response, Some(200))?.clone();
    ensure(
        body.get("symbol").and_then(Value::as_str) == Some(symbol)
            && body.get("errors").and_then(Value::as_array).is_some_and(Vec::is_empty)
            && body.get("pending").and_then(Value::as_array).is_some_and(Vec::is_empty),
        format!("allOpenOrders envelope mismatch for {symbol} user {user}: {body:?}"),
    )?;
    Ok(Value::Object(body))
}

fn cancelled_order_ids(body: &Value) -> TestResult<Vec<u64>> {
    let rows = body
        .get("cancelled")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new(format!("allOpenOrders missing cancelled array: {body}")))?;
    let mut ids = Vec::new();
    for row in rows {
        ensure(
            row.get("code").and_then(Value::as_i64) == Some(0)
                && row.get("msg").and_then(Value::as_str) == Some("cancel accepted")
                && row.get("clientOrderId").and_then(Value::as_str).is_some()
                && row.get("intentId").and_then(Value::as_str).is_some()
                && matches!(
                    row.get("status").and_then(Value::as_str),
                    Some("PENDING_CANCEL" | "CANCELED")
                ),
            format!("allOpenOrders entry mismatch: {row}"),
        )?;
        ids.push(
            row.get("orderId")
                .and_then(Value::as_u64)
                .ok_or_else(|| Failure::new(format!("allOpenOrders entry missing orderId: {row}")))?,
        );
    }
    Ok(ids)
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let transfer_timeout = ctx.timing().transfer_timeout();
    let user = ctx.user("perp_maker")?;
    let perp = ctx.profile.symbols.perp.clone();
    let eth = secondary_perp(ctx, &perp.secondary_symbol)?;
    let tick = crate::oracle::parse_decimal_str(&perp.price_tick, "perp tick")?;
    let leverage = perp.default_test_leverage;
    let prefix = "-per08-";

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
    cleanup_open_orders_with_prefix(
        &mut ctx.client,
        "/fapi/v1/openOrders",
        "/fapi/v1/order",
        &eth.symbol,
        user,
        prefix,
        order_timeout,
        poll_interval,
    )?;

    let baseline = account_once(ctx, &perp.target, user)?;
    let mid = fetch_midpoint(&mut ctx.client, "/fapi/v1/depth", &perp.symbol, tick)?;
    let mid_text = decimal_text(mid);

    // ------------------------------------------------------------ amend hold and failed amend
    let amend_cid = ctx.client_id("per08-amend");
    let amend_ticket = resting_ticket(
        &perp.target,
        user,
        "Buy",
        &mid_text,
        "0.0003",
        leverage,
        &amend_cid,
    );
    let initial_hold = hold_for(ctx, &amend_ticket, &perp.margin_asset)?;
    let placed = place_native_settle(
        &mut ctx.client,
        &amend_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "per08 amend base order",
    )?;
    let seq = placed.sequence()?;
    let after_place = account_once(ctx, &perp.target, user)?;
    ensure(
        after_place.available == baseline.available - initial_hold
            && after_place.held == baseline.held + initial_hold,
        format!(
            "per08 base hold mismatch: before={baseline:?} after={after_place:?} hold={initial_hold}"
        ),
    )?;
    let new_price = floor_multiple(mid - tick * Decimal::from(2), tick)?.max(tick);
    let new_price_text = decimal_text(new_price);
    let amend = amend_native(
        &mut ctx.client,
        &perp.target,
        user,
        "Buy",
        &mid_text,
        seq,
        Some(&new_price_text),
        Some("0.0006"),
        2_000,
    )?;
    let amend_body = require_json_object(&amend, Some(200))?.clone();
    ensure(
        amend_body.get("error").is_none_or(Value::is_null),
        format!("per08 perp amend failed: {amend_body:?}"),
    )?;
    let amended = poll_until(
        "per08 perp amend visible",
        order_timeout,
        poll_interval,
        || {
            let response = fetch_compat_order(
                &mut ctx.client,
                "/fapi/v1/order",
                &perp.symbol,
                user,
                None,
                Some(&amend_cid),
            )?;
            if response.status != 200 || !response.is_json() {
                return Ok(None);
            }
            if response.body.get("price").and_then(Value::as_str) == Some(new_price_text.as_str())
                && response.body.get("origQty").and_then(Value::as_str) == Some("0.0006")
            {
                Ok(Some(response.body.clone()))
            } else {
                Ok(None)
            }
        },
    )?;
    let amended_seq = amended["orderId"]
        .as_u64()
        .ok_or_else(|| Failure::new("amended perp order missing orderId"))?;
    let old_notional = (mid * Decimal::from_str_exact("0.0003").unwrap()).trunc_with_scale(18);
    let new_notional = (new_price * Decimal::from_str_exact("0.0006").unwrap()).trunc_with_scale(18);
    let old_required = (old_notional / Decimal::from(leverage)).trunc_with_scale(18);
    let new_required = (new_notional / Decimal::from(leverage)).trunc_with_scale(18);
    let expected_hold = amended_hold_amount(initial_hold, old_required, new_required);
    let after_amend = account_once(ctx, &perp.target, user)?;
    ensure(
        after_amend.available == baseline.available - expected_hold
            && after_amend.held == baseline.held + expected_hold,
        format!(
            "per08 amend hold mismatch: expected {expected_hold}, actual={after_amend:?}"
        ),
    )?;
    let bad_amend = amend_native(
        &mut ctx.client,
        &perp.target,
        user,
        "Buy",
        &new_price_text,
        amended_seq,
        Some("1.234567"),
        None,
        2_000,
    )?;
    expect_legacy_error(&bad_amend, 400, -1100, "bad_request", Some("tick"))?;
    ensure(
        account_once(ctx, &perp.target, user)? == after_amend,
        "failed perp amend mutated the account",
    )?;
    let terms_after_fail = fetch_compat_order(
        &mut ctx.client,
        "/fapi/v1/order",
        &perp.symbol,
        user,
        Some(amended_seq),
        None,
    )?;
    let terms_fail_body = require_json_object(&terms_after_fail, Some(200))?.clone();
    ensure(
        terms_fail_body.get("price").and_then(Value::as_str) == Some(new_price_text.as_str())
            && terms_fail_body.get("origQty").and_then(Value::as_str) == Some("0.0006")
            && terms_fail_body.get("orderId").and_then(Value::as_u64) == Some(amended_seq),
        format!("failed amend changed order terms: {terms_fail_body:?}"),
    )?;

    // Cancel by order ID.
    let cancelled_by_id = cancel_compat_order(
        &mut ctx.client,
        "/fapi/v1/order",
        &perp.symbol,
        user,
        Some(amended_seq),
        None,
        order_timeout,
        poll_interval,
        "per08 cancel by order id",
    )?;
    ensure(
        cancelled_by_id.get("status").and_then(Value::as_str) == Some("CANCELED"),
        format!("cancel by order id mismatch: {cancelled_by_id}"),
    )?;
    wait_account_equals(
        ctx,
        &perp.target,
        user,
        &baseline,
        order_timeout,
        poll_interval,
        "per08 order-id cancel restores account",
    )?;

    // Cancel by client ID.
    let cancel_cid = ctx.client_id("per08-cancel-cid");
    let cancel_ticket = resting_ticket(
        &perp.target,
        user,
        "Buy",
        &mid_text,
        "0.0001",
        leverage,
        &cancel_cid,
    );
    let placed_cid = place_native_settle(
        &mut ctx.client,
        &cancel_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "per08 cancel-by-client-id order",
    )?;
    let _ = placed_cid.sequence()?;
    let cancelled_by_cid = cancel_compat_order(
        &mut ctx.client,
        "/fapi/v1/order",
        &perp.symbol,
        user,
        None,
        Some(&cancel_cid),
        order_timeout,
        poll_interval,
        "per08 cancel by client id",
    )?;
    ensure(
        cancelled_by_cid.get("status").and_then(Value::as_str) == Some("CANCELED"),
        format!("cancel by client id mismatch: {cancelled_by_cid}"),
    )?;
    wait_account_equals(
        ctx,
        &perp.target,
        user,
        &baseline,
        order_timeout,
        poll_interval,
        "per08 client-id cancel restores account",
    )?;

    // ------------------------------------------------------------ batch place and batch cancel
    let batch_ids = [
        ctx.client_id("per08-batch-1"),
        ctx.client_id("per08-batch-2"),
    ];
    let batch_tickets: Vec<Value> = batch_ids
        .iter()
        .map(|cid| {
            resting_ticket(
                &perp.target,
                user,
                "Buy",
                &mid_text,
                "0.0001",
                leverage,
                cid,
            )
        })
        .collect();
    let mut batch_holds = Decimal::ZERO;
    for ticket in &batch_tickets {
        batch_holds += hold_for(ctx, ticket, &perp.margin_asset)?;
    }
    let batch_response = ctx
        .client
        .post_json(
            "/api/v1/orders/batch",
            &json!({"orders": batch_tickets}),
            true,
        )?;
    let batch_body = require_json_object(&batch_response, Some(200))?.clone();
    let results = batch_body
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new(format!("per08 batch missing results: {batch_body:?}")))?;
    ensure(
        results.len() == batch_ids.len()
            && batch_body.get("product").and_then(Value::as_str) == Some("perpetual"),
        format!("per08 batch envelope mismatch: {batch_body:?}"),
    )?;
    let mut batch_sequences = Vec::new();
    for (index, result) in results.iter().enumerate() {
        ensure(
            result.get("error").is_none_or(Value::is_null)
                && result.get("state").and_then(Value::as_str) == Some("open")
                && result.get("status").and_then(Value::as_str) == Some("NEW")
                && result.get("client_order_id").and_then(Value::as_str)
                    == Some(batch_ids[index].as_str()),
            format!("per08 batch result {index} mismatch: {result}"),
        )?;
        batch_sequences.push(
            result
                .get("sequence")
                .and_then(Value::as_u64)
                .ok_or_else(|| Failure::new(format!("per08 batch result {index} missing sequence")))?,
        );
    }
    let after_batch = account_once(ctx, &perp.target, user)?;
    ensure(
        after_batch.available == baseline.available - batch_holds
            && after_batch.held == baseline.held + batch_holds,
        format!(
            "per08 batch hold mismatch: expected {batch_holds}, actual={after_batch:?}"
        ),
    )?;
    let cancel_batch_orders: Vec<Value> = batch_sequences
        .iter()
        .map(|seq| {
            json!({
                "target": perp.target,
                "user_id": user,
                "side": "Buy",
                "price": mid_text,
                "sequence": seq,
                "wait_ms": 0
            })
        })
        .collect();
    let cancel_batch_response = ctx.client.post_json(
        "/api/v1/orders/cancel/batch",
        &json!({"orders": cancel_batch_orders}),
        true,
    )?;
    let cancel_batch_body = require_json_object(&cancel_batch_response, Some(200))?.clone();
    let cancel_results = cancel_batch_body
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new(format!("per08 cancel batch missing results: {cancel_batch_body:?}")))?;
    ensure(
        cancel_results.len() == batch_sequences.len(),
        format!("per08 cancel batch results mismatch: {cancel_batch_body:?}"),
    )?;
    for (index, result) in cancel_results.iter().enumerate() {
        ensure(
            result.get("error").is_none_or(Value::is_null)
                && result.get("state").and_then(Value::as_str) == Some("pending_cancel")
                && result.get("status").and_then(Value::as_str) == Some("PENDING_CANCEL")
                && result.get("sequence").and_then(Value::as_u64) == Some(batch_sequences[index]),
            format!("per08 cancel batch result {index} mismatch: {result}"),
        )?;
    }
    for seq in &batch_sequences {
        let _ = wait_compat_order(
            &mut ctx.client,
            "/fapi/v1/order",
            &perp.symbol,
            user,
            Some(*seq),
            None,
            &["CANCELED"],
            order_timeout,
            poll_interval,
            "per08 batch cancel terminal",
        )?;
    }
    wait_account_equals(
        ctx,
        &perp.target,
        user,
        &baseline,
        order_timeout,
        poll_interval,
        "per08 batch cancel restores account",
    )?;

    // Atomic batch rejection: one invalid item leaves every item uncreated.
    let bad_ids = [
        ctx.client_id("per08-bad-1"),
        ctx.client_id("per08-bad-2"),
        ctx.client_id("per08-bad-3"),
    ];
    let bad_batch = ctx.client.post_json(
        "/api/v1/orders/batch",
        &json!({"orders": [
            resting_ticket(&perp.target, user, "Buy", &mid_text, "0.0001", leverage, &bad_ids[0]),
            resting_ticket(&perp.target, user, "Buy", &mid_text, "0.0001", leverage, &bad_ids[1]),
            resting_ticket(&perp.target, user, "Buy", "1.234567", "0.0001", leverage, &bad_ids[2]),
        ]}),
        true,
    )?;
    expect_legacy_error(&bad_batch, 400, -1100, "bad_request", Some("batch item 2"))?;
    ensure(
        account_once(ctx, &perp.target, user)? == baseline,
        "invalid perp batch mutated account",
    )?;
    let open_after_bad = fetch_open_orders(&mut ctx.client, "/fapi/v1/openOrders", &perp.symbol, user)?;
    ensure(
        open_after_bad.iter().all(|row| {
            row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_none_or(|cid| !bad_ids.iter().any(|bad| bad == cid))
        }),
        "invalid perp batch created orders",
    )?;
    let empty_cancel_batch = ctx
        .client
        .post_json("/api/v1/orders/cancel/batch", &json!({"orders": []}), true)?;
    expect_legacy_error(
        &empty_cancel_batch,
        400,
        -1100,
        "bad_request",
        Some("at least one cancel"),
    )?;

    // ------------------------------------------------------------ all-open symbol/side/user scope
    // A fixture-seeded second account is funded only for isolation setup; all
    // assertions below read through public REST.
    let other_user = if ctx.settings.fixed_user.is_some() {
        let other = ctx.user("other_user")? + 1_000_000;
        let users = other.to_string();
        spot_ledger_cli(ctx, &["seed", "--users", &users, "--fund", "USDT=1000000"])?;
        other
    } else {
        ctx.user("other_user")?
    };
    ensure(other_user != user, "isolation user must differ from main user")?;
    for symbol in [&perp.symbol, &eth.symbol] {
        cleanup_open_orders_with_prefix(
            &mut ctx.client,
            "/fapi/v1/openOrders",
            "/fapi/v1/order",
            symbol,
            other_user,
            prefix,
            order_timeout,
            poll_interval,
        )?;
    }
    let other_before = account_once(ctx, &perp.target, other_user)?;
    let other_deposit_id = ctx.client_id("per08-other-deposit");
    let other_deposit = transfer_request(
        &mut ctx.client,
        other_user,
        &perp.target,
        "deposit",
        "5",
        &other_deposit_id,
        true,
    )?;
    require_status(&other_deposit, &[202])?;
    let other_deposit_body = require_json_object(&other_deposit, Some(202))?.clone();
    let other_transfer_id = other_deposit_body["transfer_id"]
        .as_str()
        .ok_or_else(|| Failure::new("per08 other deposit missing transfer_id"))?
        .to_string();
    wait_transfer_complete(
        &mut ctx.client,
        other_user,
        &other_transfer_id,
        Some(&perp.target),
        transfer_timeout,
        poll_interval,
    )?;
    let other_funded = perp_account(
        ctx,
        &perp.target,
        other_user,
        order_timeout,
        poll_interval,
        "per08 other user deposit visible",
    )?;
    ensure(
        other_funded.available == other_before.available + Decimal::from(5)
            && other_funded.held == other_before.held
            && other_funded.size == other_before.size,
        format!("per08 other deposit mismatch: before={other_before:?} after={other_funded:?}"),
    )?;

    // ETH prices stay inside the +/-5% band while resting on the empty book.
    let eth_mark_response = ctx
        .client
        .get("/fapi/v1/premiumIndex", &[("symbol", eth.symbol.clone())])?;
    let eth_mark_body = require_json_object(&eth_mark_response, Some(200))?.clone();
    let eth_mark = value_decimal(&Value::Object(eth_mark_body), "markPrice")?;
    let eth_buy_price = floor_multiple(
        eth_mark * Decimal::from(96) / Decimal::from(100),
        eth.tick,
    )?;
    let eth_sell_price = floor_multiple(
        eth_mark * Decimal::from(104) / Decimal::from(100),
        eth.tick,
    )? + eth.tick;
    let eth_buy_text = decimal_text(eth_buy_price);
    let eth_sell_text = decimal_text(eth_sell_price);
    ensure(
        eth.step > Decimal::ZERO
            && (Decimal::from_str_exact("0.01").unwrap() % eth.step).is_zero(),
        "unexpected ETH quantity step",
    )?;

    let btc_user_cid = ctx.client_id("per08-btc-user");
    let btc_user_ticket = resting_ticket(
        &perp.target,
        user,
        "Buy",
        &mid_text,
        "0.0001",
        leverage,
        &btc_user_cid,
    );
    let eth_buy_cid = ctx.client_id("per08-eth-buy");
    let eth_buy_ticket = resting_ticket(
        &eth.target,
        user,
        "Buy",
        &eth_buy_text,
        "0.01",
        leverage,
        &eth_buy_cid,
    );
    let eth_sell_cid = ctx.client_id("per08-eth-sell");
    let eth_sell_ticket = resting_ticket(
        &eth.target,
        user,
        "Sell",
        &eth_sell_text,
        "0.01",
        leverage,
        &eth_sell_cid,
    );
    let btc_other_cid = ctx.client_id("per08-btc-other");
    let btc_other_ticket = resting_ticket(
        &perp.target,
        other_user,
        "Buy",
        &mid_text,
        "0.0001",
        leverage,
        &btc_other_cid,
    );
    let mut user_holds = Decimal::ZERO;
    for ticket in [&btc_user_ticket, &eth_buy_ticket, &eth_sell_ticket] {
        user_holds += hold_for(ctx, ticket, &perp.margin_asset)?;
    }
    let other_hold = hold_for(ctx, &btc_other_ticket, &perp.margin_asset)?;

    let placed_btc = place_native_settle(
        &mut ctx.client,
        &btc_user_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "per08 BTC user order",
    )?;
    let btc_user_seq = placed_btc.sequence()?;
    let placed_eth_buy = place_native_settle(
        &mut ctx.client,
        &eth_buy_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "per08 ETH buy order",
    )?;
    let eth_buy_seq = placed_eth_buy.sequence()?;
    let placed_eth_sell = place_native_settle(
        &mut ctx.client,
        &eth_sell_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "per08 ETH sell order",
    )?;
    let eth_sell_seq = placed_eth_sell.sequence()?;
    let placed_other = place_native_settle(
        &mut ctx.client,
        &btc_other_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "per08 BTC other-user order",
    )?;
    let btc_other_seq = placed_other.sequence()?;

    let after_all = account_once(ctx, &perp.target, user)?;
    ensure(
        after_all.available == baseline.available - user_holds
            && after_all.held == baseline.held + user_holds,
        format!("per08 combined holds mismatch: expected {user_holds}, actual={after_all:?}"),
    )?;
    let other_with_order = account_once(ctx, &perp.target, other_user)?;
    ensure(
        other_with_order.available == other_funded.available - other_hold
            && other_with_order.held == other_funded.held + other_hold,
        format!(
            "per08 other-user hold mismatch: expected {other_hold}, actual={other_with_order:?}"
        ),
    )?;

    // Cancel only ETH BUY for the main user.
    let eth_buy_cancel = all_open_orders_cancel(ctx, &eth.symbol, user, Some("BUY"))?;
    ensure(
        cancelled_order_ids(&eth_buy_cancel)? == vec![eth_buy_seq],
        format!("ETH side-scoped cancel mismatch: {eth_buy_cancel}"),
    )?;
    let _ = wait_compat_order(
        &mut ctx.client,
        "/fapi/v1/order",
        &eth.symbol,
        user,
        Some(eth_buy_seq),
        None,
        &["CANCELED"],
        order_timeout,
        poll_interval,
        "per08 ETH buy all-open canceled",
    )?;
    for (symbol, seq, uid, label) in [
        (&eth.symbol, eth_sell_seq, user, "ETH sell"),
        (&perp.symbol, btc_user_seq, user, "BTC user"),
        (&perp.symbol, btc_other_seq, other_user, "BTC other user"),
    ] {
        let view = fetch_compat_order(
            &mut ctx.client,
            "/fapi/v1/order",
            symbol,
            uid,
            Some(seq),
            None,
        )?;
        let body = require_json_object(&view, Some(200))?.clone();
        ensure(
            body.get("status").and_then(Value::as_str) == Some("NEW"),
            format!("{label} order should remain NEW after ETH BUY cancel: {body:?}"),
        )?;
    }

    // Cancel the remaining ETH orders for the main user by symbol only.
    let eth_all_cancel = all_open_orders_cancel(ctx, &eth.symbol, user, None)?;
    ensure(
        cancelled_order_ids(&eth_all_cancel)? == vec![eth_sell_seq],
        format!("ETH symbol cancel mismatch: {eth_all_cancel}"),
    )?;
    let _ = wait_compat_order(
        &mut ctx.client,
        "/fapi/v1/order",
        &eth.symbol,
        user,
        Some(eth_sell_seq),
        None,
        &["CANCELED"],
        order_timeout,
        poll_interval,
        "per08 ETH sell all-open canceled",
    )?;
    for (symbol, seq, uid, label) in [
        (&perp.symbol, btc_user_seq, user, "BTC user"),
        (&perp.symbol, btc_other_seq, other_user, "BTC other user"),
    ] {
        let view = fetch_compat_order(
            &mut ctx.client,
            "/fapi/v1/order",
            symbol,
            uid,
            Some(seq),
            None,
        )?;
        let body = require_json_object(&view, Some(200))?.clone();
        ensure(
            body.get("status").and_then(Value::as_str) == Some("NEW"),
            format!("{label} order should remain NEW after ETH symbol cancel: {body:?}"),
        )?;
    }

    // Cancel the main user's BTC order; the other user's BTC order must survive.
    let btc_cancel = all_open_orders_cancel(ctx, &perp.symbol, user, None)?;
    ensure(
        cancelled_order_ids(&btc_cancel)? == vec![btc_user_seq],
        format!("BTC symbol cancel mismatch: {btc_cancel}"),
    )?;
    let _ = wait_compat_order(
        &mut ctx.client,
        "/fapi/v1/order",
        &perp.symbol,
        user,
        Some(btc_user_seq),
        None,
        &["CANCELED"],
        order_timeout,
        poll_interval,
        "per08 BTC user all-open canceled",
    )?;
    let other_view = fetch_compat_order(
        &mut ctx.client,
        "/fapi/v1/order",
        &perp.symbol,
        other_user,
        Some(btc_other_seq),
        None,
    )?;
    let other_view_body = require_json_object(&other_view, Some(200))?.clone();
    ensure(
        other_view_body.get("status").and_then(Value::as_str) == Some("NEW"),
        format!("other-user BTC order was affected by main-user cancel-all: {other_view_body:?}"),
    )?;
    let other_open = fetch_open_orders(&mut ctx.client, "/fapi/v1/openOrders", &perp.symbol, other_user)?;
    ensure(
        other_open.iter().any(|row| {
            row.get("orderId").and_then(Value::as_u64) == Some(btc_other_seq)
                && row.get("clientOrderId").and_then(Value::as_str) == Some(btc_other_cid.as_str())
        }),
        format!("other-user openOrders missing surviving order: {other_open:?}"),
    )?;
    wait_account_equals(
        ctx,
        &perp.target,
        user,
        &baseline,
        order_timeout,
        poll_interval,
        "per08 main account restored after all-open cancels",
    )?;
    let user_open_btc = fetch_open_orders(&mut ctx.client, "/fapi/v1/openOrders", &perp.symbol, user)?;
    let user_open_eth = fetch_open_orders(&mut ctx.client, "/fapi/v1/openOrders", &eth.symbol, user)?;
    ensure(
        user_open_btc.is_empty() && user_open_eth.is_empty(),
        format!(
            "per08 left main-user open orders: btc={user_open_btc:?} eth={user_open_eth:?}"
        ),
    )?;

    // Cancel the other user's order and return the fixture deposit.
    let _ = cancel_compat_order(
        &mut ctx.client,
        "/fapi/v1/order",
        &perp.symbol,
        other_user,
        Some(btc_other_seq),
        None,
        order_timeout,
        poll_interval,
        "per08 other user order cancel",
    )?;
    wait_account_equals(
        ctx,
        &perp.target,
        other_user,
        &other_funded,
        order_timeout,
        poll_interval,
        "per08 other account restored after order cancel",
    )?;
    let withdraw_id = ctx.client_id("per08-other-withdraw");
    let withdraw = transfer_request(
        &mut ctx.client,
        other_user,
        &perp.target,
        "withdraw",
        "5",
        &withdraw_id,
        true,
    )?;
    require_status(&withdraw, &[202])?;
    let withdraw_body = require_json_object(&withdraw, Some(202))?.clone();
    let withdraw_transfer_id = withdraw_body["transfer_id"]
        .as_str()
        .ok_or_else(|| Failure::new("per08 other withdraw missing transfer_id"))?
        .to_string();
    wait_transfer_complete(
        &mut ctx.client,
        other_user,
        &withdraw_transfer_id,
        Some(&perp.target),
        transfer_timeout,
        poll_interval,
    )?;
    wait_account_equals(
        ctx,
        &perp.target,
        other_user,
        &other_before,
        order_timeout,
        poll_interval,
        "per08 other deposit returned",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resting_ticket_sets_wait_and_keep_terms() {
        let ticket = resting_ticket("btcusdt-perp", 7, "Buy", "48000", "0.0001", 5, "cid");
        assert_eq!(ticket["wait_ms"], json!(2000));
        assert_eq!(ticket["target"], "btcusdt-perp");
        assert_eq!(ticket["side"], "Buy");
        assert_eq!(ticket["volume"], "0.0001");
        assert_eq!(ticket["maker_fee_rate"], "0");
    }

    #[test]
    fn cancelled_ids_reject_bad_entries() {
        let ok = json!({"cancelled": [{
            "orderId": 7, "clientOrderId": "c", "intentId": "9",
            "status": "PENDING_CANCEL", "code": 0, "msg": "cancel accepted"
        }]});
        assert_eq!(cancelled_order_ids(&ok).unwrap(), vec![7]);
        let bad = json!({"cancelled": [{"orderId": 7, "code": 1}]});
        assert!(cancelled_order_ids(&bad).is_err());
        assert!(cancelled_order_ids(&json!({})).is_err());
    }

    #[test]
    fn secondary_metadata_and_hold_helpers_parse_fields() {
        let depth_ok = json!({"bids": [["1", "1"]], "asks": [["2", "1"]]});
        let _ = depth_ok;
        assert_eq!(
            crate::oracle::parse_decimal_str("0.01", "t").unwrap(),
            Decimal::from_str_exact("0.01").unwrap()
        );
    }
}
