// API-SPT-07: Spot cancel/amend/batch/cancelReplace/mass-cancel lifecycle.

use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::assertions::{
    Failure, TestResult, ensure, expect_legacy_error, expect_shared_error, poll_until,
    require_json_array, require_json_object, require_status,
};
use crate::flows::{amend_native, get_assets, place_native};
use crate::oracle::{
    amended_hold_amount, balance_differences, decimal_text, lock_and_reduce_free, parse_decimal_str,
};
use crate::stack::TestContext;
use crate::trading::{
    cancel_compat_order, cleanup_open_orders_with_prefix, fetch_array_value, fetch_book,
    fetch_compat_order, fetch_depth, fetch_open_orders, find_book_order_entry,
    merge_fields, place_native_settle, spot_limit_ticket, wait_compat_order,
};

pub const CASE_ID: &str = "API-SPT-07";
pub const CASE_NAME: &str = "Cancel/amend/batch/cancelReplace";
pub const SUITE: &str = "spot";
pub const DESCRIPTION: &str =
    "Batch placement/cancel bounds and validation, native amend hold deltas and rejection, symbol mass-cancel, and cancelReplace STOP_ON_FAILURE/ALLOW_FAILURE success and failure paths.";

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

fn v3_form(symbol: &str, user: u64, price: &str, cid: &str) -> Vec<(&'static str, String)> {
    vec![
        ("symbol", symbol.to_string()),
        ("side", "BUY".to_string()),
        ("type", "LIMIT".to_string()),
        ("timeInForce", "GTC".to_string()),
        ("quantity", "0.01".to_string()),
        ("price", price.to_string()),
        ("userId", user.to_string()),
        ("newClientOrderId", cid.to_string()),
        ("newOrderRespType", "RESULT".to_string()),
    ]
}

