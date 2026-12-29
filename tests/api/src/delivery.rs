//! Shared public-REST helpers for inverse delivery futures.

use std::collections::BTreeMap;
use std::time::Duration;

use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::assertions::{
    Failure, TestResult, ensure, poll_until, require_json_array, require_json_object,
    require_status,
};
use crate::client::{Client, Response};
use crate::flows::{
    cancel_native, place_native, transfer_request, value_decimal, value_str, wait_transfer_complete,
};
use crate::oracle::{Balance, balances_from_assets_body, parse_decimal_value};
use crate::stack::TestContext;
use crate::trading::{PerpAccountState, fetch_open_orders, parse_perp_account};

pub const BTC_DELIVERY_SYMBOL: &str = "BTCUSD-270326";
pub const BTC_DELIVERY_TARGET: &str = "btcusd-270326";
pub const BTC_DELIVERY_CONTRACT: u64 = 2;

pub fn contracts(client: &mut Client) -> TestResult<Vec<Value>> {
    let response = client.get("/delivery/v1/contracts", &[])?;
    Ok(require_json_array(&response, Some(200))?.clone())
}

pub fn contract<'a>(rows: &'a [Value], symbol: &str) -> TestResult<&'a Value> {
    rows.iter()
        .find(|row| row.get("symbol").and_then(Value::as_str) == Some(symbol))
        .ok_or_else(|| Failure::new(format!("delivery contract {symbol} missing from catalog")))
}

pub fn mark(client: &mut Client, symbol: &str) -> TestResult<Value> {
    let response = client.get(&format!("/delivery/v1/mark/{symbol}"), &[])?;
    Ok(Value::Object(
        require_json_object(&response, Some(200))?.clone(),
    ))
}

pub fn account_body(client: &mut Client, symbol: &str, user: u64) -> TestResult<Value> {
    let response = client.get(
        "/delivery/v1/account",
        &[
            ("symbol", symbol.to_string()),
            ("user_id", user.to_string()),
        ],
    )?;
    Ok(Value::Object(
        require_json_object(&response, Some(200))?.clone(),
    ))
}

pub fn account_balances(
    client: &mut Client,
    symbol: &str,
    user: u64,
) -> TestResult<BTreeMap<String, Balance>> {
    let body = account_body(client, symbol, user)?;
    balances_from_assets_body(&body)
}

pub fn shared_account_body(client: &mut Client, target: &str, user: u64) -> TestResult<Value> {
    let response = client.get(
        "/api/v1/perp/account",
        &[
            ("target", target.to_string()),
            ("user_id", user.to_string()),
        ],
    )?;
    Ok(Value::Object(
        require_json_object(&response, Some(200))?.clone(),
    ))
}

pub fn shared_account_state(
    client: &mut Client,
    target: &str,
    user: u64,
) -> TestResult<PerpAccountState> {
    let body = shared_account_body(client, target, user)?;
    parse_perp_account(&body)
}

pub fn positions(client: &mut Client, symbol: &str, user: u64) -> TestResult<Vec<Value>> {
    let response = client.get(
        "/delivery/v1/positions",
        &[
            ("symbol", symbol.to_string()),
            ("user_id", user.to_string()),
        ],
    )?;
    Ok(require_json_array(&response, Some(200))?.clone())
}

pub fn orders(
    client: &mut Client,
    symbol: &str,
    user: u64,
    limit: usize,
) -> TestResult<Vec<Value>> {
    let response = client.get(
        "/delivery/v1/orders",
        &[
            ("symbol", symbol.to_string()),
            ("user_id", user.to_string()),
            ("limit", limit.to_string()),
        ],
    )?;
    Ok(require_json_array(&response, Some(200))?.clone())
}

pub fn settlements(client: &mut Client, symbol: &str, limit: usize) -> TestResult<Value> {
    let response = client.get(
        "/delivery/v1/settlements",
        &[("symbol", symbol.to_string()), ("limit", limit.to_string())],
    )?;
    Ok(Value::Object(
        require_json_object(&response, Some(200))?.clone(),
    ))
}

pub fn book(client: &mut Client, target: &str, depth: usize) -> TestResult<Value> {
    let response = client.get(
        "/api/v1/book",
        &[("target", target.to_string()), ("depth", depth.to_string())],
    )?;
    Ok(Value::Object(
        require_json_object(&response, Some(200))?.clone(),
    ))
}

