//! Shared public-REST order, book, trade, account and transfer helpers.

use std::collections::BTreeMap;
use std::time::Duration;

use rust_decimal::Decimal;
use serde_json::{Map, Value, json};

use crate::assertions::{
    Failure, TestResult, ensure, expect_lifecycle, extract_lifecycle_state, poll_until,
    poll_until_state, require_json_array, require_json_object, require_status,
};
use crate::client::{Client, Response};
use crate::flows::{place_native, value_decimal, value_str};
use crate::oracle::{Balance, decimal_text, parse_decimal_str, parse_decimal_value, sum_decimals};

pub fn merge_fields(base: &Value, overrides: &[(&str, Value)]) -> Value {
    let mut object: Map<String, Value> = base.as_object().cloned().unwrap_or_default();
    for (key, value) in overrides {
        object.insert((*key).to_string(), value.clone());
    }
    Value::Object(object)
}

pub fn spot_limit_ticket(
    target: &str,
    user_id: u64,
    side: &str,
    price: &str,
    volume: &str,
    client_order_id: &str,
) -> Value {
    json!({
        "target": target,
        "user_id": user_id,
        "side": side,
        "type": "Limit",
        "tif": "GTC",
        "price": price,
        "volume": volume,
        "volume_unit": "base",
        "maker_fee_rate": "0",
        "taker_fee_rate": "0",
        "client_order_id": client_order_id,
        "wait_ms": 0,
    })
}

pub fn perp_limit_ticket(
    target: &str,
    user_id: u64,
    side: &str,
    price: &str,
    volume: &str,
    leverage: u32,
    client_order_id: &str,
) -> Value {
    json!({
        "target": target,
        "user_id": user_id,
        "side": side,
        "type": "Limit",
        "tif": "GTC",
        "price": price,
        "volume": volume,
        "volume_unit": "base",
        "leverage": leverage,
        "maker_fee_rate": "0",
        "taker_fee_rate": "0",
        "client_order_id": client_order_id,
        "wait_ms": 0,
    })
}

/// Midpoint strictly between the best bid and best ask, floored to `tick`.
pub fn midpoint_from_depth(depth: &Value, tick: Decimal) -> TestResult<Decimal> {
    if tick <= Decimal::ZERO {
        return Err(Failure::new("tick must be positive"));
    }
    let best_bid = depth
        .get("bids")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.as_array())
        .and_then(|pair| pair.first())
        .ok_or_else(|| Failure::new(format!("depth missing best bid: {depth}")))?;
    let best_ask = depth
        .get("asks")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.as_array())
        .and_then(|pair| pair.first())
        .ok_or_else(|| Failure::new(format!("depth missing best ask: {depth}")))?;
    let bid = parse_decimal_value(best_bid, "depth.bids[0][0]")?;
    let ask = parse_decimal_value(best_ask, "depth.asks[0][0]")?;
    if bid <= Decimal::ZERO || ask <= bid {
        return Err(Failure::new(format!("invalid depth bid={bid} ask={ask}")));
    }
    let steps = ((bid + ask) / Decimal::from(2) / tick).floor();
    let mut mid = steps * tick;
    if mid <= bid {
        mid = bid + tick;
    }
    if mid >= ask {
        mid = ask - tick;
    }
    if mid <= bid || mid >= ask {
        return Err(Failure::new(format!(
            "spread bid={bid} ask={ask} has no interior tick for {tick}"
        )));
    }
    Ok(mid)
}

pub fn compat_order_query(
    symbol: &str,
    user_id: u64,
    order_id: Option<u64>,
    client_order_id: Option<&str>,
) -> TestResult<Vec<(&'static str, String)>> {
    let mut query = vec![
        ("symbol", symbol.to_string()),
        ("userId", user_id.to_string()),
    ];
    match (order_id, client_order_id) {
        (Some(id), None) => query.push(("orderId", id.to_string())),
        (None, Some(client_id)) => {
            query.push(("origClientOrderId", client_id.to_string()));
        }
        (Some(_), Some(_)) => {
            return Err(Failure::new(
                "compat order query takes either orderId or origClientOrderId, not both",
            ));
        }
        (None, None) => {
            return Err(Failure::new(
                "compat order query needs orderId or origClientOrderId",
            ));
        }
    }
    Ok(query)
}

