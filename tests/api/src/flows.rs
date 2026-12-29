//! Reusable public-REST flows and stable state snapshots for no-mutation checks.

use std::collections::BTreeMap;
use std::time::Duration;

use rust_decimal::Decimal;
use serde_json::{Map, Value, json};

use crate::assertions::{
    TestResult, ensure, expect_lifecycle, expect_snapshot_equal, poll_until, poll_until_state,
    require_json_array, require_json_object,
};
use crate::client::{Client, Response};
use crate::oracle::{
    Balance, balances_from_assets_body, decimal_text, parse_decimal_value, sum_decimals,
};
use crate::stack::TestContext;

const ORDER_SUMMARY_FIELDS: [&str; 15] = [
    "orderId",
    "clientOrderId",
    "intentId",
    "status",
    "side",
    "type",
    "price",
    "origQty",
    "executedQty",
    "cummulativeQuoteQty",
    "stopPrice",
    "icebergQty",
    "timeInForce",
    "time",
    "updateTime",
];

const POSITION_SUMMARY_FIELDS: [&str; 7] = [
    "instrument",
    "size",
    "entry_price",
    "margin",
    "realized_pnl",
    "liquidation_price",
    "state",
];

const TRANSFER_SUMMARY_FIELDS: [&str; 9] = [
    "transfer_id",
    "account",
    "target",
    "from",
    "to",
    "direction",
    "amount",
    "asset",
    "state",
];

pub fn value_str<'a>(value: &'a Value, key: &str) -> TestResult<&'a str> {
    value.get(key).and_then(Value::as_str).ok_or_else(|| {
        crate::assertions::Failure::new(format!("missing string field {key:?} in {value}"))
    })
}

pub fn value_u64(value: &Value, key: &str) -> TestResult<u64> {
    value.get(key).and_then(Value::as_u64).ok_or_else(|| {
        crate::assertions::Failure::new(format!("missing unsigned field {key:?} in {value}"))
    })
}

pub fn value_i64(value: &Value, key: &str) -> TestResult<i64> {
    value.get(key).and_then(Value::as_i64).ok_or_else(|| {
        crate::assertions::Failure::new(format!("missing integer field {key:?} in {value}"))
    })
}

pub fn value_bool(value: &Value, key: &str) -> TestResult<bool> {
    value.get(key).and_then(Value::as_bool).ok_or_else(|| {
        crate::assertions::Failure::new(format!("missing boolean field {key:?} in {value}"))
    })
}

pub fn value_decimal(value: &Value, key: &str) -> TestResult<Decimal> {
    let field = value.get(key).ok_or_else(|| {
        crate::assertions::Failure::new(format!("missing decimal field {key:?} in {value}"))
    })?;
    parse_decimal_value(field, key)
}

pub fn side_to_binance(side: &str) -> TestResult<&'static str> {
    match side.trim().to_ascii_uppercase().as_str() {
        "BUY" | "BID" => Ok("BUY"),
        "SELL" | "ASK" => Ok("SELL"),
        _ => Err(crate::assertions::Failure::new(format!(
            "unknown side {side:?}"
        ))),
    }
}

pub fn place_native(client: &mut Client, payload: &Value) -> TestResult<Response> {
    client.post_json("/api/v1/orders", payload, true)
}