pub fn book_level(book: &Value, side: &str, index: usize) -> TestResult<(Decimal, Decimal, u64)> {
    let row = book
        .get(side)
        .and_then(Value::as_array)
        .and_then(|rows| rows.get(index))
        .ok_or_else(|| Failure::new(format!("delivery book missing {side}[{index}]: {book}")))?;
    let order = row
        .get("order")
        .ok_or_else(|| Failure::new(format!("delivery book level missing order: {row}")))?;
    let price = parse_decimal_value(
        order
            .get("price")
            .ok_or_else(|| Failure::new("delivery book level missing price"))?,
        "book.price",
    )?;
    let volume = parse_decimal_value(
        order
            .get("volume")
            .ok_or_else(|| Failure::new("delivery book level missing volume"))?,
        "book.volume",
    )?;
    let owner = order.get("owner_id").and_then(Value::as_u64).unwrap_or(0);
    Ok((price, volume, owner))
}

pub fn best_bid_ask(book: &Value) -> TestResult<(Decimal, Decimal)> {
    let (bid, _, _) = book_level(book, "bids", 0)?;
    let (ask, _, _) = book_level(book, "asks", 0)?;
    Ok((bid, ask))
}

/// Poll the public delivery book until both sides are quoted, then return the
/// top of book. The external maker briefly withdraws quotes while repricing.
pub fn wait_best_bid_ask(
    client: &mut Client,
    target: &str,
    depth: usize,
    timeout: Duration,
    interval: Duration,
    label: &str,
) -> TestResult<(Decimal, Decimal)> {
    poll_until(label, timeout, interval, || {
        let snapshot = book(client, target, depth)?;
        match best_bid_ask(&snapshot) {
            Ok((bid, ask)) => Ok(Some((bid, ask))),
            Err(_) => Ok(None),
        }
    })
}

pub fn interior_price(bid: Decimal, ask: Decimal, tick: Decimal) -> TestResult<Decimal> {
    if tick <= Decimal::ZERO || bid <= Decimal::ZERO || ask <= bid {
        return Err(Failure::new(format!(
            "invalid delivery spread bid={bid} ask={ask} tick={tick}"
        )));
    }
    let mut mid = ((bid + ask) / Decimal::from(2) / tick).floor() * tick;
    if mid <= bid {
        mid = bid + tick;
    }
    if mid >= ask {
        mid = ask - tick;
    }
    if mid <= bid || mid >= ask {
        return Err(Failure::new(format!(
            "no interior delivery tick for bid={bid} ask={ask} tick={tick}"
        )));
    }
    Ok(mid)
}

pub fn next_interior_tick(
    current: Decimal,
    bid: Decimal,
    ask: Decimal,
    tick: Decimal,
) -> TestResult<Decimal> {
    let up = current + tick;
    if up > bid && up < ask {
        return Ok(up);
    }
    let down = current - tick;
    if down > bid && down < ask {
        return Ok(down);
    }
    Err(Failure::new(format!(
        "no second interior delivery tick around {current} for bid={bid} ask={ask}"
    )))
}

#[allow(clippy::too_many_arguments)]
pub fn ticket(
    target: &str,
    user: u64,
    side: &str,
    order_type: &str,
    tif: &str,
    price: Option<&str>,
    volume: &str,
    leverage: u32,
    reduce_only: bool,
    client_order_id: &str,
) -> Value {
    let mut ticket = json!({
        "target": target,
        "user_id": user,
        "side": side,
        "type": order_type,
        "tif": tif,
        "volume": volume,
        "volume_unit": "base",
        "leverage": leverage,
        "reduce_only": reduce_only,
        "maker_fee_rate": "0.0002",
        "taker_fee_rate": "0.0005",
        "client_order_id": client_order_id,
        "wait_ms": 2_000,
    });
    if let Some(price) = price {
        ticket["price"] = json!(price);
    }
    ticket
}