pub fn find_book_order_entry(book: &Value, sequence: u64) -> Option<&Value> {
    for key in ["bids", "asks", "stops"] {
        if let Some(rows) = book.get(key).and_then(Value::as_array) {
            for row in rows {
                if row
                    .get("order")
                    .and_then(|order| order.get("sequence"))
                    .and_then(Value::as_u64)
                    == Some(sequence)
                {
                    return Some(row);
                }
            }
        }
    }
    None
}

pub fn freeze_asset_amount(body: &Value) -> TestResult<(String, Decimal)> {
    let freeze = body
        .get("economics")
        .and_then(|economics| economics.get("freeze"))
        .ok_or_else(|| Failure::new(format!("freeze response missing economics.freeze: {body}")))?;
    let asset = value_str(freeze, "asset")?.to_string();
    let amount = value_decimal(freeze, "amount")?;
    Ok((asset, amount))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PerpAccountState {
    pub available: Decimal,
    pub held: Decimal,
    pub size: Decimal,
    pub entry_price: Decimal,
    pub margin: Decimal,
    pub realized_pnl: Decimal,
    pub liquidation_price: Decimal,
}

pub fn parse_perp_account(body: &Value) -> TestResult<PerpAccountState> {
    let account = body
        .get("account")
        .ok_or_else(|| Failure::new(format!("perp account missing account block: {body}")))?;
    let available = value_decimal(account, "available")?;
    let held = value_decimal(account, "held")?;
    let instrument = body.get("instrument").and_then(Value::as_u64);
    let rows = body
        .get("positions")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new(format!("perp account missing positions list: {body}")))?;
    let chosen = rows.iter().find_map(|row| {
        let position = row.get("position")?;
        if let Some(wanted) = instrument {
            let matches = position
                .get("instrument")
                .and_then(Value::as_u64)
                .is_none_or(|found| found == wanted);
            if matches {
                return Some(position);
            }
        }
        None
    });
    let Some(position) = chosen else {
        return Ok(PerpAccountState {
            available,
            held,
            size: Decimal::ZERO,
            entry_price: Decimal::ZERO,
            margin: Decimal::ZERO,
            realized_pnl: Decimal::ZERO,
            liquidation_price: Decimal::ZERO,
        });
    };
    Ok(PerpAccountState {
        available,
        held,
        size: value_decimal(position, "size")?,
        entry_price: value_decimal(position, "entry_price")?,
        margin: value_decimal(position, "margin")?,
        realized_pnl: value_decimal(position, "realized_pnl")?,
        liquidation_price: value_decimal(position, "liquidation_price")?,
    })
}

pub fn trade_rows_for_order(rows: &[Value], order_id: u64) -> Vec<&Value> {
    rows.iter()
        .filter(|row| row.get("orderId").and_then(Value::as_u64) == Some(order_id))
        .collect()
}