pub fn cancel_native(
    client: &mut Client,
    target: &str,
    user_id: u64,
    side: &str,
    price: &str,
    sequence: u64,
    wait_ms: u64,
) -> TestResult<Response> {
    client.post_json(
        "/api/v1/orders/cancel",
        &json!({
            "target": target,
            "user_id": user_id,
            "side": side,
            "price": price,
            "sequence": sequence,
            "wait_ms": wait_ms,
        }),
        true,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn amend_native(
    client: &mut Client,
    target: &str,
    user_id: u64,
    side: &str,
    price: &str,
    sequence: u64,
    new_price: Option<&str>,
    new_volume: Option<&str>,
    wait_ms: u64,
) -> TestResult<Response> {
    let mut payload = Map::new();
    payload.insert("target".into(), json!(target));
    payload.insert("user_id".into(), json!(user_id));
    payload.insert("side".into(), json!(side));
    payload.insert("price".into(), json!(price));
    payload.insert("sequence".into(), json!(sequence));
    payload.insert("wait_ms".into(), json!(wait_ms));
    if let Some(value) = new_price {
        payload.insert("new_price".into(), json!(value));
    }
    if let Some(value) = new_volume {
        payload.insert("new_volume".into(), json!(value));
    }
    client.post_json("/api/v1/orders/amend", &Value::Object(payload), true)
}

pub fn place_spot_compat(client: &mut Client, form: &[(&str, String)]) -> TestResult<Response> {
    client.post_form("/api/v3/order", form)
}

pub fn place_perp_compat(client: &mut Client, form: &[(&str, String)]) -> TestResult<Response> {
    client.post_form("/fapi/v1/order", form)
}

pub fn get_native_order_status(
    client: &mut Client,
    intent_id: &str,
    target: &str,
) -> TestResult<Response> {
    client.get(
        &format!("/api/v1/orders/{intent_id}"),
        &[("target", target.to_string())],
    )
}

pub fn wait_native_intent(
    client: &mut Client,
    status_url: &str,
    wanted: &[&str],
    timeout: Duration,
    interval: Duration,
    description: &str,
) -> TestResult<Value> {
    poll_until_state(client, status_url, wanted, timeout, interval, description)
}

pub fn get_assets(
    client: &mut Client,
    target: &str,
    user_id: u64,
) -> TestResult<BTreeMap<String, Balance>> {
    let response = client.get(
        "/api/v1/assets",
        &[
            ("target", target.to_string()),
            ("user_id", user_id.to_string()),
        ],
    )?;
    let body = require_json_object(&response, Some(200))?;
    balances_from_assets_body(&Value::Object(body.clone()))
}

pub fn transfer_request(
    client: &mut Client,
    user_id: u64,
    target: &str,
    direction: &str,
    amount: &str,
    client_transfer_id: &str,
    action: bool,
) -> TestResult<Response> {
    client.post_json(
        "/api/v1/wallet/transfer",
        &json!({
            "user_id": user_id,
            "target": target,
            "direction": direction,
            "amount": amount,
            "client_transfer_id": client_transfer_id,
        }),
        action,
    )
}

pub fn find_transfer_row<'a>(rows: &'a [Value], transfer_id: &str) -> Option<&'a Value> {
    rows.iter().find(|row| {
        row.get("transfer_id")
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| value.to_string())
            })
            .as_deref()
            == Some(transfer_id)
    })
}