fn cancel_replace_form(
    symbol: &str,
    user: u64,
    cancel_order_id: u64,
    mode: &str,
    new_cid: &str,
    price: &str,
    qty: &str,
) -> Vec<(&'static str, String)> {
    vec![
        ("symbol", symbol.to_string()),
        ("side", "BUY".to_string()),
        ("type", "LIMIT".to_string()),
        ("timeInForce", "GTC".to_string()),
        ("quantity", qty.to_string()),
        ("price", price.to_string()),
        ("userId", user.to_string()),
        ("cancelOrderId", cancel_order_id.to_string()),
        ("cancelReplaceMode", mode.to_string()),
        ("newClientOrderId", new_cid.to_string()),
        ("newOrderRespType", "RESULT".to_string()),
        ("waitMs", "2000".to_string()),
    ]
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let user = ctx.user("spot_maker")?;
    let spot = ctx.profile.symbols.spot.clone();
    let tick = parse_decimal_str(&spot.price_tick, "spot tick")?;
    let prefix = "-spt07-";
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

    // The mass-cancel section below owns every open order for this symbol;
    // clear any pre-existing orders left by earlier fixed-user runs first.
    let _ = ctx.client.delete(
        "/api/v3/openOrders",
        &[
            ("symbol", spot.symbol.clone()),
            ("userId", user.to_string()),
        ],
    )?;
    poll_until(
        "spt07 clear pre-existing open orders",
        order_timeout,
        poll_interval,
        || {
            let open = fetch_open_orders(&mut ctx.client, "/api/v3/openOrders", &spot.symbol, user)?;
            Ok(open.is_empty().then_some(()))
        },
    )?;

    let depth = fetch_depth(&mut ctx.client, "/api/v3/depth", &spot.symbol, 5)?;
    let (bid, _ask) = depth_bid_ask(&depth)?;
    // Keep every resting order well below the live book so external quote
    // refreshes cannot fill it while the lifecycle assertions run.
    let resting_price = crate::oracle::floor_multiple(
        bid - Decimal::from_str_exact("0.05").unwrap(),
        tick,
    )?;
    ensure(resting_price > tick, "spt07 resting price too low")?;
    let price2 = crate::oracle::floor_multiple(resting_price - tick, tick)?;
    let mid_text = decimal_text(resting_price);
    let price2_text = decimal_text(price2);

    // ------------------------------------------------------------ batch place + batch cancel
    let batch_base = get_assets(&mut ctx.client, &spot.target, user)?;
    let batch_ids = [
        ctx.client_id("spt07-batch-1"),
        ctx.client_id("spt07-batch-2"),
    ];
    let orders: Vec<Value> = batch_ids
        .iter()
        .map(|cid| spot_limit_ticket(&spot.target, user, "Buy", &mid_text, "0.01", cid))
        .collect();
    let batch = ctx
        .client
        .post_json("/api/v1/orders/batch", &json!({"orders": orders}), true)?;
    let batch_body = require_json_object(&batch, Some(200))?.clone();
    let results = batch_body
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new(format!("batch response missing results: {batch_body:?}")))?;
    ensure(results.len() == 2, "batch response result count mismatch")?;
    let mut intent_ids = Vec::new();
    for result in results {
        ensure(
            result.get("error").is_none_or(Value::is_null),
            format!("batch result had error: {result}"),
        )?;
        intent_ids.push(
            result
                .get("intent_id")
                .and_then(Value::as_str)
                .ok_or_else(|| Failure::new("batch result missing intent_id"))?
                .to_string(),
        );
    }
    let sequences = poll_until(
        "batch intents bind open",
        order_timeout,
        poll_interval,
        || {
            let mut seqs = Vec::new();
            for intent_id in &intent_ids {
                let response = ctx.client.get(
                    &format!("/api/v1/orders/{intent_id}"),
                    &[("target", spot.target.clone())],
                )?;
                if response.status != 200 || !response.is_json() {
                    return Ok(None);
                }
                if response.body.get("state").and_then(Value::as_str) != Some("open") {
                    return Ok(None);
                }
                let seq = response
                    .body
                    .get("engine_sequence")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| Failure::new("batch open intent missing sequence"))?;
                seqs.push(seq);
            }
            Ok(Some(seqs))
        },
    )?;
    for (seq, cid) in sequences.iter().zip(batch_ids.iter()) {
        let response = fetch_compat_order(
            &mut ctx.client,
            "/api/v3/order",
            &spot.symbol,
            user,
            Some(*seq),
            None,
        )?;
        let body = require_json_object(&response, Some(200))?.clone();
        ensure(
            body.get("clientOrderId").and_then(Value::as_str) == Some(cid.as_str())
                && body.get("status").and_then(Value::as_str) == Some("NEW"),
            format!("batch open order mismatch: {body:?}"),
        )?;
    }
    let cancels: Vec<Value> = sequences
        .iter()
        .map(|seq| {
            json!({
                "target": spot.target,
                "user_id": user,
                "side": "Buy",
                "price": mid_text,
                "sequence": seq,
                "wait_ms": 0
            })
        })
        .collect();
    let batch_cancel = ctx.client.post_json(
        "/api/v1/orders/cancel/batch",
        &json!({"orders": cancels}),
        true,
    )?;
    let cancel_body = require_json_object(&batch_cancel, Some(200))?.clone();
    ensure(
        cancel_body
            .get("results")
            .and_then(Value::as_array)
            .is_some_and(|rows| rows.len() == 2),
        format!("batch cancel response mismatch: {cancel_body:?}"),
    )?;
    for seq in &sequences {
        let _ = wait_compat_order(
            &mut ctx.client,
            "/api/v3/order",
            &spot.symbol,
            user,
            Some(*seq),
            None,
            &["CANCELED"],
            order_timeout,
            poll_interval,
            "batch cancel terminal",
        )?;
    }
    let after_batch = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&batch_base, &after_batch);
    ensure(
        diffs.is_empty(),
        format!("batch place/cancel balance mismatch: {diffs:?}"),
    )?;

    // batch validation: one bad item leaves all items uncreated.
    let bad_ids = [
        ctx.client_id("spt07-bad-1"),
        ctx.client_id("spt07-bad-2"),
        ctx.client_id("spt07-bad-3"),
    ];
    let bad_orders = json!({"orders": [
        spot_limit_ticket(&spot.target, user, "Buy", &mid_text, "0.01", &bad_ids[0]),
        spot_limit_ticket(&spot.target, user, "Buy", &mid_text, "0.01", &bad_ids[1]),
        spot_limit_ticket(&spot.target, user, "Buy", "1.200001", "0.01", &bad_ids[2]),
    ]});
    let bad_batch = ctx
        .client
        .post_json("/api/v1/orders/batch", &bad_orders, true)?;
    expect_legacy_error(
        &bad_batch,
        400,
        -1100,
        "bad_request",
        Some("batch item 2"),
    )?;
    let after_bad = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&batch_base, &after_bad);
    ensure(
        diffs.is_empty(),
        format!("invalid batch mutated balances: {diffs:?}"),
    )?;
    let open = fetch_open_orders(&mut ctx.client, "/api/v3/openOrders", &spot.symbol, user)?;
    ensure(
        open.iter().all(|row| {
            !row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_some_and(|cid| bad_ids.iter().any(|bad| bad == cid))
        }),
        "invalid batch created orders",
    )?;
    let empty_cancel = ctx
        .client
        .post_json("/api/v1/orders/cancel/batch", &json!({"orders": []}), true)?;
    expect_legacy_error(
        &empty_cancel,
        400,
        -1100,
        "bad_request",
        Some("at least one cancel"),
    )?;
    let too_many_cancels: Vec<Value> = (0..129)
        .map(|_| {
            json!({
                "target": spot.target,
                "user_id": user,
                "side": "Buy",
                "price": mid_text,
                "sequence": 1,
                "wait_ms": 0
            })
        })
        .collect();
    let too_many = ctx.client.post_json(
        "/api/v1/orders/cancel/batch",
        &json!({"orders": too_many_cancels}),
        true,
    )?;
    expect_legacy_error(&too_many, 400, -1100, "bad_request", None)?;

    // ------------------------------------------------------------ amend success/failure/terminal
    let amend_base = get_assets(&mut ctx.client, &spot.target, user)?;
    let amend_id = ctx.client_id("spt07-amend");
    let amend_ticket = merge_fields(
        &spot_limit_ticket(&spot.target, user, "Buy", &mid_text, "0.02", &amend_id),
        &[
            ("maker_fee_rate", json!("0.001")),
            ("taker_fee_rate", json!("0.002")),
        ],
    );
    let freeze = crate::trading::freeze_preview(&mut ctx.client, &amend_ticket)?;
    let (freeze_asset, freeze_amount) = crate::trading::freeze_asset_amount(&freeze)?;
    let placed = place_native_settle(
        &mut ctx.client,
        &amend_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "amend base open",
    )?;
    let seq = placed.sequence()?;
    let amend_ok = amend_native(
        &mut ctx.client,
        &spot.target,
        user,
        "Buy",
        &mid_text,
        seq,
        Some(&price2_text),
        Some("0.01"),
        2_000,
    )?;
    let amend_ok_body = require_json_object(&amend_ok, Some(200))?.clone();
    ensure(
        amend_ok_body.get("error").is_none_or(Value::is_null),
        format!("valid amend failed: {amend_ok_body:?}"),
    )?;
    let amended = poll_until(
        "amend change visible",
        order_timeout,
        poll_interval,
        || {
            let response = fetch_compat_order(
                &mut ctx.client,
                "/api/v3/order",
                &spot.symbol,
                user,
                None,
                Some(&amend_id),
            )?;
            if response.status != 200 || !response.is_json() {
                return Ok(None);
            }
            let ok = response.body.get("price").and_then(Value::as_str)
                == Some(price2_text.as_str())
                && response.body.get("origQty").and_then(Value::as_str) == Some("0.01");
            if ok {
                Ok(Some(response.body.clone()))
            } else {
                Ok(None)
            }
        },
    )?;
    let seq2 = amended["orderId"]
        .as_u64()
        .ok_or_else(|| Failure::new("amended order missing orderId"))?;
    let old_principal = (resting_price * Decimal::from_str_exact("0.02").unwrap()).trunc_with_scale(18);
    let new_principal = (price2 * Decimal::from_str_exact("0.01").unwrap()).trunc_with_scale(18);
    let expected_hold = amended_hold_amount(freeze_amount, old_principal, new_principal);
    let expected_assets = lock_and_reduce_free(&amend_base, &freeze_asset, expected_hold);
    let after_amend = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&expected_assets, &after_amend);
    ensure(diffs.is_empty(), format!("amend hold mismatch: {diffs:?}"))?;
    let failed = amend_native(
        &mut ctx.client,
        &spot.target,
        user,
        "Buy",
        &price2_text,
        seq2,
        Some("1.200001"),
        None,
        2_000,
    )?;
    expect_legacy_error(&failed, 400, -1100, "bad_request", Some("tick"))?;
    let after_failed = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&after_amend, &after_failed);
    ensure(
        diffs.is_empty(),
        format!("failed amend mutated balances: {diffs:?}"),
    )?;
    let view = fetch_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        None,
        Some(&amend_id),
    )?;
    let view_body = require_json_object(&view, Some(200))?.clone();
    ensure(
        view_body.get("price").and_then(Value::as_str) == Some(price2_text.as_str())
            && view_body.get("origQty").and_then(Value::as_str) == Some("0.01")
            && view_body.get("orderId").and_then(Value::as_u64) == Some(seq2),
        format!("failed amend changed terms: {view_body:?}"),
    )?;
    let _ = cancel_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(seq2),
        None,
        order_timeout,
        poll_interval,
        "amend cancel",
    )?;
    let after_cancel = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&amend_base, &after_cancel);
    ensure(
        diffs.is_empty(),
        format!("amend cancel release mismatch: {diffs:?}"),
    )?;
    let terminal_amend = amend_native(
        &mut ctx.client,
        &spot.target,
        user,
        "Buy",
        &price2_text,
        seq2,
        Some(&mid_text),
        None,
        2_000,
    )?;
    expect_legacy_error(
        &terminal_amend,
        409,
        -1000,
        "order_terminal",
        None,
    )?;

    // ------------------------------------------------------------ mass cancel
    let mass_base = get_assets(&mut ctx.client, &spot.target, user)?;
    let mut mass_ids = Vec::new();
    let mut mass_seqs = Vec::new();
    for slot in 1..=2 {
        let cid = ctx.client_id(&format!("spt07-mass-{slot}"));
        let placed = place_native_settle(
            &mut ctx.client,
            &spot_limit_ticket(&spot.target, user, "Buy", &mid_text, "0.01", &cid),
            &["open"],
            order_timeout,
            poll_interval,
            "mass order open",
        )?;
        mass_ids.push(cid);
        mass_seqs.push(placed.sequence()?);
    }
    let mass = ctx.client.delete(
        "/api/v3/openOrders",
        &[
            ("symbol", spot.symbol.clone()),
            ("userId", user.to_string()),
        ],
    )?;
    let mass_body = require_json_object(&mass, Some(200))?.clone();
    for key in ["cancelled", "pending", "errors"] {
        ensure(
            mass_body.get(key).is_some_and(Value::is_array),
            format!("mass cancel missing {key}: {mass_body:?}"),
        )?;
    }
    let listed: Vec<u64> = ["cancelled", "pending"]
        .iter()
        .flat_map(|key| {
            mass_body[*key]
                .as_array()
                .map(|rows| {
                    rows.iter()
                        .filter_map(|row| row.get("orderId").and_then(Value::as_u64))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
        .collect();
    for seq in &mass_seqs {
        ensure(
            listed.contains(seq),
            format!("mass cancel omitted order {seq}: {mass_body:?}"),
        )?;
        let _ = wait_compat_order(
            &mut ctx.client,
            "/api/v3/order",
            &spot.symbol,
            user,
            Some(*seq),
            None,
            &["CANCELED"],
            order_timeout,
            poll_interval,
            "mass cancel terminal",
        )?;
    }
    let after_mass = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&mass_base, &after_mass);
    ensure(
        diffs.is_empty(),
        format!("mass cancel balance mismatch: {diffs:?}"),
    )?;
    let missing_symbol = ctx
        .client
        .delete("/api/v3/openOrders", &[("userId", user.to_string())])?;
    expect_shared_error(&missing_symbol, 400, -1102, "missing_parameter", None)?;
    let _ = mass_ids;

    // ------------------------------------------------------------ cancelReplace paths
    let cr_base = get_assets(&mut ctx.client, &spot.target, user)?;
    let cr0 = ctx.client_id("spt07-cr0");
    let base = ctx
        .client
        .post_form("/api/v3/order", &v3_form(&spot.symbol, user, &mid_text, &cr0))?;
    let base_body = require_json_object(&base, Some(200))?.clone();
    let base_id = base_body["orderId"]
        .as_u64()
        .ok_or_else(|| Failure::new("cr base missing orderId"))?;
    let cr1 = ctx.client_id("spt07-cr1");
    let replaced = ctx.client.post_form(
        "/api/v3/order/cancelReplace",
        &cancel_replace_form(
            &spot.symbol,
            user,
            base_id,
            "STOP_ON_FAILURE",
            &cr1,
            &price2_text,
            "0.02",
        ),
    )?;
    let replaced_body = require_json_object(&replaced, Some(200))?.clone();
    ensure(
        replaced_body.get("status").and_then(Value::as_str) == Some("NEW")
            && replaced_body.get("origQty").and_then(Value::as_str) == Some("0.02")
            && replaced_body.get("price").and_then(Value::as_str) == Some(price2_text.as_str())
            && replaced_body.get("clientOrderId").and_then(Value::as_str) == Some(cr1.as_str()),
        format!("cancelReplace success mismatch: {replaced_body:?}"),
    )?;
    let new_id = replaced_body["orderId"]
        .as_u64()
        .ok_or_else(|| Failure::new("cancelReplace missing orderId"))?;
    let old_view = wait_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(base_id),
        None,
        &["CANCELED"],
        order_timeout,
        poll_interval,
        "cancelReplace old canceled",
    )?;
    ensure(
        old_view.get("status").and_then(Value::as_str) == Some("CANCELED"),
        "cancelReplace old order not canceled",
    )?;
    let new_open = fetch_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(new_id),
        None,
    )?;
    let new_open_body = require_json_object(&new_open, Some(200))?.clone();
    ensure(
        new_open_body.get("status").and_then(Value::as_str) == Some("NEW"),
        "cancelReplace new order not NEW",
    )?;
    let _ = cancel_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(new_id),
        None,
        order_timeout,
        poll_interval,
        "cancelReplace new cancel",
    )?;
    let after_cr = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&cr_base, &after_cr);
    ensure(
        diffs.is_empty(),
        format!("cancelReplace success balance mismatch: {diffs:?}"),
    )?;

    let unknown_cr_id = ctx.client_id("spt07-cr-unknown");
    let stop_unknown = ctx.client.post_form(
        "/api/v3/order/cancelReplace",
        &cancel_replace_form(
            &spot.symbol,
            user,
            999_999_999,
            "STOP_ON_FAILURE",
            &unknown_cr_id,
            &price2_text,
            "0.01",
        ),
    )?;
    expect_shared_error(&stop_unknown, 400, -2011, "order_not_found", None)?;
    let missing_new = fetch_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        None,
        Some(&unknown_cr_id),
    )?;
    expect_shared_error(&missing_new, 400, -2011, "order_not_found", None)?;

    let allow_id = ctx.client_id("spt07-cr-allow");
    let allow_unknown = ctx.client.post_form(
        "/api/v3/order/cancelReplace",
        &cancel_replace_form(
            &spot.symbol,
            user,
            999_999_999,
            "ALLOW_FAILURE",
            &allow_id,
            &price2_text,
            "0.01",
        ),
    )?;
    let allow_body = require_json_object(&allow_unknown, Some(200))?.clone();
    let allow_seq = allow_body["orderId"]
        .as_u64()
        .ok_or_else(|| Failure::new("ALLOW_FAILURE replacement missing orderId"))?;
    ensure(
        allow_body.get("clientOrderId").and_then(Value::as_str) == Some(allow_id.as_str()),
        format!("ALLOW_FAILURE replacement mismatch: {allow_body:?}"),
    )?;
    let _ = cancel_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(allow_seq),
        None,
        order_timeout,
        poll_interval,
        "ALLOW_FAILURE replacement cancel",
    )?;

    // Valid cancel with an invalid replacement: cancel succeeds, replacement is rejected.
    let bad_rep_base = ctx
        .client
        .post_form("/api/v3/order", &v3_form(&spot.symbol, user, &mid_text, &ctx.client_id("spt07-cr-bad0")))?;
    let bad_rep_body = require_json_object(&bad_rep_base, Some(200))?.clone();
    let bad_rep_id = bad_rep_body["orderId"]
        .as_u64()
        .ok_or_else(|| Failure::new("bad replacement base missing orderId"))?;
    let bad_rep = ctx.client.post_form(
        "/api/v3/order/cancelReplace",
        &cancel_replace_form(
            &spot.symbol,
            user,
            bad_rep_id,
            "ALLOW_FAILURE",
            &ctx.client_id("spt07-cr-bad1"),
            "1.200001",
            "0.01",
        ),
    )?;
    expect_shared_error(&bad_rep, 400, -1100, "bad_request", Some("tick"))?;
    let bad_old = wait_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        Some(bad_rep_id),
        None,
        &["CANCELED"],
        order_timeout,
        poll_interval,
        "ALLOW_FAILURE bad replacement canceled old",
    )?;
    ensure(
        bad_old.get("status").and_then(Value::as_str) == Some("CANCELED"),
        "ALLOW_FAILURE bad replacement did not cancel old order",
    )?;
    let after_bad_cr = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&cr_base, &after_bad_cr);
    ensure(
        diffs.is_empty(),
        format!("cancelReplace failure balance mismatch: {diffs:?}"),
    )?;
    let bad_mode = ctx.client.post_form(
        "/api/v3/order/cancelReplace",
        &cancel_replace_form(
            &spot.symbol,
            user,
            999_999_999,
            "BOGUS",
            &ctx.client_id("spt07-cr-mode"),
            &price2_text,
            "0.01",
        ),
    )?;
    expect_shared_error(
        &bad_mode,
        400,
        -1100,
        "bad_request",
        Some("cancelReplaceMode"),
    )?;

    let open = fetch_open_orders(&mut ctx.client, "/api/v3/openOrders", &spot.symbol, user)?;
    ensure(
        open.iter().all(|row| {
            !row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_some_and(|cid| cid.contains(prefix))
        }),
        "SPT-07 left open orders",
    )?;
    let _ = fetch_book;
    let _ = fetch_array_value;
    let _ = find_book_order_entry;
    let _ = require_json_array;
    let _ = require_status;
    let _ = place_native;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(text: &str) -> Decimal {
        Decimal::from_str_exact(text).unwrap()
    }

    #[test]
    fn depth_helper_reads_best_bid_and_ask() {
        let depth = json!({"bids": [["1.2", "1"]], "asks": [["1.3", "1"]]});
        let (bid, ask) = depth_bid_ask(&depth).unwrap();
        assert_eq!(bid, dec("1.2"));
        assert_eq!(ask, dec("1.3"));
        assert!(depth_bid_ask(&json!({"bids": []})).is_err());
    }

    #[test]
    fn form_builders_contain_expected_fields() {
        let form = v3_form("GBPUSD", 7, "1.2", "cid");
        assert!(form.contains(&("newClientOrderId", "cid".to_string())));
        let cr = cancel_replace_form("GBPUSD", 7, 9, "ALLOW_FAILURE", "new", "1.3", "0.02");
        assert!(cr.contains(&("cancelReplaceMode", "ALLOW_FAILURE".to_string())));
        assert!(cr.contains(&("waitMs", "2000".to_string())));
    }
}
