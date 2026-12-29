// API-X-04: Large and parallel request behavior.

use std::sync::{Arc, Barrier};
use std::time::Duration;

use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::assertions::{
    Failure, TestResult, ensure, poll_until, require_json_array, require_json_object,
};
use crate::client::Client;
use crate::fixtures::isolation_user;
use crate::flows::{
    amend_native, cancel_native, get_assets, place_native,
};
use crate::oracle::{
    balance_differences, decimal_text, floor_multiple, lock_and_reduce_free, parse_decimal_str,
};
use crate::stack::TestContext;
use crate::trading::{
    cancel_compat_order, cleanup_open_orders_with_prefix, fetch_compat_order, fetch_depth,
    fetch_open_orders, freeze_asset_amount, freeze_preview, merge_fields, place_native_settle,
    spot_limit_ticket,
};

pub const CASE_ID: &str = "API-X-04";
pub const CASE_NAME: &str = "Large/parallel request behavior";
pub const SUITE: &str = "cross_product";
pub const DESCRIPTION: &str =
    "Concurrent duplicate native client keys return one intent with one order/hold; simultaneous cancel/amend converges to one deterministic readable state with no duplicate active order and exact balance restoration; concurrent duplicate batch submissions keep single-effect orders; a parallel near-limit weight burst with a unique API key stays below 429 with monotonic used-weight headers and stable public reads.";

const CLIENT_THREADS: usize = 8;
const BATCH_THREADS: usize = 4;
const BURST_THREADS: usize = 8;
const BURST_PER_THREAD: usize = 25;

fn spot_rest_ticket(
    target: &str,
    user: u64,
    price: &str,
    volume: &str,
    cid: &str,
) -> Value {
    merge_fields(
        &spot_limit_ticket(target, user, "Buy", price, volume, cid),
        &[("wait_ms", json!(0))],
    )
}

fn status_and_body(response: &crate::client::Response) -> (u16, Value) {
    (response.status, response.body.clone())
}

fn spawn_parallel<T, F>(
    base_url: &str,
    timeout: Duration,
    count: usize,
    work: F,
) -> TestResult<Vec<T>>
where
    T: Send + 'static,
    F: Fn(usize, &mut Client) -> Result<T, String> + Send + Sync + 'static,
{
    let barrier = Arc::new(Barrier::new(count));
    let work = Arc::new(work);
    let mut handles = Vec::with_capacity(count);
    for index in 0..count {
        let barrier = barrier.clone();
        let work = work.clone();
        let base_url = base_url.to_string();
        handles.push(std::thread::spawn(move || -> Result<T, String> {
            let mut client = Client::new(&base_url, timeout).map_err(|e| e.to_string())?;
            barrier.wait();
            work(index, &mut client)
        }));
    }
    let mut results = Vec::with_capacity(count);
    for handle in handles {
        match handle.join() {
            Ok(Ok(value)) => results.push(value),
            Ok(Err(error)) => return Err(Failure::new(format!("parallel worker failed: {error}"))),
            Err(_) => return Err(Failure::new("parallel worker panicked")),
        }
    }
    Ok(results)
}