pub fn wait_transfer_complete(
    client: &mut Client,
    user_id: u64,
    transfer_id: &str,
    target: Option<&str>,
    timeout: Duration,
    interval: Duration,
) -> TestResult<Value> {
    poll_until(
        &format!("wallet transfer {transfer_id} complete"),
        timeout,
        interval,
        || {
            let response = client.get(
                "/api/v1/wallet/transfers",
                &[
                    ("user_id", user_id.to_string()),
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
            let state = row
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            if state == "failed" {
                return Err(crate::assertions::Failure::new(format!(
                    "wallet transfer {transfer_id} failed: {row}"
                )));
            }
            if let Some(expected_target) = target
                && row.get("target").and_then(Value::as_str) != Some(expected_target)
            {
                return Ok(None);
            }
            if state == "complete" {
                Ok(Some(row.clone()))
            } else {
                Ok(None)
            }
        },
    )
}

pub fn transfer_history_complete(rows: &[Value], ids: &[&str]) -> bool {
    ids.iter().all(|id| {
        rows.iter().any(|row| {
            row.get("transfer_id")
                .map(|value| {
                    value
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| value.to_string())
                })
                .as_deref()
                == Some(*id)
                && row.get("state").and_then(Value::as_str) == Some("complete")
        })
    })
}

pub fn wait_transfer_history(
    client: &mut Client,
    user_id: u64,
    ids: &[&str],
    timeout: Duration,
    interval: Duration,
) -> TestResult<Vec<Value>> {
    poll_until(
        &format!("wallet transfer history complete {ids:?}"),
        timeout,
        interval,
        || {
            let response = client.get(
                "/api/v1/wallet/transfers",
                &[
                    ("user_id", user_id.to_string()),
                    ("limit", "256".to_string()),
                ],
            )?;
            if response.status != 200 || !response.is_json() {
                return Ok(None);
            }
            let Some(rows) = response.body.as_array() else {
                return Ok(None);
            };
            if transfer_history_complete(rows, ids) {
                Ok(Some(rows.clone()))
            } else {
                Ok(None)
            }
        },
    )
}

pub fn summarize_order_rows(rows: &[Value]) -> Vec<Value> {
    let mut summarized: Vec<Value> = rows
        .iter()
        .filter_map(Value::as_object)
        .map(|row| {
            let mut out = Map::new();
            for key in ORDER_SUMMARY_FIELDS {
                if let Some(value) = row.get(key) {
                    out.insert(key.to_string(), value.clone());
                }
            }
            Value::Object(out)
        })
        .collect();
    summarized.sort_by_key(|row| {
        row.get("orderId")
            .and_then(Value::as_u64)
            .map(|value| value.to_string())
            .unwrap_or_default()
    });
    summarized
}

pub fn summarize_position_rows(rows: &[Value]) -> Vec<Value> {
    let mut summarized: Vec<Value> = rows
        .iter()
        .filter_map(Value::as_object)
        .map(|row| {
            let source = row
                .get("position")
                .and_then(Value::as_object)
                .unwrap_or(row);
            let mut out = Map::new();
            for key in POSITION_SUMMARY_FIELDS {
                if let Some(value) = source.get(key) {
                    out.insert(key.to_string(), value.clone());
                }
            }
            if let Some(user) = source.get("user").or_else(|| row.get("user")) {
                out.insert("user".to_string(), user.clone());
            }
            Value::Object(out)
        })
        .collect();
    summarized.sort_by_key(|row| {
        row.get("instrument")
            .map(|value| value.to_string())
            .unwrap_or_default()
    });
    summarized
}

pub fn summarize_transfer_rows(rows: &[Value]) -> Vec<Value> {
    let mut summarized: Vec<Value> = rows
        .iter()
        .filter_map(Value::as_object)
        .map(|row| {
            let mut out = Map::new();
            for key in TRANSFER_SUMMARY_FIELDS {
                if let Some(value) = row.get(key) {
                    out.insert(key.to_string(), value.clone());
                }
            }
            Value::Object(out)
        })
        .collect();
    summarized.sort_by_key(|row| {
        row.get("transfer_id")
            .map(|value| value.to_string())
            .unwrap_or_default()
    });
    summarized
}

pub fn list_json_object(
    client: &mut Client,
    path: &str,
    query: &[(&str, String)],
) -> TestResult<Value> {
    let response = client.get(path, query)?;
    let body = require_json_object(&response, Some(200))?;
    Ok(Value::Object(body.clone()))
}

pub fn list_json_array(
    client: &mut Client,
    path: &str,
    query: &[(&str, String)],
) -> TestResult<Value> {
    let response = client.get(path, query)?;
    let body = require_json_array(&response, Some(200))?;
    Ok(Value::Array(body.clone()))
}

pub fn snapshot_user_state(ctx: &mut TestContext, user_id: u64) -> TestResult<Value> {
    let spot_symbol = ctx.profile.symbols.spot.symbol.clone();
    let spot_target = ctx.profile.symbols.spot.target.clone();
    let perp_symbol = ctx.profile.symbols.perp.symbol.clone();
    let perp_target = ctx.profile.symbols.perp.target.clone();
    let client = &mut ctx.client;

    let assets = get_assets(client, &spot_target, user_id)?;
    let assets_json: Map<String, Value> = assets
        .iter()
        .map(|(asset, balance)| (asset.clone(), balance.to_json()))
        .collect();

    let spot_all = list_json_array(
        client,
        "/api/v3/allOrders",
        &[
            ("symbol", spot_symbol.clone()),
            ("userId", user_id.to_string()),
            ("limit", "200".to_string()),
        ],
    )?;
    let spot_open = list_json_array(
        client,
        "/api/v3/openOrders",
        &[
            ("symbol", spot_symbol.clone()),
            ("userId", user_id.to_string()),
        ],
    )?;
    let perp_all = list_json_array(
        client,
        "/fapi/v1/allOrders",
        &[
            ("symbol", perp_symbol.clone()),
            ("userId", user_id.to_string()),
            ("limit", "200".to_string()),
        ],
    )?;
    let perp_open = list_json_array(
        client,
        "/fapi/v1/openOrders",
        &[
            ("symbol", perp_symbol.clone()),
            ("userId", user_id.to_string()),
        ],
    )?;
    let perp_positions = list_json_array(
        client,
        "/api/v1/perp/positions",
        &[
            ("target", perp_target.clone()),
            ("user_id", user_id.to_string()),
        ],
    )?;
    let perp_conditionals = list_json_array(
        client,
        "/api/v1/perp/conditionals",
        &[
            ("target", perp_target),
            ("user_id", user_id.to_string()),
            ("limit", "256".to_string()),
        ],
    )?;
    let option_positions = list_json_array(
        client,
        "/options/v1/positions",
        &[("user_id", user_id.to_string())],
    )?;
    let transfer_query = [
        ("user_id", user_id.to_string()),
        ("limit", "256".to_string()),
    ];
    let mut transfers = list_json_array(client, "/api/v1/wallet/transfers", &transfer_query)?;
    // BFF replicas can briefly serve different transfer-projection snapshots
    // while a just-completed transfer propagates; wait for a stable read before
    // recording the no-mutation baseline.
    for _ in 0..10 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        let next = list_json_array(client, "/api/v1/wallet/transfers", &transfer_query)?;
        if next == transfers {
            break;
        }
        transfers = next;
    }

    let ids = |value: &Value| -> Vec<Value> {
        let mut values: Vec<u64> = value
            .as_array()
            .map(|rows| {
                rows.iter()
                    .filter_map(|row| row.get("orderId").and_then(Value::as_u64))
                    .collect()
            })
            .unwrap_or_default();
        values.sort_unstable();
        values.into_iter().map(|id| json!(id)).collect()
    };

    // Transfer settlement progresses asynchronously across bridge steps
    // (`spot_destination_applied` -> `complete`); the no-mutation snapshot
    // tracks the immutable transfer identity/amount/direction, not that
    // background state transition.
    let mut transfer_summary = summarize_transfer_rows(transfers.as_array().unwrap_or(&Vec::new()));
    for row in &mut transfer_summary {
        if let Some(object) = row.as_object_mut() {
            object.remove("state");
        }
    }

    Ok(json!({
        "assets": Value::Object(assets_json),
        "spot_orders": summarize_order_rows(spot_all.as_array().unwrap_or(&Vec::new())),
        "spot_open_orders": ids(&spot_open),
        "perp_orders": summarize_order_rows(perp_all.as_array().unwrap_or(&Vec::new())),
        "perp_open_orders": ids(&perp_open),
        "perp_positions": summarize_position_rows(perp_positions.as_array().unwrap_or(&Vec::new())),
        "perp_conditionals": perp_conditionals,
        "options_positions": summarize_position_rows(option_positions.as_array().unwrap_or(&Vec::new())),
        "transfers": transfer_summary,
    }))
}