pub fn sorted_trades_for_order(rows: &[Value], order_id: u64) -> Vec<Value> {
    let mut selected: Vec<Value> = trade_rows_for_order(rows, order_id)
        .into_iter()
        .cloned()
        .collect();
    selected.sort_by_key(|row| {
        (
            row.get("time").and_then(Value::as_u64).unwrap_or(0),
            row.get("tradeId")
                .or_else(|| row.get("id"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
        )
    });
    selected
}

pub fn filter_trade_rows_for_ids(rows: &[Value], order_ids: &[u64]) -> Vec<Value> {
    rows.iter()
        .filter(|row| {
            row.get("orderId")
                .and_then(Value::as_u64)
                .is_some_and(|id| order_ids.contains(&id))
        })
        .cloned()
        .collect()
}

pub fn trade_total(rows: &[Value], field: &str) -> TestResult<Decimal> {
    let mut values = Vec::with_capacity(rows.len());
    for row in rows {
        let value = row
            .get(field)
            .ok_or_else(|| Failure::new(format!("trade row missing {field}: {row}")))?;
        values.push(parse_decimal_value(value, field)?);
    }
    Ok(sum_decimals(values))
}

pub fn fetch_depth(
    client: &mut Client,
    depth_path: &str,
    symbol: &str,
    limit: usize,
) -> TestResult<Value> {
    let response = client.get(
        depth_path,
        &[("symbol", symbol.to_string()), ("limit", limit.to_string())],
    )?;
    let body = require_json_object(&response, Some(200))?;
    Ok(Value::Object(body.clone()))
}

pub fn fetch_midpoint(
    client: &mut Client,
    depth_path: &str,
    symbol: &str,
    tick: Decimal,
) -> TestResult<Decimal> {
    let depth = fetch_depth(client, depth_path, symbol, 5)?;
    midpoint_from_depth(&depth, tick)
}

pub fn fetch_book(client: &mut Client, target: &str, depth: usize) -> TestResult<Value> {
    let response = client.get(
        "/api/v1/book",
        &[("target", target.to_string()), ("depth", depth.to_string())],
    )?;
    let body = require_json_object(&response, Some(200))?;
    Ok(Value::Object(body.clone()))
}

pub fn freeze_preview(client: &mut Client, ticket: &Value) -> TestResult<Value> {
    let response = client.post_json("/api/v1/freeze", ticket, true)?;
    let body = require_json_object(&response, Some(200))?;
    Ok(Value::Object(body.clone()))
}

pub struct NativeOutcome {
    pub placement: Value,
    pub final_view: Value,
}

impl NativeOutcome {
    pub fn intent_id(&self) -> TestResult<String> {
        Ok(value_str(&self.placement, "intent_id")?.to_string())
    }

    pub fn status_url(&self) -> TestResult<String> {
        Ok(value_str(&self.placement, "status_url")?.to_string())
    }

    pub fn sequence(&self) -> TestResult<u64> {
        self.final_view
            .get("engine_sequence")
            .or_else(|| self.final_view.get("sequence"))
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                Failure::new(format!(
                    "native outcome has no engine_sequence: {}",
                    self.final_view
                ))
            })
    }

    pub fn state(&self) -> Option<&str> {
        self.final_view.get("state").and_then(Value::as_str)
    }

    pub fn status(&self) -> Option<&str> {
        self.final_view.get("status").and_then(Value::as_str)
    }
}

pub fn place_native_settle(
    client: &mut Client,
    payload: &Value,
    wanted_states: &[&str],
    timeout: Duration,
    interval: Duration,
    description: &str,
) -> TestResult<NativeOutcome> {
    let response = place_native(client, payload)?;
    require_status(&response, &[200, 202])?;
    let body = require_json_object(&response, None)?.clone();
    let placement = Value::Object(body.clone());
    let final_view = if let Some(status_url) = body.get("status_url").and_then(Value::as_str) {
        poll_until_state(
            client,
            status_url,
            wanted_states,
            timeout,
            interval,
            description,
        )?
    } else {
        let state = extract_lifecycle_state(&placement).unwrap_or_default();
        ensure(
            wanted_states
                .iter()
                .any(|wanted| wanted.eq_ignore_ascii_case(&state)),
            format!(
                "{description}: inline placement reached {state:?}, wanted {wanted_states:?}: {placement}"
            ),
        )?;
        placement.clone()
    };
    Ok(NativeOutcome {
        placement,
        final_view,
    })
}

pub fn fetch_intent_status(
    client: &mut Client,
    intent_id: &str,
    target: &str,
) -> TestResult<Value> {
    let response = client.get(
        &format!("/api/v1/orders/{intent_id}"),
        &[("target", target.to_string())],
    )?;
    let body = require_json_object(&response, Some(200))?;
    let value = Value::Object(body.clone());
    expect_lifecycle(&value, None, None, "intent")?;
    Ok(value)
}

pub fn fetch_compat_order(
    client: &mut Client,
    order_path: &str,
    symbol: &str,
    user_id: u64,
    order_id: Option<u64>,
    client_order_id: Option<&str>,
) -> TestResult<Response> {
    let query = compat_order_query(symbol, user_id, order_id, client_order_id)?;
    client.get(order_path, &query)
}

