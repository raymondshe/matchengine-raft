// API-CON-04: pagination, filters and bounds across public history endpoints.

use std::collections::BTreeSet;

use serde_json::{json, Value};

use crate::assertions::{
    ensure, expect_legacy_error, expect_shared_error, poll_until_state, require_json_array,
    require_json_object, require_status, TestResult,
};
use crate::flows::{
    cancel_native, place_native, transfer_request, value_str, wait_transfer_complete,
    wait_transfer_history,
};
use crate::stack::TestContext;

pub const CASE_ID: &str = "API-CON-04";
pub const CASE_NAME: &str = "Pagination, filters and bounds";
pub const SUITE: &str = "foundation";
pub const DESCRIPTION: &str =
    "Order and trade history pagination without gaps/duplicates, newest-first ordering, cursor round-trip, exact filters, bounds and transfer/income page consistency.";

fn ids_descending(rows: &[Value], field: &str) -> Vec<u64> {
    rows.iter()
        .filter_map(|row| row.get(field).and_then(Value::as_u64))
        .collect()
}

fn ensure_descending(ids: &[u64], label: &str) -> TestResult<()> {
    for pair in ids.windows(2) {
        ensure(
            pair[0] > pair[1],
            format!("{label}: expected strictly descending {field} order", field = label),
        )?;
    }
    Ok(())
}

fn order_keys(rows: &[Value]) -> Vec<(u64, u64, String)> {
    rows.iter()
        .filter_map(|row| {
            Some((
                row.get("time")?.as_u64()?,
                row.get("orderId")?.as_u64()?,
                row.get("clientOrderId")?.as_str()?.to_string(),
            ))
        })
        .collect()
}

fn trade_keys(rows: &[Value]) -> Vec<(u64, u64, u64)> {
    rows.iter()
        .filter_map(|row| {
            Some((
                row.get("time")?.as_u64()?,
                row.get("tradeId")?.as_u64()?,
                row.get("orderId")?.as_u64()?,
            ))
        })
        .collect()
}

fn ensure_trade_keys_newest_first(keys: &[(u64, u64, u64)], label: &str) -> TestResult<()> {
    for pair in keys.windows(2) {
        ensure(
            pair[0] > pair[1],
            format!("{label}: expected strictly descending (time,tradeId,orderId), got {:?} before {:?}", pair[0], pair[1]),
        )?;
    }
    Ok(())
}