pub fn expect_no_state_change(before: &Value, after: &Value) -> TestResult<()> {
    expect_snapshot_equal(before, after, "user-state")
}

pub fn find_order_row<'a>(
    rows: &'a [Value],
    order_id: Option<u64>,
    client_order_id: Option<&str>,
    intent_id: Option<&str>,
) -> Option<&'a Value> {
    rows.iter().find(|row| {
        if let Some(id) = order_id
            && row.get("orderId").and_then(Value::as_u64) != Some(id)
        {
            return false;
        }
        if let Some(client_id) = client_order_id
            && row.get("clientOrderId").and_then(Value::as_str) != Some(client_id)
        {
            return false;
        }
        if let Some(intent) = intent_id {
            let matches = row
                .get("intentId")
                .map(|value| {
                    value
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| value.to_string())
                })
                .as_deref()
                == Some(intent);
            if !matches {
                return false;
            }
        }
        true
    })
}

pub fn fills_for_order(rows: &[Value], order_id: u64) -> Vec<Value> {
    rows.iter()
        .filter(|row| row.get("orderId").and_then(Value::as_u64) == Some(order_id))
        .cloned()
        .collect()
}

pub fn total_trade_qty(rows: &[Value]) -> TestResult<Decimal> {
    let mut values = Vec::with_capacity(rows.len());
    for row in rows {
        let value = row
            .get("qty")
            .ok_or_else(|| crate::assertions::Failure::new("trade row missing qty"))?;
        values.push(parse_decimal_value(value, "trade.qty")?);
    }
    Ok(sum_decimals(values))
}