fn intent_id_from(body: &Value) -> TestResult<String> {
    body.get("intent_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .ok_or_else(|| Failure::new(format!("response missing intent_id: {body}")))
}

fn is_last_price(price: Decimal, last: Decimal) -> bool {
    price == last
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let user = isolation_user(ctx, &[("GBP", "100000"), ("USD", "1000000")])?;
    let spot = ctx.profile.symbols.spot.clone();
    let tick = parse_decimal_str(&spot.price_tick, "spot tick")?;
    let prefix = "-x04-";
    let base_url = ctx.settings.base_url.clone();
    let client_timeout = ctx.settings.timeout;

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
    let baseline = get_assets(&mut ctx.client, &spot.target, user)?;
    let depth = fetch_depth(&mut ctx.client, "/api/v3/depth", &spot.symbol, 5)?;
    let best_bid = depth
        .get("bids")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get(0))
        .ok_or_else(|| Failure::new("x04 depth missing best bid"))?;
    let best_bid = crate::oracle::parse_decimal_value(best_bid, "x04 best bid")?;
    let resting_price = floor_multiple(best_bid - Decimal::from_str_exact("0.05").unwrap(), tick)?;
    ensure(resting_price > Decimal::ZERO, "x04 resting price not positive")?;
    let resting_text = decimal_text(resting_price);

    // ------------------------------------------------------------ concurrent duplicate client key
    let dup_cid = ctx.client_id("x04-dup-key");
    let dup_ticket = spot_rest_ticket(&spot.target, user, &resting_text, "0.01", &dup_cid);
    let freeze = freeze_preview(&mut ctx.client, &dup_ticket)?;
    let (freeze_asset, freeze_amount) = freeze_asset_amount(&freeze)?;
    let ticket_for_threads = dup_ticket.clone();
    let results = spawn_parallel(
        &base_url,
        client_timeout,
        CLIENT_THREADS,
        move |_, client| {
            let response = client
                .post_json("/api/v1/orders", &ticket_for_threads, true)
                .map_err(|e| e.to_string())?;
            Ok(status_and_body(&response))
        },
    )?;
    let mut intent_ids = Vec::new();
    for (status, body) in &results {
        ensure(
            matches!(*status, 200 | 202),
            format!("x04 concurrent duplicate status {status} body={body}"),
        )?;
        ensure(
            body.get("error").is_none_or(Value::is_null),
            format!("x04 concurrent duplicate returned error: {body}"),
        )?;
        intent_ids.push(intent_id_from(body)?);
    }
    let first_intent = intent_ids[0].clone();
    ensure(
        intent_ids.iter().all(|id| id == &first_intent),
        format!("x04 concurrent duplicate keys produced different intents: {intent_ids:?}"),
    )?;
    poll_until(
        "x04 duplicate key converges to one open order",
        order_timeout,
        poll_interval,
        || {
            let open = fetch_open_orders(&mut ctx.client, "/api/v3/openOrders", &spot.symbol, user)?;
            let count = open
                .iter()
                .filter(|row| row.get("clientOrderId").and_then(Value::as_str) == Some(dup_cid.as_str()))
                .count();
            Ok((count == 1).then_some(()))
        },
    )?;
    poll_until(
        "x04 duplicate key appears once in history",
        order_timeout,
        poll_interval,
        || {
            let response = ctx.client.get(
                "/api/v3/allOrders",
                &[
                    ("symbol", spot.symbol.clone()),
                    ("userId", user.to_string()),
                    ("limit", "200".into()),
                ],
            )?;
            let rows = require_json_array(&response, Some(200))?;
            let count = rows
                .iter()
                .filter(|row| row.get("clientOrderId").and_then(Value::as_str) == Some(dup_cid.as_str()))
                .count();
            Ok((count == 1).then_some(()))
        },
    )?;
    let expected_hold = lock_and_reduce_free(&baseline, &freeze_asset, freeze_amount);
    poll_until(
        "x04 duplicate key reserves one hold",
        order_timeout,
        poll_interval,
        || {
            let assets = get_assets(&mut ctx.client, &spot.target, user)?;
            Ok(balance_differences(&expected_hold, &assets).is_empty().then_some(()))
        },
    )?;
    let _ = cancel_compat_order(
        &mut ctx.client,
        "/api/v3/order",
        &spot.symbol,
        user,
        None,
        Some(&dup_cid),
        order_timeout,
        poll_interval,
        "x04 duplicate key cancel",
    )?;
    poll_until(
        "x04 duplicate cancel restores baseline",
        order_timeout,
        poll_interval,
        || {
            let open = fetch_open_orders(&mut ctx.client, "/api/v3/openOrders", &spot.symbol, user)?;
            let still_open = open
                .iter()
                .any(|row| row.get("clientOrderId").and_then(Value::as_str) == Some(dup_cid.as_str()));
            let assets = get_assets(&mut ctx.client, &spot.target, user)?;
            Ok((!still_open && balance_differences(&baseline, &assets).is_empty()).then_some(()))
        },
    )?;

    // ------------------------------------------------------------ simultaneous cancel/amend race
    let race_cid = ctx.client_id("x04-cancel-amend-race");
    let race_ticket = spot_rest_ticket(&spot.target, user, &resting_text, "0.02", &race_cid);
    let placed = place_native_settle(
        &mut ctx.client,
        &race_ticket,
        &["open"],
        order_timeout,
        poll_interval,
        "x04 race base open",
    )?;
    let race_seq = placed.sequence()?;
    let amend_price = floor_multiple(resting_price - tick * Decimal::from(100), tick)?;
    ensure(
        amend_price > Decimal::ZERO && amend_price != resting_price,
        "x04 race amend price invalid",
    )?;
    let amend_text = decimal_text(amend_price);
    let base_url_clone = base_url.clone();
    let race_barrier = Arc::new(Barrier::new(2));
    let cancel_barrier = race_barrier.clone();
    let cancel_target = spot.target.clone();
    let cancel_price = resting_text.clone();
    let cancel_handle = std::thread::spawn(move || -> Result<(u16, Value), String> {
        let mut client = Client::new(&base_url_clone, client_timeout).map_err(|e| e.to_string())?;
        cancel_barrier.wait();
        let response = cancel_native(
            &mut client,
            &cancel_target,
            user,
            "Buy",
            &cancel_price,
            race_seq,
            0,
        )
        .map_err(|e| e.to_string())?;
        Ok(status_and_body(&response))
    });
    let base_url_clone2 = base_url.clone();
    let amend_target = spot.target.clone();
    let amend_old_price = resting_text.clone();
    let amend_handle = std::thread::spawn(move || -> Result<(u16, Value), String> {
        let mut client = Client::new(&base_url_clone2, client_timeout).map_err(|e| e.to_string())?;
        race_barrier.wait();
        let response = amend_native(
            &mut client,
            &amend_target,
            user,
            "Buy",
            &amend_old_price,
            race_seq,
            Some(&amend_text),
            None,
            0,
        )
        .map_err(|e| e.to_string())?;
        Ok(status_and_body(&response))
    });
    let cancel_result = cancel_handle
        .join()
        .map_err(|_| Failure::new("x04 cancel race thread panicked"))?
        .map_err(Failure::new)?;
    let amend_result = amend_handle
        .join()
        .map_err(|_| Failure::new("x04 amend race thread panicked"))?
        .map_err(Failure::new)?;
    ensure(
        matches!(cancel_result.0, 200 | 202 | 404 | 409)
            && matches!(amend_result.0, 200 | 202 | 404 | 409),
        format!(
            "x04 cancel/amend race unexpected statuses: cancel={} amend={}",
            cancel_result.0, amend_result.0
        ),
    )?;
    ensure(
        matches!(cancel_result.0, 200 | 202) || matches!(amend_result.0, 200 | 202),
        format!(
            "x04 cancel/amend race had no accepted winner: cancel={:?} amend={:?}",
            cancel_result, amend_result
        ),
    )?;
    let race_final = poll_until(
        "x04 cancel/amend race terminal read",
        order_timeout,
        poll_interval,
        || {
            let response = fetch_compat_order(
                &mut ctx.client,
                "/api/v3/order",
                &spot.symbol,
                user,
                None,
                Some(&race_cid),
            )?;
            if response.status == 200 && response.is_json() {
                let body = response.body;
                let status = body.get("status").and_then(Value::as_str).unwrap_or("");
                if matches!(status, "NEW" | "CANCELED") {
                    return Ok(Some(body));
                }
            }
            Ok(None)
        },
    )?;
    let race_final_status = race_final
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("");
    let race_final_price = crate::flows::value_decimal(&race_final, "price")?;
    if race_final_status == "NEW" {
        ensure(
            is_last_price(race_final_price, amend_price),
            format!("x04 race NEW order must carry amended price: {race_final}"),
        )?;
        let open = fetch_open_orders(&mut ctx.client, "/api/v3/openOrders", &spot.symbol, user)?;
        let race_open: Vec<&Value> = open
            .iter()
            .filter(|row| row.get("clientOrderId").and_then(Value::as_str) == Some(race_cid.as_str()))
            .collect();
        ensure(
            race_open.len() == 1,
            format!("x04 race left {} active orders", race_open.len()),
        )?;
    } else {
        let open = fetch_open_orders(&mut ctx.client, "/api/v3/openOrders", &spot.symbol, user)?;
        ensure(
            open.iter().all(|row| {
                row.get("clientOrderId").and_then(Value::as_str) != Some(race_cid.as_str())
            }),
            "x04 race CANCELED order still appears open",
        )?;
    }
    for _ in 0..3 {
        let read = fetch_compat_order(
            &mut ctx.client,
            "/api/v3/order",
            &spot.symbol,
            user,
            None,
            Some(&race_cid),
        )?;
        let body = Value::Object(require_json_object(&read, Some(200))?.clone());
        ensure(
            body.get("status") == race_final.get("status")
                && body.get("orderId") == race_final.get("orderId")
                && body.get("price") == race_final.get("price"),
            format!("x04 race read was not deterministic: {body} vs {race_final}"),
        )?;
    }
    if race_final_status == "NEW" {
        let final_id = race_final
            .get("orderId")
            .and_then(Value::as_u64)
            .ok_or_else(|| Failure::new("x04 race final missing orderId"))?;
        let _ = cancel_compat_order(
            &mut ctx.client,
            "/api/v3/order",
            &spot.symbol,
            user,
            Some(final_id),
            None,
            order_timeout,
            poll_interval,
            "x04 race cleanup cancel",
        )?;
    }
    poll_until(
        "x04 race balances restored",
        order_timeout,
        poll_interval,
        || {
            let assets = get_assets(&mut ctx.client, &spot.target, user)?;
            Ok(balance_differences(&baseline, &assets).is_empty().then_some(()))
        },
    )?;

    // ------------------------------------------------------------ concurrent duplicate batch races
    let batch_a = ctx.client_id("x04-batch-a");
    let batch_b = ctx.client_id("x04-batch-b");
    let batch_payload = json!({
        "orders": [
            spot_rest_ticket(&spot.target, user, &resting_text, "0.01", &batch_a),
            spot_rest_ticket(&spot.target, user, &resting_text, "0.01", &batch_b),
        ]
    });
    let batch_for_threads = batch_payload.clone();
    let batch_results = spawn_parallel(
        &base_url,
        client_timeout,
        BATCH_THREADS,
        move |_, client| {
            let response = client
                .post_json("/api/v1/orders/batch", &batch_for_threads, true)
                .map_err(|e| e.to_string())?;
            Ok(status_and_body(&response))
        },
    )?;
    ensure(
        batch_results.len() == BATCH_THREADS,
        "x04 batch race result count mismatch",
    )?;
    for (status, body) in &batch_results {
        ensure(
            matches!(*status, 200 | 202 | 409),
            format!("x04 batch race unexpected status {status} body={body}"),
        )?;
        ensure(
            body.is_object(),
            format!("x04 batch race non-object body: {body}"),
        )?;
    }
    poll_until(
        "x04 batch race converges to one open order per client id",
        order_timeout,
        poll_interval,
        || {
            let open = fetch_open_orders(&mut ctx.client, "/api/v3/openOrders", &spot.symbol, user)?;
            let counts_ok = [&batch_a, &batch_b].iter().all(|cid| {
                open.iter()
                    .filter(|row| row.get("clientOrderId").and_then(Value::as_str) == Some(cid.as_str()))
                    .count()
                    == 1
            });
            Ok(counts_ok.then_some(()))
        },
    )?;
    poll_until(
        "x04 batch race history single-effect",
        order_timeout,
        poll_interval,
        || {
            let response = ctx.client.get(
                "/api/v3/allOrders",
                &[
                    ("symbol", spot.symbol.clone()),
                    ("userId", user.to_string()),
                    ("limit", "200".into()),
                ],
            )?;
            let rows = require_json_array(&response, Some(200))?;
            let counts_ok = [&batch_a, &batch_b].iter().all(|cid| {
                rows.iter()
                    .filter(|row| row.get("clientOrderId").and_then(Value::as_str) == Some(cid.as_str()))
                    .count()
                    == 1
            });
            Ok(counts_ok.then_some(()))
        },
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
    poll_until(
        "x04 batch cleanup restores baseline",
        order_timeout,
        poll_interval,
        || {
            let assets = get_assets(&mut ctx.client, &spot.target, user)?;
            Ok(balance_differences(&baseline, &assets).is_empty().then_some(()))
        },
    )?;

    // ------------------------------------------------------------ parallel near-limit weight burst
    let weight_key = ctx.client_id("x04-weight-key");
    let weight_limit = ctx.profile.rate_limits.weight_limit_1m;
    let probe_weight = ctx.profile.rate_limits.weight_probe_weight.max(1);
    let burst_total = (BURST_THREADS * BURST_PER_THREAD) as u64;
    ensure(
        burst_total * probe_weight < weight_limit,
        "x04 burst must stay under the weight limit",
    )?;
    let endpoint = ctx.profile.rate_limits.weight_probe_endpoint.clone();
    let key_for_threads = weight_key.clone();
    let endpoint_for_threads = endpoint.clone();
    let burst = spawn_parallel(
        &base_url,
        client_timeout,
        BURST_THREADS,
        move |_, client| {
            let headers = [("X-MBX-APIKEY", key_for_threads.clone())];
            let mut statuses = Vec::with_capacity(BURST_PER_THREAD);
            let mut weights = Vec::with_capacity(BURST_PER_THREAD);
            for _ in 0..BURST_PER_THREAD {
                let response = client
                    .get_headers(&endpoint_for_threads, &[], &headers)
                    .map_err(|e| e.to_string())?;
                let weight = response
                    .header("x-mbx-used-weight-1m")
                    .and_then(|value| value.parse::<u64>().ok())
                    .unwrap_or(0);
                statuses.push(response.status);
                weights.push(weight);
            }
            Ok((statuses, weights))
        },
    )?;
    let mut max_weight = 0u64;
    for (statuses, weights) in &burst {
        ensure(
            statuses.iter().all(|status| *status == 200),
            format!("x04 near-limit burst had non-200 statuses: {statuses:?}"),
        )?;
        ensure(
            weights.iter().all(|weight| *weight > 0 && *weight <= weight_limit),
            format!("x04 near-limit burst weight out of range: {weights:?} limit={weight_limit}")
        )?;
        max_weight = max_weight.max(weights.iter().copied().max().unwrap_or(0));
    }
    ensure(
        max_weight >= burst_total * probe_weight,
        format!("x04 burst max weight {max_weight} below expected {}", burst_total * probe_weight),
    )?;
    let followup = ctx.client.get_headers(
        &endpoint,
        &[],
        &[("X-MBX-APIKEY", weight_key)],
    )?;
    ensure(
        followup.status == 200,
        format!("x04 post-burst followup failed: {}", followup.summary()),
    )?;
    let followup_weight = followup
        .header("x-mbx-used-weight-1m")
        .and_then(|value| value.parse::<u64>().ok())
        .ok_or_else(|| Failure::new("x04 followup missing used-weight header"))?;
    ensure(
        followup_weight > max_weight && followup_weight <= weight_limit,
        format!("x04 followup weight {followup_weight} not above burst max {max_weight}"),
    )?;
    let final_assets = get_assets(&mut ctx.client, &spot.target, user)?;
    let diffs = balance_differences(&baseline, &final_assets);
    ensure(
        diffs.is_empty(),
        format!("x04 read burst mutated spot balances: {diffs:?}"),
    )?;
    let _ = require_json_object;
    let _ = place_native;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pure_helpers_extract_intent_and_compare_price() {
        assert_eq!(
            intent_id_from(&json!({"intent_id": "abc"})).unwrap(),
            "abc"
        );
        assert!(intent_id_from(&json!({"intent_id": ""})).is_err());
        assert!(intent_id_from(&json!({})).is_err());
        assert!(is_last_price(
            Decimal::from_str_exact("1.23").unwrap(),
            Decimal::from_str_exact("1.23").unwrap()
        ));
        assert!(!is_last_price(
            Decimal::from_str_exact("1.23").unwrap(),
            Decimal::from_str_exact("1.24").unwrap()
        ));
    }
}