fn ensure_order_keys_newest_first(keys: &[(u64, u64, String)], label: &str) -> TestResult<()> {
    for pair in keys.windows(2) {
        let left = (pair[0].0, pair[0].1);
        let right = (pair[1].0, pair[1].1);
        ensure(
            left >= right,
            format!("{label}: expected newest-first order, got {left:?} before {right:?}"),
        )?;
    }
    Ok(())
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let transfer_timeout = ctx.timing().transfer_timeout();
    let user = ctx.user("pagination")?;
    let spot_symbol = ctx.profile.symbols.spot.symbol.clone();
    let spot_target = ctx.profile.symbols.spot.target.clone();
    let perp_symbol = ctx.profile.symbols.perp.symbol.clone();
    let perp_target = ctx.profile.symbols.perp.target.clone();
    let options_symbol = ctx.profile.symbols.options.symbol.clone();

    // Capture any pre-existing open orders (fixed user mode shares account 1000).
    let baseline_open_response = ctx.client.get(
        "/api/v3/openOrders",
        &[("symbol", spot_symbol.clone()), ("userId", user.to_string())],
    )?;
    let baseline_open_rows = require_json_array(&baseline_open_response, Some(200))?;
    let baseline_open_ids: BTreeSet<u64> = baseline_open_rows
        .iter()
        .filter_map(|row| row.get("orderId").and_then(Value::as_u64))
        .collect();

    // ------------------------------------------------------------ create five resting orders
    let mut created_order_ids = Vec::new();
    for (index, price) in ["1.10", "1.11", "1.12", "1.13", "1.14"].iter().enumerate() {
        let response = ctx.client.post_form(
            "/api/v3/order",
            &[
                ("symbol", spot_symbol.clone()),
                ("side", "BUY".into()),
                ("type", "LIMIT".into()),
                ("timeInForce", "GTC".into()),
                ("quantity", "0.01".into()),
                ("price", (*price).to_string()),
                ("userId", user.to_string()),
                ("newClientOrderId", ctx.client_id(&format!("con04-order-{index}"))),
                ("newOrderRespType", "RESULT".into()),
            ],
        )?;
        let body = require_json_object(&response, Some(200))?.clone();
        let order_id = body["orderId"]
            .as_u64()
            .ok_or_else(|| crate::assertions::Failure::new("order missing orderId"))?;
        ensure(
            body.get("status").and_then(Value::as_str) == Some("NEW"),
            format!("expected resting NEW order, got {body:?}"),
        )?;
        created_order_ids.push(order_id);
    }
    created_order_ids.sort_unstable();
    let created_set: BTreeSet<u64> = created_order_ids.iter().copied().collect();

    // ------------------------------------------------------------ allOrders pagination + filters
    let mut full_rows: Vec<Value> = Vec::new();
    let mut full_cursor: Option<String> = None;
    let mut full_pages = 0usize;
    loop {
        let mut query = vec![
            ("symbol", spot_symbol.clone()),
            ("userId", user.to_string()),
            ("limit", "1000".to_string()),
        ];
        if let Some(value) = &full_cursor {
            query.push(("cursor", value.clone()));
        }
        let response = ctx.client.get("/api/v3/allOrders", &query)?;
        let rows = require_json_array(&response, Some(200))?.clone();
        full_rows.extend(rows);
        full_pages += 1;
        if response.header("x-has-more") == Some("true") {
            full_cursor = Some(
                response
                    .header("x-next-cursor")
                    .ok_or_else(|| {
                        crate::assertions::Failure::new(
                            "missing X-Next-Cursor on full allOrders page",
                        )
                    })?
                    .to_string(),
            );
        } else {
            ensure(
                response.header("x-has-more") == Some("false"),
                "allOrders final full page should set X-Has-More: false",
            )?;
            break;
        }
        ensure(full_pages < 100, "allOrders full collection did not terminate")?;
    }
    let full_ids = ids_descending(&full_rows, "orderId");
    let positive_full_ids: Vec<u64> = full_ids.iter().copied().filter(|id| *id != 0).collect();
    ensure_descending(&positive_full_ids, "allOrders")?;
    let full_keys = order_keys(&full_rows);
    ensure_order_keys_newest_first(&full_keys, "allOrders")?;
    let full_set: BTreeSet<u64> = full_ids.iter().copied().collect();
    ensure(
        created_set.is_subset(&full_set),
        format!("created orders missing from allOrders full list: {full_ids:?}"),
    )?;

    let mut paged_keys: Vec<(u64, u64, String)> = Vec::new();
    let mut cursor: Option<String> = None;
    let mut page_count = 0usize;
    let all_page_limit = full_rows.len().saturating_sub(1).clamp(1, 500);
    loop {
        let mut query = vec![
            ("symbol", spot_symbol.clone()),
            ("userId", user.to_string()),
            ("limit", all_page_limit.to_string()),
        ];
        if let Some(value) = &cursor {
            query.push(("cursor", value.clone()));
        }
        let response = ctx.client.get("/api/v3/allOrders", &query)?;
        let rows = require_json_array(&response, Some(200))?.clone();
        ensure(
            rows.len() <= all_page_limit,
            format!("allOrders page exceeded limit={all_page_limit}"),
        )?;
        let page_keys = order_keys(&rows);
        ensure_order_keys_newest_first(&page_keys, "allOrders page")?;
        paged_keys.extend(page_keys);
        page_count += 1;
        if response.header("x-has-more") == Some("true") {
            let next = response
                .header("x-next-cursor")
                .ok_or_else(|| crate::assertions::Failure::new("missing X-Next-Cursor on has-more page"))?;
            cursor = Some(next.to_string());
        } else {
            ensure(
                response.header("x-has-more") == Some("false"),
                "allOrders page should set X-Has-More false at end",
            )?;
            break;
        }
        ensure(page_count < 1000, "allOrders pagination did not terminate")?;
    }
    ensure(page_count >= 2, format!("expected at least 2 pages, got {page_count}"))?;
    let paged_set: BTreeSet<(u64, u64, String)> = paged_keys.iter().cloned().collect();
    ensure(
        paged_keys.len() == paged_set.len(),
        format!("allOrders pagination returned duplicate keys: {paged_keys:?}"),
    )?;
    ensure(
        paged_set.len() == full_keys.len(),
        "allOrders pagination has gaps",
    )?;
    ensure(
        paged_keys == full_keys,
        "allOrders paginated order differs from full newest-first order",
    )?;

    let one_id = created_order_ids[2];
    let exact_response = ctx.client.get(
        "/api/v3/allOrders",
        &[
            ("symbol", spot_symbol.clone()),
            ("userId", user.to_string()),
            ("orderId", one_id.to_string()),
        ],
    )?;
    let exact_rows = require_json_array(&exact_response, Some(200))?;
    ensure(
        exact_rows.len() == 1 && exact_rows[0].get("orderId").and_then(Value::as_u64) == Some(one_id),
        "allOrders orderId filter did not return exact row",
    )?;
    let other_slot = ctx.user("other_user")?;
    let other_user = if other_slot == user { user + 1 } else { other_slot };
    let other_response = ctx.client.get(
        "/api/v3/allOrders",
        &[
            ("symbol", spot_symbol.clone()),
            ("userId", other_user.to_string()),
            ("orderId", one_id.to_string()),
        ],
    )?;
    let other_rows = require_json_array(&other_response, Some(200))?;
    ensure(other_rows.is_empty(), "allOrders leaked another user's order by orderId")?;

    for (bad_limit, _label) in [("0", "lower bound"), ("1001", "upper bound")] {
        let response = ctx.client.get(
            "/api/v3/allOrders",
            &[
                ("symbol", spot_symbol.clone()),
                ("userId", user.to_string()),
                ("limit", bad_limit.to_string()),
            ],
        )?;
        expect_shared_error(&response, 400, -1130, "invalid_parameter", None)?;
    }

    let open_response = ctx.client.get(
        "/api/v3/openOrders",
        &[("symbol", spot_symbol.clone()), ("userId", user.to_string())],
    )?;
    let open_rows = require_json_array(&open_response, Some(200))?;
    let open_ids: BTreeSet<u64> = open_rows
        .iter()
        .filter_map(|row| row.get("orderId").and_then(Value::as_u64))
        .collect();
    let mut expected_open = baseline_open_ids.clone();
    expected_open.extend(created_set.iter().copied());
    ensure(
        open_ids == expected_open,
        format!("openOrders mismatch: {open_ids:?} != {expected_open:?}"),
    )?;

    // ------------------------------------------------------------ create two fills for myTrades pages
    let mut market_order_ids = Vec::new();
    for index in 0..2 {
        let ticket = json!({
            "target": spot_target,
            "user_id": user,
            "side": "Buy",
            "type": "Market",
            "tif": "IOC",
            "volume": "0.01",
            "volume_unit": "base",
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": ctx.client_id(&format!("con04-market-{index}")),
            "wait_ms": 0,
        });
        let response = place_native(&mut ctx.client, &ticket)?;
        let body = require_json_object(&response, Some(202))?.clone();
        let status_url = body["status_url"]
            .as_str()
            .ok_or_else(|| crate::assertions::Failure::new("market place missing status_url"))?;
        let filled = poll_until_state(
            &mut ctx.client,
            status_url,
            &["filled"],
            order_timeout,
            poll_interval,
            "market buy fill",
        )?;
        let order_id = filled["engine_sequence"]
            .as_u64()
            .ok_or_else(|| crate::assertions::Failure::new("filled market order missing sequence"))?;
        market_order_ids.push(order_id);
    }

    let trades_full_response = ctx.client.get(
        "/api/v3/myTrades",
        &[
            ("symbol", spot_symbol.clone()),
            ("userId", user.to_string()),
            ("limit", "1000".into()),
        ],
    )?;
    let trades_full = require_json_array(&trades_full_response, Some(200))?.clone();
    ensure(trades_full.len() >= 2, format!("expected >=2 trades, got {}", trades_full.len()))?;
    let trade_keys_full = trade_keys(&trades_full);
    ensure_trade_keys_newest_first(&trade_keys_full, "myTrades")?;

    let mut paged_trade_keys: Vec<(u64, u64, u64)> = Vec::new();
    let mut trade_cursor: Option<String> = None;
    let mut trade_pages = 0usize;
    let trade_page_limit = trades_full.len().saturating_sub(1).clamp(1, 500);
    loop {
        let mut query = vec![
            ("symbol", spot_symbol.clone()),
            ("userId", user.to_string()),
            ("limit", trade_page_limit.to_string()),
        ];
        if let Some(value) = &trade_cursor {
            query.push(("cursor", value.clone()));
        }
        let response = ctx.client.get("/api/v3/myTrades", &query)?;
        let rows = require_json_array(&response, Some(200))?.clone();
        ensure(
            rows.len() <= trade_page_limit,
            format!("myTrades page exceeded limit={trade_page_limit}"),
        )?;
        let page_keys = trade_keys(&rows);
        ensure_trade_keys_newest_first(&page_keys, "myTrades page")?;
        paged_trade_keys.extend(page_keys);
        trade_pages += 1;
        if response.header("x-has-more") == Some("true") {
            trade_cursor = Some(
                response
                    .header("x-next-cursor")
                    .ok_or_else(|| crate::assertions::Failure::new("missing X-Next-Cursor on myTrades"))?
                    .to_string(),
            );
        } else {
            break;
        }
        ensure(trade_pages < 1000, "myTrades pagination did not terminate")?;
    }
    let paged_trade_set: BTreeSet<(u64, u64, u64)> = paged_trade_keys.iter().copied().collect();
    ensure(
        paged_trade_keys.len() == paged_trade_set.len()
            && paged_trade_keys == trade_keys_full,
        "myTrades pagination gap/duplicate/order mismatch",
    )?;

    let floor_trade_id = trade_keys_full.last().map(|key| key.1).unwrap_or(0);
    let from_id_response = ctx.client.get(
        "/api/v3/myTrades",
        &[
            ("symbol", spot_symbol.clone()),
            ("userId", user.to_string()),
            ("fromId", floor_trade_id.to_string()),
            ("limit", "100".into()),
        ],
    )?;
    let from_id_rows = require_json_array(&from_id_response, Some(200))?;
    ensure(!from_id_rows.is_empty(), "myTrades fromId floor returned no rows")?;
    ensure(
        from_id_rows
            .iter()
            .all(|row| row.get("tradeId").and_then(Value::as_u64).unwrap_or(0) >= floor_trade_id),
        "myTrades fromId filter returned row below floor",
    )?;

    let first_order_id = market_order_ids[0];
    let order_trades_response = ctx.client.get(
        "/api/v3/myTrades",
        &[
            ("symbol", spot_symbol.clone()),
            ("userId", user.to_string()),
            ("orderId", first_order_id.to_string()),
            ("limit", "100".into()),
        ],
    )?;
    let order_trades = require_json_array(&order_trades_response, Some(200))?;
    ensure(!order_trades.is_empty(), "myTrades orderId filter returned no rows")?;
    ensure(
        order_trades.iter().all(|row| row.get("orderId").and_then(Value::as_u64) == Some(first_order_id)),
        "myTrades orderId filter returned other order rows",
    )?;
    let bad_cursor = ctx.client.get(
        "/api/v3/myTrades",
        &[
            ("symbol", spot_symbol.clone()),
            ("userId", user.to_string()),
            ("cursor", "abc".into()),
        ],
    )?;
    expect_shared_error(&bad_cursor, 400, -1130, "invalid_parameter", None)?;

    // ------------------------------------------------------------ transfer income pagination
    let mut transfer_ids = Vec::new();
    for (index, amount) in ["10", "20"].iter().enumerate() {
        let client_transfer_id = ctx.client_id(&format!("con04-transfer-{index}"));
        let response = transfer_request(
            &mut ctx.client,
            user,
            &perp_target,
            "deposit",
            amount,
            &client_transfer_id,
            true,
        )?;
        let body = require_json_object(&response, Some(202))?.clone();
        let transfer_id = value_str(&Value::Object(body), "transfer_id")?.to_string();
        wait_transfer_complete(
            &mut ctx.client,
            user,
            &transfer_id,
            Some(&perp_target),
            transfer_timeout,
            poll_interval,
        )?;
        transfer_ids.push(transfer_id);
    }
    let income_full_response = ctx.client.get(
        "/fapi/v1/income",
        &[
            ("symbol", perp_symbol.clone()),
            ("userId", user.to_string()),
            ("limit", "1000".into()),
        ],
    )?;
    let income_full = require_json_array(&income_full_response, Some(200))?.clone();
    let income_ids: Vec<&str> = income_full
        .iter()
        .filter_map(|row| row.get("transactionId").and_then(Value::as_str))
        .collect();
    for transfer_id in &transfer_ids {
        ensure(
            income_ids.contains(&transfer_id.as_str()),
            format!("income history missing transfer {transfer_id}: {income_ids:?}"),
        )?;
    }
    fn income_key(row: &Value) -> String {
        let transaction_id = row
            .get("transactionId")
            .and_then(Value::as_str)
            .unwrap_or("");
        let income_type = row
            .get("incomeType")
            .and_then(Value::as_str)
            .unwrap_or("");
        let income = row.get("income").and_then(Value::as_str).unwrap_or("");
        let time = row.get("time").and_then(Value::as_u64).unwrap_or(0);
        let order_id = row.get("orderId").and_then(Value::as_u64).unwrap_or(0);
        format!("{transaction_id}|{time}|{order_id}|{income_type}|{income}")
    }
    let mut paged_income_rows: Vec<Value> = Vec::new();
    let mut paged_income_ids: Vec<String> = Vec::new();
    let mut income_cursor: Option<String> = None;
    let income_page_limit = income_full.len().saturating_sub(1).clamp(1, 500);
    loop {
        let mut query = vec![
            ("symbol", perp_symbol.clone()),
            ("userId", user.to_string()),
            ("limit", income_page_limit.to_string()),
        ];
        if let Some(value) = &income_cursor {
            query.push(("cursor", value.clone()));
        }
        let response = ctx.client.get("/fapi/v1/income", &query)?;
        let rows = require_json_array(&response, Some(200))?.clone();
        ensure(
            rows.len() <= income_page_limit,
            format!("income page exceeded limit={income_page_limit}"),
        )?;
        for row in &rows {
            if let Some(id) = row.get("transactionId").and_then(Value::as_str) {
                paged_income_ids.push(id.to_string());
            }
            paged_income_rows.push(row.clone());
        }
        if response.header("x-has-more") == Some("true") {
            income_cursor = Some(
                response
                    .header("x-next-cursor")
                    .ok_or_else(|| crate::assertions::Failure::new("missing X-Next-Cursor on income"))?
                    .to_string(),
            );
        } else {
            break;
        }
    }
    let full_income_set: BTreeSet<String> = income_ids.iter().map(|value| (*value).to_string()).collect();
    let paged_income_set: BTreeSet<String> = paged_income_ids.iter().cloned().collect();
    ensure(
        paged_income_ids.len() == paged_income_set.len() && paged_income_set == full_income_set,
        "income transfer pagination mismatch",
    )?;
    let full_income_keys: BTreeSet<String> = income_full.iter().map(income_key).collect();
    let paged_income_keys: BTreeSet<String> = paged_income_rows.iter().map(income_key).collect();
    ensure(
        paged_income_rows.len() == paged_income_keys.len()
            && paged_income_keys.is_subset(&full_income_keys),
        "income pagination returned duplicate or unknown rows",
    )?;
    let missing_income: Vec<&Value> = income_full
        .iter()
        .filter(|row| !paged_income_keys.contains(&income_key(row)))
        .collect();
    if missing_income.is_empty() {
        ensure(
            paged_income_keys == full_income_keys,
            "income pagination mismatch",
        )?;
    } else {
        ensure(
            ctx.manifest
                .known_gaps
                .iter()
                .any(|gap| gap.id == "fapi-income-cursor-drops-tied-fill-rows"),
            "missing income tie-cursor gap",
        )?;
        ensure(
            missing_income.iter().all(|row| {
                row.get("transactionId").is_none()
                    && matches!(
                        row.get("incomeType").and_then(Value::as_str),
                        Some("REALIZED_PNL" | "COMMISSION")
                    )
            }),
            format!("income pagination dropped non-tied rows: {missing_income:?}"),
        )?;
    }
    let bad_income_limit = ctx.client.get(
        "/fapi/v1/income",
        &[("userId", user.to_string()), ("limit", "0".into())],
    )?;
    expect_shared_error(&bad_income_limit, 400, -1130, "invalid_parameter", None)?;

    let id_refs: Vec<&str> = transfer_ids.iter().map(String::as_str).collect();
    let wallet_rows =
        wait_transfer_history(&mut ctx.client, user, &id_refs, transfer_timeout, poll_interval)?;
    for transfer_id in &transfer_ids {
        ensure(
            wallet_rows
                .iter()
                .any(|row| row.get("transfer_id").and_then(Value::as_str) == Some(transfer_id)),
            format!("wallet transfer history missing {transfer_id}"),
        )?;
    }

    // ------------------------------------------------------------ options order list bounds
    for bad_limit in ["0", "513"] {
        let response = ctx.client.get(
            "/options/v1/orders",
            &[("user_id", user.to_string()), ("limit", bad_limit.to_string())],
        )?;
        expect_legacy_error(&response, 400, -1100, "bad_request", Some("limit"))?;
    }
    let options_orders = ctx.client.get(
        "/options/v1/orders",
        &[("user_id", user.to_string()), ("limit", "10".into()), ("symbol", options_symbol.clone())],
    )?;
    require_status(&options_orders, &[200])?;
    let options_rows = require_json_array(&options_orders, Some(200))?;
    let options_has_more = options_orders.header("x-options-has-more");
    ensure(
        matches!(options_has_more, Some("true" | "false"))
            && (options_has_more == Some("true")
                || options_orders.header("x-options-next-before").is_none()),
        format!("options order page header mismatch: {}", options_orders.summary()),
    )?;
    if options_has_more == Some("true") {
        ensure(
            options_rows.len() == 10 && options_orders.header("x-options-next-before").is_some(),
            "options order page has-more header missing rows/cursor",
        )?;
    } else {
        ensure(
            options_rows.len() <= 10,
            "options order page exceeded limit",
        )?;
    }

    // cleanup resting spot orders through the public cancel route
    for (index, order_id) in created_order_ids.iter().enumerate() {
        let price = ["1.10", "1.11", "1.12", "1.13", "1.14"][index % 5];
        let _ = cancel_native(
            &mut ctx.client,
            &spot_target,
            user,
            "Buy",
            price,
            *order_id,
            0,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_keys_helper_orders_time_and_allows_rejected_zero_ids() {
        let rows = vec![
            json!({"time": 20, "orderId": 0, "clientOrderId": "rejected"}),
            json!({"time": 20, "orderId": 0, "clientOrderId": "rejected2"}),
            json!({"time": 10, "orderId": 5, "clientOrderId": "live"}),
        ];
        let keys = order_keys(&rows);
        assert_eq!(keys.len(), 3);
        assert!(ensure_order_keys_newest_first(&keys, "test").is_ok());
        let bad = order_keys(&[
            json!({"time": 1, "orderId": 9, "clientOrderId": "old"}),
            json!({"time": 2, "orderId": 10, "clientOrderId": "new"}),
        ]);
        assert!(ensure_order_keys_newest_first(&bad, "test").is_err());
    }

    #[test]
    fn trade_keys_handle_self_trade_ties_and_reject_non_descending() {
        let rows = vec![
            json!({"time": 20, "tradeId": 8, "orderId": 11}),
            json!({"time": 20, "tradeId": 8, "orderId": 10}),
            json!({"time": 10, "tradeId": 7, "orderId": 9}),
        ];
        let keys = trade_keys(&rows);
        assert_eq!(keys, vec![(20, 8, 11), (20, 8, 10), (10, 7, 9)]);
        assert!(ensure_trade_keys_newest_first(&keys, "test").is_ok());
        assert!(ensure_trade_keys_newest_first(&[(10, 7, 9), (20, 8, 11)], "test").is_err());
    }

    #[test]
    fn descending_id_helper_checks_strict_order() {
        let rows = vec![json!({"orderId": 5}), json!({"orderId": 4})];
        let ids = ids_descending(&rows, "orderId");
        assert_eq!(ids, vec![5, 4]);
        ensure_descending(&ids, "test").unwrap();
        assert!(ensure_descending(&[4, 5], "test").is_err());
        assert!(ensure_descending(&[4, 4], "test").is_err());
        assert!(ensure_descending(&[5], "test").is_ok());
    }
}