#[allow(clippy::too_many_arguments)]
pub fn wait_compat_order(
    client: &mut Client,
    order_path: &str,
    symbol: &str,
    user_id: u64,
    order_id: Option<u64>,
    client_order_id: Option<&str>,
    wanted_statuses: &[&str],
    timeout: Duration,
    interval: Duration,
    description: &str,
) -> TestResult<Value> {
    let query = compat_order_query(symbol, user_id, order_id, client_order_id)?;
    poll_until(description, timeout, interval, || {
        let response = client.get(order_path, &query)?;
        if response.status == 200 && response.is_json() {
            if let Some(status) = response.body.get("status").and_then(Value::as_str) {
                if wanted_statuses
                    .iter()
                    .any(|wanted| wanted.eq_ignore_ascii_case(status))
                {
                    return Ok(Some(response.body.clone()));
                }
                if matches!(status, "FILLED" | "CANCELED" | "REJECTED" | "EXPIRED")
                    && !wanted_statuses.is_empty()
                {
                    return Err(Failure::new(format!(
                        "{description}: reached terminal status {status}, wanted {wanted_statuses:?}; {}",
                        response.summary()
                    )));
                }
            }
            return Ok(None);
        }
        if response.status == 400
            && response.is_json()
            && let Some(code) = response.body.get("code").and_then(Value::as_i64)
            && matches!(code, -2011 | -2013)
        {
            return Ok(None);
        }
        Err(Failure::new(format!(
            "{description}: unexpected response; {}",
            response.summary()
        )))
    })
}

#[allow(clippy::too_many_arguments)]
pub fn cancel_compat_order(
    client: &mut Client,
    order_path: &str,
    symbol: &str,
    user_id: u64,
    order_id: Option<u64>,
    client_order_id: Option<&str>,
    timeout: Duration,
    interval: Duration,
    description: &str,
) -> TestResult<Value> {
    let query = compat_order_query(symbol, user_id, order_id, client_order_id)?;
    let response = client.delete(order_path, &query)?;
    require_status(&response, &[200, 202])?;
    let body = require_json_object(&response, None)?;
    let value = Value::Object(body.clone());
    let status = value.get("status").and_then(Value::as_str).unwrap_or("");
    if status.eq_ignore_ascii_case("CANCELED") {
        return Ok(value);
    }
    wait_compat_order(
        client,
        order_path,
        symbol,
        user_id,
        order_id,
        client_order_id,
        &["CANCELED"],
        timeout,
        interval,
        description,
    )
}

pub fn fetch_open_orders(
    client: &mut Client,
    open_path: &str,
    symbol: &str,
    user_id: u64,
) -> TestResult<Vec<Value>> {
    let response = client.get(
        open_path,
        &[
            ("symbol", symbol.to_string()),
            ("userId", user_id.to_string()),
        ],
    )?;
    let rows = require_json_array(&response, Some(200))?;
    Ok(rows.clone())
}

#[allow(clippy::too_many_arguments)]
pub fn cleanup_open_orders_with_prefix(
    client: &mut Client,
    open_path: &str,
    order_path: &str,
    symbol: &str,
    user_id: u64,
    prefix: &str,
    timeout: Duration,
    interval: Duration,
) -> TestResult<usize> {
    let rows = fetch_open_orders(client, open_path, symbol, user_id)?;
    let mut matched = Vec::new();
    for row in rows {
        if let Some(client_id) = row.get("clientOrderId").and_then(Value::as_str)
            && client_id.contains(prefix)
        {
            matched.push(client_id.to_string());
        }
    }
    let mut cancelled = 0usize;
    for client_id in &matched {
        let query = compat_order_query(symbol, user_id, None, Some(client_id))?;
        if let Ok(response) = client.delete(order_path, &query)
            && matches!(response.status, 200 | 202)
        {
            cancelled += 1;
        }
    }
    if !matched.is_empty() {
        let started = std::time::Instant::now();
        loop {
            let remaining = fetch_open_orders(client, open_path, symbol, user_id)?
                .into_iter()
                .filter(|row| {
                    row.get("clientOrderId")
                        .and_then(Value::as_str)
                        .is_some_and(|client_id| client_id.contains(prefix))
                })
                .count();
            if remaining == 0 {
                break;
            }
            if started.elapsed() >= timeout {
                return Err(Failure::new(format!(
                    "cleanup left {remaining} open orders with prefix {prefix:?}"
                )));
            }
            std::thread::sleep(interval);
        }
    }
    Ok(cancelled)
}

