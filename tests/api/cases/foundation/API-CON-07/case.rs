// API-CON-07: intent status polling, pending observations and convergence.

use serde_json::{json, Value};

use crate::assertions::{
    ensure, extract_lifecycle_state, poll_until_state, require_json_array, require_json_object,
    require_status, TestResult,
};
use crate::flows::{cancel_native, place_native, value_str};
use crate::stack::TestContext;

pub const CASE_ID: &str = "API-CON-07";
pub const CASE_NAME: &str = "Intent status and ambiguous outcome handling";
pub const SUITE: &str = "foundation";
pub const DESCRIPTION: &str =
    "202 status URL polling never treats pending as rejection, original intents stay queryable, retries while pending stay single-intent and cancel/repeat converges.";

fn spot_payload(user: u64, client_order_id: &str, wait_ms: u64) -> Value {
    json!({
        "target": "gbpusd",
        "user_id": user,
        "side": "Buy",
        "type": "Limit",
        "tif": "GTC",
        "price": "1.2",
        "volume": "0.01",
        "volume_unit": "base",
        "maker_fee_rate": "0",
        "taker_fee_rate": "0",
        "client_order_id": client_order_id,
        "wait_ms": wait_ms,
    })
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let user = ctx.user("intent")?;
    let spot_symbol = ctx.profile.symbols.spot.symbol.clone();
    let spot_target = ctx.profile.symbols.spot.target.clone();

    // ------------------------------------------------------------ 202 pending intent and retry
    let client_id = ctx.client_id("con07-order");
    let payload = spot_payload(user, &client_id, 0);
    let place = place_native(&mut ctx.client, &payload)?;
    let place_body = require_json_object(&place, Some(202))?.clone();
    let place_value = Value::Object(place_body.clone());
    ensure(
        value_str(&place_value, "state")? == "pending_submit"
            && value_str(&place_value, "status")? == "PENDING_NEW",
        format!("202 pending shape mismatch: {place_body:?}"),
    )?;
    let intent_id = value_str(&place_value, "intent_id")?.to_string();
    let status_url = value_str(&place_value, "status_url")?.to_string();
    ensure(
        status_url.contains(&intent_id),
        "status_url must reference the durable intent_id",
    )?;
    ensure(
        place_body.get("engine_sequence").is_none_or(Value::is_null),
        "fresh 202 intent should not have an engine sequence yet",
    )?;

    // A retry while pending/open must not create a second intent.
    let retry = place_native(&mut ctx.client, &payload)?;
    require_status(&retry, &[200, 202])?;
    let retry_body = require_json_object(&retry, None)?.clone();
    ensure(
        retry_body.get("intent_id").and_then(Value::as_str) == Some(intent_id.as_str()),
        format!("retry returned a different intent: {retry_body:?}"),
    )?;

    // The very first status read can legitimately be pending; it must never be REJECTED.
    let first_poll_response = ctx.client.get(&status_url, &[])?;
    let first_poll = require_json_object(&first_poll_response, Some(200))?.clone();
    let first_state = extract_lifecycle_state(&Value::Object(first_poll.clone()))
        .ok_or_else(|| crate::assertions::Failure::new("status view missing lifecycle state"))?;
    ensure(
        matches!(
            first_state.as_str(),
            "pending_submit" | "open" | "filled" | "partially_filled"
        ),
        format!("first status poll had unexpected state {first_state:?}"),
    )?;
    ensure(
        first_poll.get("status").and_then(Value::as_str) != Some("REJECTED"),
        "pending/timeout must not be reported as REJECTED",
    )?;

    let opened = poll_until_state(
        &mut ctx.client,
        &status_url,
        &["open", "filled"],
        order_timeout,
        poll_interval,
        "intent open",
    )?;
    let sequence = opened["engine_sequence"]
        .as_u64()
        .ok_or_else(|| crate::assertions::Failure::new("intent missing engine sequence after open"))?;
    let direct_view = ctx.client.get(
        &format!("/api/v1/orders/{intent_id}"),
        &[("target", spot_target.clone())],
    )?;
    let direct_body = require_json_object(&direct_view, Some(200))?.clone();
    ensure(
        direct_body.get("client_order_id").and_then(Value::as_str) == Some(client_id.as_str())
            && direct_body.get("engine_sequence").and_then(Value::as_u64) == Some(sequence),
        format!("direct intent lookup disagrees with status_url: {direct_body:?}"),
    )?;

    // ------------------------------------------------------------ cancel during open converges
    let cancel = cancel_native(
        &mut ctx.client,
        &spot_target,
        user,
        "Buy",
        "1.2",
        sequence,
        0,
    )?;
    require_status(&cancel, &[200])?;
    let cancel_body = require_json_object(&cancel, Some(200))?.clone();
    ensure(
        matches!(
            cancel_body.get("state").and_then(Value::as_str),
            Some("pending_cancel") | Some("cancelled")
        ),
        format!("cancel did not enter pending/terminal state: {cancel_body:?}"),
    )?;
    let cancelled = poll_until_state(
        &mut ctx.client,
        &status_url,
        &["cancelled"],
        order_timeout,
        poll_interval,
        "intent cancel",
    )?;
    ensure(
        cancelled.get("status").and_then(Value::as_str) == Some("CANCELED"),
        "canceled intent status must be CANCELED",
    )?;
    for _ in 0..3 {
        let terminal_view = ctx.client.get(&status_url, &[])?;
        let body = require_json_object(&terminal_view, Some(200))?.clone();
        ensure(
            body.get("state").and_then(Value::as_str) == Some("cancelled")
                && body.get("status").and_then(Value::as_str) == Some("CANCELED"),
            "terminal status read was not stable",
        )?;
    }
    let replay_after_cancel = place_native(&mut ctx.client, &payload)?;
    require_status(&replay_after_cancel, &[200, 202])?;
    let replay_body = require_json_object(&replay_after_cancel, None)?.clone();
    ensure(
        replay_body.get("intent_id").and_then(Value::as_str) == Some(intent_id.as_str()),
        "post-cancel retry created a new intent",
    )?;
    let all_orders = ctx.client.get(
        "/api/v3/allOrders",
        &[
            ("symbol", spot_symbol.clone()),
            ("userId", user.to_string()),
            ("limit", "100".into()),
        ],
    )?;
    let rows = require_json_array(&all_orders, Some(200))?;
    let occurrences = rows
        .iter()
        .filter(|row| row.get("clientOrderId").and_then(Value::as_str) == Some(client_id.as_str()))
        .count();
    ensure(occurrences == 1, format!("retry duplicated order occurrences: {occurrences}"))?;

    // ------------------------------------------------------------ short wait_ms either pending or done
    let second_id = ctx.client_id("con07-wait1");
    let second_payload = spot_payload(user, &second_id, 1);
    let second = place_native(&mut ctx.client, &second_payload)?;
    require_status(&second, &[200, 202])?;
    let second_body = require_json_object(&second, None)?.clone();
    let second_state = extract_lifecycle_state(&Value::Object(second_body.clone()));
    ensure(
        matches!(
            second_state.as_deref(),
            Some("pending_submit") | Some("open") | Some("filled")
        ),
        format!("wait_ms=1 produced unexpected state: {second_body:?}"),
    )?;
    ensure(
        second_body.get("status").and_then(Value::as_str) != Some("REJECTED"),
        "wait_ms=1 must not report rejection",
    )?;
    let second_url = value_str(&Value::Object(second_body), "status_url")?.to_string();
    let second_open = poll_until_state(
        &mut ctx.client,
        &second_url,
        &["open", "filled"],
        order_timeout,
        poll_interval,
        "wait_ms=1 order open",
    )?;
    if second_open.get("state").and_then(Value::as_str) == Some("open") {
        let seq = second_open["engine_sequence"].as_u64().unwrap_or(0);
        let cancel2 = cancel_native(
            &mut ctx.client,
            &spot_target,
            user,
            "Buy",
            "1.2",
            seq,
            0,
        )?;
        require_status(&cancel2, &[200])?;
        poll_until_state(
            &mut ctx.client,
            &second_url,
            &["cancelled"],
            order_timeout,
            poll_interval,
            "wait_ms=1 order cancel",
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_payload_shape_carries_wait_ms() {
        let payload = spot_payload(9, "cid", 0);
        assert_eq!(payload["wait_ms"], 0);
        assert_eq!(payload["client_order_id"], "cid");
        assert_eq!(spot_payload(9, "cid", 1)["wait_ms"], 1);
    }
}