pub fn deposit_collateral(
    ctx: &mut TestContext,
    user: u64,
    symbol: &str,
    amount: &str,
    label: &str,
) -> TestResult<String> {
    let client_transfer_id = ctx.client_id(label);
    let response = transfer_request(
        &mut ctx.client,
        user,
        symbol,
        "deposit",
        amount,
        &client_transfer_id,
        true,
    )?;
    require_status(&response, &[202])?;
    let body = require_json_object(&response, Some(202))?.clone();
    let transfer_id = body["transfer_id"]
        .as_str()
        .ok_or_else(|| Failure::new("delivery deposit missing transfer_id"))?
        .to_string();
    let timeout = ctx.timing().transfer_timeout();
    let interval = ctx.timing().poll_interval();
    wait_transfer_complete(&mut ctx.client, user, &transfer_id, None, timeout, interval)?;
    Ok(transfer_id)
}

pub fn withdraw_all_collateral(
    ctx: &mut TestContext,
    user: u64,
    symbol: &str,
    target: &str,
    timeout: Duration,
    interval: Duration,
) -> TestResult<Decimal> {
    let state = shared_account_state(&mut ctx.client, target, user)?;
    if state.available <= Decimal::ZERO {
        return Ok(Decimal::ZERO);
    }
    let amount = state.available;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let label = format!("dlv-withdraw-{user}-{stamp}");
    let client_transfer_id = ctx.client_id(&label);
    let response = transfer_request(
        &mut ctx.client,
        user,
        symbol,
        "withdraw",
        &amount.to_string(),
        &client_transfer_id,
        true,
    )?;
    require_status(&response, &[202])?;
    let body = require_json_object(&response, Some(202))?.clone();
    let transfer_id = body["transfer_id"]
        .as_str()
        .ok_or_else(|| Failure::new("delivery withdrawal missing transfer_id"))?
        .to_string();
    let transfer_timeout = ctx.timing().transfer_timeout();
    wait_transfer_complete(
        &mut ctx.client,
        user,
        &transfer_id,
        None,
        transfer_timeout,
        interval,
    )?;
    poll_until(
        &format!("delivery user {user} collateral withdrawn"),
        timeout,
        interval,
        || {
            let state = shared_account_state(&mut ctx.client, target, user)?;
            if state.available.is_zero() && state.held.is_zero() {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        },
    )?;
    Ok(amount)
}

pub fn delivery_order_row(
    client: &mut Client,
    symbol: &str,
    user: u64,
    client_order_id: &str,
) -> TestResult<Option<Value>> {
    let rows = orders(client, symbol, user, 256)?;
    Ok(rows
        .into_iter()
        .find(|row| row.get("clientOrderId").and_then(Value::as_str) == Some(client_order_id)))
}

#[allow(clippy::too_many_arguments)]
pub fn wait_order_status(
    client: &mut Client,
    symbol: &str,
    user: u64,
    client_order_id: &str,
    wanted: &[&str],
    timeout: Duration,
    interval: Duration,
    label: &str,
) -> TestResult<Value> {
    poll_until(label, timeout, interval, || {
        let Some(row) = delivery_order_row(client, symbol, user, client_order_id)? else {
            return Ok(None);
        };
        let status = row.get("status").and_then(Value::as_str).unwrap_or("");
        if wanted.iter().any(|want| want.eq_ignore_ascii_case(status)) {
            return Ok(Some(row));
        }
        if matches!(status, "FILLED" | "CANCELED" | "REJECTED" | "EXPIRED") {
            return Err(Failure::new(format!(
                "{label}: terminal status {status}, wanted {wanted:?}: {row}"
            )));
        }
        Ok(None)
    })
}

pub fn wait_order_status_any_terminal(
    client: &mut Client,
    symbol: &str,
    user: u64,
    client_order_id: &str,
    timeout: Duration,
    interval: Duration,
    label: &str,
) -> TestResult<Value> {
    poll_until(label, timeout, interval, || {
        let Some(row) = delivery_order_row(client, symbol, user, client_order_id)? else {
            return Ok(None);
        };
        let status = row.get("status").and_then(Value::as_str).unwrap_or("");
        if matches!(status, "FILLED" | "CANCELED" | "REJECTED" | "EXPIRED") {
            return Ok(Some(row));
        }
        Ok(None)
    })
}

pub fn conditionals(client: &mut Client, target: &str, user: u64) -> TestResult<Vec<Value>> {
    let response = client.get(
        "/api/v1/perp/conditionals",
        &[
            ("target", target.to_string()),
            ("user_id", user.to_string()),
            ("limit", "256".to_string()),
        ],
    )?;
    Ok(require_json_array(&response, Some(200))?.clone())
}

pub fn conditional(client: &mut Client, target: &str, order_id: &str) -> TestResult<Value> {
    let response = client.get(
        &format!("/api/v1/perp/conditionals/{order_id}"),
        &[("target", target.to_string())],
    )?;
    Ok(Value::Object(
        require_json_object(&response, Some(200))?.clone(),
    ))
}

pub fn cancel_conditional(
    client: &mut Client,
    target: &str,
    user: u64,
    order_id: &str,
) -> TestResult<Value> {
    let response = client.post_json(
        &format!("/api/v1/perp/conditionals/{order_id}/cancel?target={target}&user_id={user}"),
        &json!({}),
        true,
    )?;
    Ok(Value::Object(
        require_json_object(&response, Some(200))?.clone(),
    ))
}

pub fn cancel_pending_conditionals(
    ctx: &mut TestContext,
    target: &str,
    user: u64,
) -> TestResult<()> {
    let response = ctx.client.get(
        "/api/v1/perp/conditionals",
        &[
            ("target", target.to_string()),
            ("user_id", user.to_string()),
            ("limit", "256".to_string()),
        ],
    )?;
    let rows = require_json_array(&response, Some(200))?.clone();
    for row in rows {
        if row.get("state").and_then(Value::as_str) == Some("pending")
            && let Some(id) = row.get("id").and_then(Value::as_str)
        {
            let path =
                format!("/api/v1/perp/conditionals/{id}/cancel?target={target}&user_id={user}");
            let _ = ctx.client.post_json(&path, &json!({}), true)?;
        }
    }
    Ok(())
}

pub fn cleanup_delivery(
    ctx: &mut TestContext,
    target: &str,
    symbol: &str,
    user: u64,
    prefix: &str,
    timeout: Duration,
    interval: Duration,
) -> TestResult<()> {
    cancel_pending_conditionals(ctx, target, user)?;
    let rows = fetch_open_orders(&mut ctx.client, "/fapi/v1/openOrders", symbol, user)?;
    for row in rows {
        let Some(client_id) = row.get("clientOrderId").and_then(Value::as_str) else {
            continue;
        };
        if !client_id.contains(prefix) {
            continue;
        }
        let side = match row.get("side").and_then(Value::as_str) {
            Some("BUY") => "Buy",
            Some("SELL") => "Sell",
            other => {
                return Err(Failure::new(format!(
                    "unexpected open delivery order side {other:?}: {row}"
                )));
            }
        };
        let price = row
            .get("price")
            .and_then(Value::as_str)
            .ok_or_else(|| Failure::new(format!("open delivery order missing price: {row}")))?;
        let sequence = row
            .get("orderId")
            .and_then(Value::as_u64)
            .ok_or_else(|| Failure::new(format!("open delivery order missing orderId: {row}")))?;
        let response = cancel_native(&mut ctx.client, target, user, side, price, sequence, 2_000)?;
        let _ = require_json_object(&response, None)?;
    }
    for _ in 0..8 {
        if let Some(state) = shared_account_state(&mut ctx.client, target, user).ok()
            && !state.size.is_zero()
        {
            let side = if state.size > Decimal::ZERO {
                "Sell"
            } else {
                "Buy"
            };
            let ticket = ticket(
                target,
                user,
                side,
                "Market",
                "IOC",
                None,
                &state.size.abs().to_string(),
                5,
                true,
                &ctx.client_id(&format!("dlv-cleanup-flat-{}", state.size)),
            );
            let response = place_native(&mut ctx.client, &ticket)?;
            let _ = response;
            let _ = poll_until("cleanup delivery flatten", timeout, interval, || {
                let state = shared_account_state(&mut ctx.client, target, user)?;
                if state.size.is_zero() {
                    Ok(Some(()))
                } else {
                    Ok(None)
                }
            });
        }
    }
    poll_until("cleanup delivery open orders", timeout, interval, || {
        let rows = fetch_open_orders(&mut ctx.client, "/fapi/v1/openOrders", symbol, user)?;
        if rows.iter().all(|row| {
            row.get("clientOrderId")
                .and_then(Value::as_str)
                .is_none_or(|cid| !cid.contains(prefix))
        }) {
            Ok(Some(()))
        } else {
            Ok(None)
        }
    })?;
    Ok(())
}

pub fn place_ok(response: &Response) -> TestResult<Value> {
    require_status(response, &[200, 202])?;
    Ok(Value::Object(require_json_object(response, None)?.clone()))
}

pub fn event_cursor(client: &mut Client, target: &str) -> TestResult<(u64, u32)> {
    let response = client.get(
        "/api/v1/events",
        &[("target", target.to_string()), ("limit", "1".to_string())],
    )?;
    let body = require_json_object(&response, Some(200))?;
    let last = body
        .get("last_event_id")
        .ok_or_else(|| Failure::new(format!("events response missing last_event_id: {body:?}")))?;
    let log_index = last
        .get("log_index")
        .and_then(Value::as_u64)
        .ok_or_else(|| Failure::new("events last_event_id missing log_index"))?;
    let ordinal =
        last.get("ordinal")
            .and_then(Value::as_u64)
            .ok_or_else(|| Failure::new("events last_event_id missing ordinal"))? as u32;
    Ok((log_index, ordinal))
}

pub fn events_after(
    client: &mut Client,
    target: &str,
    cursor: (u64, u32),
    max_pages: usize,
) -> TestResult<Vec<Value>> {
    let mut events = Vec::new();
    let mut after = cursor;
    for _ in 0..max_pages {
        let response = client.get(
            "/api/v1/events",
            &[
                ("target", target.to_string()),
                ("after_log_index", after.0.to_string()),
                ("after_ordinal", after.1.to_string()),
                ("limit", "1000".to_string()),
            ],
        )?;
        let body = require_json_object(&response, Some(200))?.clone();
        let page = body
            .get("events")
            .and_then(Value::as_array)
            .ok_or_else(|| Failure::new(format!("events page missing events: {body:?}")))?;
        if page.is_empty() {
            break;
        }
        events.extend(page.iter().cloned());
        let next = body.get("next_after").or_else(|| body.get("last_event_id"));
        let Some(next) = next else {
            break;
        };
        after = (
            next.get("log_index").and_then(Value::as_u64).unwrap_or(0),
            next.get("ordinal").and_then(Value::as_u64).unwrap_or(0) as u32,
        );
        let has_more = body
            .get("has_more")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !has_more {
            break;
        }
    }
    Ok(events)
}

pub fn wait_fill_events(
    client: &mut Client,
    target: &str,
    cursor: (u64, u32),
    expected: &[(u64, Decimal)],
    timeout: Duration,
    interval: Duration,
    label: &str,
) -> TestResult<Vec<Value>> {
    poll_until(label, timeout, interval, || {
        let events = events_after(client, target, cursor, 64)?;
        let mut totals: BTreeMap<u64, Decimal> = BTreeMap::new();
        for expected_seq in expected {
            totals.insert(expected_seq.0, Decimal::ZERO);
        }
        let mut matched = Vec::new();
        for event in &events {
            if event.get("kind").and_then(Value::as_str) != Some("fill") {
                continue;
            }
            let sequence = event.get("order_sequence").and_then(Value::as_u64);
            let counterparty = event.get("counterparty_sequence").and_then(Value::as_u64);
            let relevant = [sequence, counterparty]
                .into_iter()
                .flatten()
                .filter(|seq| totals.contains_key(seq))
                .collect::<Vec<_>>();
            if relevant.is_empty() {
                continue;
            }
            let volume = value_decimal(event, "volume")?;
            for seq in relevant {
                *totals.get_mut(&seq).unwrap() += volume;
            }
            matched.push(event.clone());
        }
        if expected
            .iter()
            .all(|(seq, wanted)| totals.get(seq).copied().unwrap_or(Decimal::ZERO) >= *wanted)
        {
            Ok(Some(matched))
        } else {
            Ok(None)
        }
    })
}

pub fn fill_price_for(events: &[Value], order_sequence: u64) -> TestResult<Decimal> {
    let event = events
        .iter()
        .find(|event| {
            event.get("kind").and_then(Value::as_str) == Some("fill")
                && (event.get("order_sequence").and_then(Value::as_u64) == Some(order_sequence)
                    || event.get("counterparty_sequence").and_then(Value::as_u64)
                        == Some(order_sequence))
        })
        .ok_or_else(|| Failure::new(format!("no fill event for sequence {order_sequence}")))?;
    value_decimal(event, "price")
}

pub fn value_dec(value: &Value, key: &str) -> TestResult<Decimal> {
    value_decimal(value, key)
}

pub fn value_text(value: &Value, key: &str) -> TestResult<String> {
    Ok(value_str(value, key)?.to_string())
}

pub fn ensure_flat(state: &PerpAccountState, label: &str) -> TestResult<()> {
    ensure(
        state.size.is_zero() && state.margin.is_zero() && state.held.is_zero(),
        format!("{label}: expected flat/zero hold, got {state:?}"),
    )
}

pub fn body_instrument(body: &Value) -> TestResult<u64> {
    body.get("instrument")
        .and_then(Value::as_u64)
        .ok_or_else(|| Failure::new(format!("delivery account missing instrument: {body}")))
}

pub fn body_account_numbers(body: &Value) -> TestResult<(Decimal, Decimal)> {
    let account = body
        .get("account")
        .ok_or_else(|| Failure::new(format!("delivery account missing account block: {body}")))?;
    Ok((
        value_decimal(account, "available")?,
        value_decimal(account, "held")?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oracle::{decimal_text, parse_decimal_str};

    #[test]
    fn book_and_spread_helpers_select_interior_ticks() {
        let book = json!({
            "bids": [{"order": {"price": "48284.5", "volume": "1", "owner_id": 9001}}],
            "asks": [{"order": {"price": "48324.2", "volume": "1", "owner_id": 9001}}]
        });
        let (bid, ask) = best_bid_ask(&book).unwrap();
        assert_eq!(bid, Decimal::from_str_exact("48284.5").unwrap());
        assert_eq!(ask, Decimal::from_str_exact("48324.2").unwrap());
        let tick = Decimal::from_str_exact("0.1").unwrap();
        let mid = interior_price(bid, ask, tick).unwrap();
        assert_eq!(decimal_text(mid), "48304.3");
        let next = next_interior_tick(mid, bid, ask, tick).unwrap();
        assert_eq!(decimal_text(next), "48304.4");
        let down = next_interior_tick(mid, bid, Decimal::from_str_exact("48304.4").unwrap(), tick)
            .unwrap();
        assert_eq!(decimal_text(down), "48304.2");
        assert!(interior_price(bid, bid + tick, tick).is_err());
        assert!(interior_price(Decimal::ZERO, ask, tick).is_err());
        assert!(book_level(&book, "stops", 0).is_err());
    }

    #[test]
    fn ticket_omits_market_price_and_preserves_fields() {
        let limit = ticket(
            BTC_DELIVERY_TARGET,
            7,
            "Buy",
            "Limit",
            "GTC",
            Some("48000.1"),
            "1",
            5,
            false,
            "cid",
        );
        assert_eq!(limit["price"], "48000.1");
        assert_eq!(limit["volume_unit"], "base");
        assert_eq!(limit["maker_fee_rate"], "0.0002");
        let market = ticket(
            BTC_DELIVERY_TARGET,
            7,
            "Sell",
            "Market",
            "IOC",
            None,
            "1",
            5,
            true,
            "mid",
        );
        assert!(market.get("price").is_none());
        assert_eq!(market["reduce_only"], true);
    }

    #[test]
    fn account_parsers_require_expected_nested_fields() {
        let body = json!({
            "instrument": 2,
            "account": {"available": "0.5", "held": "0.1", "seq": 1},
            "positions": []
        });
        assert_eq!(body_instrument(&body).unwrap(), 2);
        let (available, held) = body_account_numbers(&body).unwrap();
        assert_eq!(available, Decimal::from_str_exact("0.5").unwrap());
        assert_eq!(held, Decimal::from_str_exact("0.1").unwrap());
        assert!(body_instrument(&json!({})).is_err());
        assert!(body_account_numbers(&json!({})).is_err());
        assert!(body_account_numbers(&json!({"account": {}})).is_err());
        let _ = parse_decimal_str;
    }
}