pub fn fetch_user_trades(
    client: &mut Client,
    trades_path: &str,
    symbol: &str,
    user_id: u64,
    limit: usize,
) -> TestResult<Vec<Value>> {
    let response = client.get(
        trades_path,
        &[
            ("symbol", symbol.to_string()),
            ("userId", user_id.to_string()),
            ("limit", limit.to_string()),
        ],
    )?;
    let rows = require_json_array(&response, Some(200))?;
    Ok(rows.clone())
}

pub fn fetch_open_value(
    client: &mut Client,
    path: &str,
    query: &[(&str, String)],
) -> TestResult<Value> {
    let response = client.get(path, query)?;
    let body = require_json_object(&response, Some(200))?;
    Ok(Value::Object(body.clone()))
}

pub fn fetch_array_value(
    client: &mut Client,
    path: &str,
    query: &[(&str, String)],
) -> TestResult<Vec<Value>> {
    let response = client.get(path, query)?;
    let body = require_json_array(&response, Some(200))?;
    Ok(body.clone())
}

pub fn combined_asset_totals(balances: &BTreeMap<String, Balance>) -> BTreeMap<String, Decimal> {
    balances
        .iter()
        .map(|(asset, balance)| (asset.clone(), balance.free + balance.locked))
        .collect()
}

pub fn totals_as_balances(totals: &BTreeMap<String, Decimal>) -> BTreeMap<String, Balance> {
    totals
        .iter()
        .map(|(asset, total)| {
            (
                asset.clone(),
                Balance {
                    free: *total,
                    locked: Decimal::ZERO,
                },
            )
        })
        .collect()
}

pub fn spot_totals_after_trades(
    before: &BTreeMap<String, Balance>,
    rows: &[Value],
    base_asset: &str,
    quote_asset: &str,
) -> TestResult<BTreeMap<String, Decimal>> {
    let totals = combined_asset_totals(before);
    let with_trades = crate::oracle::apply_spot_trade_rows(
        &totals_as_balances(&totals),
        rows,
        base_asset,
        quote_asset,
    )?;
    Ok(combined_asset_totals(&with_trades))
}

pub fn expected_balances_after_trade(
    before: &BTreeMap<String, Balance>,
    rows: &[Value],
    base_asset: &str,
    quote_asset: &str,
) -> TestResult<BTreeMap<String, Balance>> {
    crate::oracle::apply_spot_trade_rows(before, rows, base_asset, quote_asset)
}

pub fn ensure_non_negative(balances: &BTreeMap<String, Balance>) -> TestResult<()> {
    for (asset, balance) in balances {
        ensure(
            balance.free >= Decimal::ZERO && balance.locked >= Decimal::ZERO,
            format!(
                "{asset} balance is negative: free={} locked={}",
                decimal_text(balance.free),
                decimal_text(balance.locked)
            ),
        )?;
    }
    Ok(())
}