pub fn total_trade_quote(rows: &[Value]) -> TestResult<Decimal> {
    let mut values = Vec::with_capacity(rows.len());
    for row in rows {
        let value = row
            .get("quoteQty")
            .ok_or_else(|| crate::assertions::Failure::new("trade row missing quoteQty"))?;
        values.push(parse_decimal_value(value, "trade.quoteQty")?);
    }
    Ok(sum_decimals(values))
}

pub fn expect_decimal_field(
    row: &Value,
    key: &str,
    expected_text: &str,
    label: &str,
) -> TestResult<()> {
    let expected = crate::oracle::parse_decimal_str(expected_text, label)?;
    ensure_decimal_text(&row[key], expected, label)
}

pub fn expect_order_status_response(
    response: &Response,
    state: Option<&str>,
    status: Option<&str>,
) -> TestResult<Value> {
    let body = require_json_object(response, Some(200))?;
    let value = Value::Object(body.clone());
    expect_lifecycle(&value, state, status, "order")?;
    Ok(value)
}

pub fn ensure_decimal_text(actual: &Value, expected: Decimal, label: &str) -> TestResult<()> {
    let parsed = parse_decimal_value(actual, label)?;
    ensure(
        parsed == expected,
        format!(
            "{label}: expected {}, got {}",
            decimal_text(expected),
            decimal_text(parsed)
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assertions::Failure;
    use serde_json::json;

    #[test]
    fn field_accessors_require_expected_json_types() {
        let value = json!({"s": "x", "u": 7, "i": -2, "b": true, "d": "1.5"});
        assert_eq!(value_str(&value, "s").unwrap(), "x");
        assert_eq!(value_u64(&value, "u").unwrap(), 7);
        assert_eq!(value_i64(&value, "i").unwrap(), -2);
        assert!(value_bool(&value, "b").unwrap());
        assert_eq!(
            value_decimal(&value, "d").unwrap(),
            Decimal::from_str_exact("1.5").unwrap()
        );
        assert!(value_str(&value, "u").is_err());
        assert!(value_u64(&value, "i").is_err());
        assert!(value_i64(&value, "s").is_err());
        assert!(value_bool(&value, "s").is_err());
        assert!(value_decimal(&value, "s").is_err());
        assert!(value_decimal(&json!({"d": 1.5}), "d").is_err());
    }

    #[test]
    fn side_mapping_accepts_ui_and_binance_spellings() {
        assert_eq!(side_to_binance("Buy").unwrap(), "BUY");
        assert_eq!(side_to_binance("bid").unwrap(), "BUY");
        assert_eq!(side_to_binance("Sell").unwrap(), "SELL");
        assert_eq!(side_to_binance("ask").unwrap(), "SELL");
        assert!(side_to_binance("hold").is_err());
    }

    #[test]
    fn transfer_row_lookup_matches_string_and_number_ids() {
        let rows = vec![
            json!({"transfer_id": "123", "state": "complete"}),
            json!({"transfer_id": 456, "state": "pending"}),
        ];
        assert_eq!(
            find_transfer_row(&rows, "123").unwrap()["state"],
            "complete"
        );
        assert_eq!(find_transfer_row(&rows, "456").unwrap()["state"], "pending");
        assert!(find_transfer_row(&rows, "999").is_none());
    }

    #[test]
    fn transfer_history_complete_requires_present_complete_rows() {
        let rows = vec![
            json!({"transfer_id": "a", "state": "complete"}),
            json!({"transfer_id": 42, "state": "complete"}),
            json!({"transfer_id": "c", "state": "pending"}),
        ];
        assert!(transfer_history_complete(&rows, &["a", "42"]));
        assert!(!transfer_history_complete(&rows, &["a", "c"]));
        assert!(!transfer_history_complete(&rows, &["missing"]));
        assert!(transfer_history_complete(&rows, &[]));
    }

    #[test]
    fn summaries_select_fields_and_sort_deterministically() {
        let orders = vec![
            json!({"orderId": 2, "clientOrderId": "b", "status": "NEW", "extra": "x"}),
            json!({"orderId": 1, "clientOrderId": "a", "status": "FILLED"}),
        ];
        let summary = summarize_order_rows(&orders);
        assert_eq!(summary[0]["orderId"], 1);
        assert_eq!(summary[1]["orderId"], 2);
        assert!(summary[0].get("extra").is_none());

        let positions = vec![
            json!({"position": {"instrument": 1, "size": "0", "user": 7}}),
            json!({"instrument": 2, "size": "1", "user": 7}),
        ];
        let pos_summary = summarize_position_rows(&positions);
        assert_eq!(pos_summary[0]["instrument"], 1);
        assert_eq!(pos_summary[0]["user"], 7);
        assert_eq!(pos_summary[1]["instrument"], 2);

        let transfers = vec![
            json!({"transfer_id": "b", "state": "complete", "extra": true}),
            json!({"transfer_id": "a", "state": "pending"}),
        ];
        let transfer_summary = summarize_transfer_rows(&transfers);
        assert_eq!(transfer_summary[0]["transfer_id"], "a");
        assert!(transfer_summary[0].get("extra").is_none());
    }

    #[test]
    fn order_lookup_and_trade_totals_are_exact() {
        let rows = vec![
            json!({"orderId": 7, "clientOrderId": "cid", "intentId": "99", "qty": "0.01", "quoteQty": "0.0144437"}),
            json!({"orderId": 8, "clientOrderId": "other", "intentId": "100", "qty": "0.02", "quoteQty": "0.03"}),
        ];
        assert!(find_order_row(&rows, Some(7), Some("cid"), Some("99")).is_some());
        assert!(find_order_row(&rows, Some(7), Some("other"), None).is_none());
        assert!(find_order_row(&rows, None, None, Some("100")).is_some());
        assert!(find_order_row(&rows, None, None, None).is_some());
        let fills = fills_for_order(&rows, 7);
        assert_eq!(fills.len(), 1);
        assert_eq!(
            total_trade_qty(&fills).unwrap(),
            Decimal::from_str_exact("0.01").unwrap()
        );
        assert_eq!(
            total_trade_quote(&fills).unwrap(),
            Decimal::from_str_exact("0.0144437").unwrap()
        );
        assert!(total_trade_qty(&[json!({})]).is_err());
        assert!(total_trade_quote(&[json!({})]).is_err());
        ensure_decimal_text(&json!("1.20"), Decimal::from_str_exact("1.2").unwrap(), "x").unwrap();
        assert!(
            ensure_decimal_text(&json!("1.3"), Decimal::from_str_exact("1.2").unwrap(), "x")
                .is_err()
        );
        assert!(
            ensure_decimal_text(&json!(1.2), Decimal::from_str_exact("1.2").unwrap(), "x").is_err()
        );
        expect_decimal_field(&json!({"priceTick": "0.01"}), "priceTick", "0.01", "tick").unwrap();
        assert!(
            expect_decimal_field(&json!({"priceTick": "0.02"}), "priceTick", "0.01", "tick")
                .is_err()
        );
    }

    #[test]
    fn snapshot_compare_reports_differences() {
        let left = json!({"assets": {"USD": {"free": "1", "locked": "0"}}});
        let right = json!({"assets": {"USD": {"free": "2", "locked": "0"}}});
        assert!(expect_no_state_change(&left, &left).is_ok());
        assert!(expect_no_state_change(&left, &right).is_err());
    }

    #[test]
    fn status_response_expectation_checks_object_and_lifecycle() {
        let response = Response {
            method: "GET".into(),
            path: "/x".into(),
            status: 200,
            headers: BTreeMap::new(),
            content_type: "application/json".into(),
            body: json!({"state": "open", "status": "NEW"}),
            raw: Vec::new(),
            elapsed_ms: 1,
        };
        expect_order_status_response(&response, Some("open"), Some("NEW")).unwrap();
        assert!(expect_order_status_response(&response, Some("filled"), Some("NEW")).is_err());
        let bad = Response {
            status: 400,
            ..response
        };
        assert!(expect_order_status_response(&bad, None, None).is_err());
        let failure = Failure::new("x");
        assert_eq!(failure.message, "x");
    }
}