pub fn parse_price_tick(ctx_tick: &str, label: &str) -> TestResult<Decimal> {
    parse_decimal_str(ctx_tick, label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assertions::response_detail;
    use crate::client::Response;
    use serde_json::json;

    #[test]
    fn merge_fields_and_ticket_builders_shape_requests() {
        let base = spot_limit_ticket("gbpusd", 7, "Buy", "1.2", "0.01", "cid");
        let merged = merge_fields(&base, &[("tif", json!("IOC")), ("price", json!("1.3"))]);
        assert_eq!(merged["tif"], "IOC");
        assert_eq!(merged["price"], "1.3");
        assert_eq!(merged["target"], "gbpusd");
        let perp = perp_limit_ticket("btcusdt-perp", 7, "Sell", "40000", "0.0001", 5, "pid");
        assert_eq!(perp["leverage"], 5);
        assert_eq!(perp["volume_unit"], "base");
    }

    #[test]
    fn native_outcome_reads_polled_or_inline_sequence() {
        let polled = NativeOutcome {
            placement: json!({"status_url": "/api/v1/orders/1"}),
            final_view: json!({"engine_sequence": 42, "state": "open"}),
        };
        assert_eq!(polled.sequence().unwrap(), 42);
        let inline = NativeOutcome {
            placement: json!({"sequence": 7, "state": "open"}),
            final_view: json!({"sequence": 7, "state": "open"}),
        };
        assert_eq!(inline.sequence().unwrap(), 7);
        let rejected = NativeOutcome {
            placement: json!({}),
            final_view: json!({"state": "rejected"}),
        };
        assert!(rejected.sequence().is_err());
    }

    #[test]
    fn midpoint_is_strictly_inside_spread_and_on_tick() {
        let depth = json!({
            "bids": [["1.44006", "1"], ["1.44", "2"]],
            "asks": [["1.44016", "1"]]
        });
        let tick = Decimal::from_str_exact("0.00001").unwrap();
        let mid = midpoint_from_depth(&depth, tick).unwrap();
        assert_eq!(mid, Decimal::from_str_exact("1.44011").unwrap());
        let wide = json!({
            "bids": [["1.44000", "1"]],
            "asks": [["1.44002", "1"]]
        });
        assert_eq!(
            midpoint_from_depth(&wide, tick).unwrap(),
            Decimal::from_str_exact("1.44001").unwrap()
        );
        let tight = json!({
            "bids": [["1.44000", "1"]],
            "asks": [["1.44001", "1"]]
        });
        assert!(midpoint_from_depth(&tight, tick).is_err());
        let big_tick = Decimal::from_str_exact("0.00002").unwrap();
        assert!(midpoint_from_depth(&wide, big_tick).is_err());
        assert!(midpoint_from_depth(&json!({"bids": []}), tick).is_err());
        assert!(midpoint_from_depth(&depth, Decimal::ZERO).is_err());
        assert!(
            midpoint_from_depth(
                &json!({"bids": [["1.5", "1"]], "asks": [["1.4", "1"]]}),
                tick
            )
            .is_err()
        );
    }

    #[test]
    fn compat_order_query_and_book_lookup() {
        let query = compat_order_query("GBPUSD", 1000, Some(42), None).unwrap();
        assert!(query.contains(&("orderId", "42".to_string())));
        let by_client = compat_order_query("GBPUSD", 1000, None, Some("cid")).unwrap();
        assert!(by_client.contains(&("origClientOrderId", "cid".to_string())));
        assert!(compat_order_query("GBPUSD", 1000, None, None).is_err());
        assert!(compat_order_query("GBPUSD", 1000, Some(1), Some("cid")).is_err());

        let book = json!({
            "bids": [{"order": {"sequence": 10, "price": "1.2", "volume": "0.1"}}],
            "asks": [],
            "stops": [{"order": {"sequence": 11, "stop_price": "1.3"}}]
        });
        assert_eq!(
            find_book_order_entry(&book, 10).and_then(|entry| entry["order"]["price"].as_str()),
            Some("1.2")
        );
        assert_eq!(
            find_book_order_entry(&book, 11)
                .and_then(|entry| entry["order"]["stop_price"].as_str()),
            Some("1.3")
        );
        assert!(find_book_order_entry(&book, 12).is_none());
    }

    #[test]
    fn freeze_helper_extracts_asset_and_amount() {
        let body = json!({"economics": {"freeze": {"asset": "USD", "amount": "1.25"}}});
        assert_eq!(
            freeze_asset_amount(&body).unwrap(),
            ("USD".to_string(), Decimal::from_str_exact("1.25").unwrap())
        );
        assert!(freeze_asset_amount(&json!({})).is_err());
        assert!(freeze_asset_amount(&json!({"economics": {"freeze": {"asset": "USD"}}})).is_err());
    }

    #[test]
    fn perp_account_parser_handles_empty_and_selected_instrument() {
        let empty =
            json!({"instrument": 1, "account": {"available": "10", "held": "2"}, "positions": []});
        let state = parse_perp_account(&empty).unwrap();
        assert_eq!(state.available, Decimal::from_str_exact("10").unwrap());
        assert_eq!(state.held, Decimal::from_str_exact("2").unwrap());
        assert!(state.size.is_zero());
        assert!(state.liquidation_price.is_zero());

        let body = json!({
            "instrument": 2,
            "account": {"available": "9.5", "held": "0.5"},
            "positions": [
                {"position": {"instrument": 1, "size": "1", "entry_price": "100", "margin": "1", "realized_pnl": "0", "liquidation_price": "10"}},
                {"position": {"instrument": 2, "size": "-0.5", "entry_price": "200", "margin": "20", "realized_pnl": "-1", "liquidation_price": "300"}}
            ]
        });
        let state = parse_perp_account(&body).unwrap();
        assert_eq!(state.size, Decimal::from_str_exact("-0.5").unwrap());
        assert_eq!(state.entry_price, Decimal::from_str_exact("200").unwrap());
        assert_eq!(state.margin, Decimal::from_str_exact("20").unwrap());
        assert_eq!(state.realized_pnl, Decimal::from_str_exact("-1").unwrap());
        assert_eq!(
            state.liquidation_price,
            Decimal::from_str_exact("300").unwrap()
        );
        assert!(parse_perp_account(&json!({})).is_err());
    }

    #[test]
    fn trade_row_filters_sort_and_totals_are_exact() {
        let rows = vec![
            json!({"orderId": 7, "time": 20, "tradeId": 2, "qty": "0.02", "commission": "0.001"}),
            json!({"orderId": 8, "time": 10, "tradeId": 1, "qty": "0.01", "commission": "0.002"}),
            json!({"orderId": 7, "time": 10, "tradeId": 1, "qty": "0.01", "commission": "0.003"}),
        ];
        let selected = sorted_trades_for_order(&rows, 7);
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0]["time"], 10);
        assert_eq!(selected[1]["time"], 20);
        assert_eq!(
            trade_total(&selected, "qty").unwrap(),
            Decimal::from_str_exact("0.03").unwrap()
        );
        assert_eq!(
            trade_total(&selected, "commission").unwrap(),
            Decimal::from_str_exact("0.004").unwrap()
        );
        assert!(trade_total(&rows[..1], "missing").is_err());
        assert_eq!(sorted_trades_for_order(&rows, 99).len(), 0);
        let filtered = filter_trade_rows_for_ids(&rows, &[7, 99]);
        assert_eq!(filtered.len(), 2);
        assert!(filter_trade_rows_for_ids(&rows, &[]).is_empty());
    }

    #[test]
    fn native_outcome_accessors_and_balance_helpers_work() {
        let outcome = NativeOutcome {
            placement: json!({"intent_id": "9", "status_url": "/api/v1/orders/9?target=x"}),
            final_view: json!({"state": "open", "status": "NEW", "engine_sequence": 12}),
        };
        assert_eq!(outcome.intent_id().unwrap(), "9");
        assert_eq!(outcome.status_url().unwrap(), "/api/v1/orders/9?target=x");
        assert_eq!(outcome.sequence().unwrap(), 12);
        assert_eq!(outcome.state(), Some("open"));
        assert_eq!(outcome.status(), Some("NEW"));

        let mut balances = BTreeMap::new();
        balances.insert(
            "USD".to_string(),
            Balance {
                free: Decimal::from_str_exact("10").unwrap(),
                locked: Decimal::from_str_exact("1").unwrap(),
            },
        );
        let totals = combined_asset_totals(&balances);
        assert_eq!(
            totals.get("USD"),
            Some(&Decimal::from_str_exact("11").unwrap())
        );
        let trade_rows = vec![json!({
            "isBuyer": true, "qty": "1", "quoteQty": "2",
            "commission": "0.1", "commissionAsset": "USD"
        })];
        let after = spot_totals_after_trades(&balances, &trade_rows, "GBP", "USD").unwrap();
        assert_eq!(
            after.get("USD").unwrap(),
            &Decimal::from_str_exact("8.9").unwrap()
        );
        assert_eq!(
            totals_as_balances(&totals).get("USD").unwrap().free,
            Decimal::from_str_exact("11").unwrap()
        );
        ensure_non_negative(&balances).unwrap();
        balances.get_mut("USD").unwrap().free = Decimal::from(-1);
        assert!(ensure_non_negative(&balances).is_err());
        assert!(parse_price_tick("0.01", "tick").unwrap() > Decimal::ZERO);
        assert!(parse_price_tick("bad", "tick").is_err());
    }

    #[test]
    fn response_requirement_helpers_compile_with_shared_types() {
        let response = Response {
            method: "GET".into(),
            path: "/x".into(),
            status: 200,
            headers: BTreeMap::new(),
            content_type: "application/json".into(),
            body: json!({}),
            raw: b"{}".to_vec(),
            elapsed_ms: 1,
        };
        assert!(require_json_object(&response, Some(200)).is_ok());
        assert!(require_json_object(&response, Some(400)).is_err());
        assert!(!response_detail(Some(&response)).is_empty());
    }
}
