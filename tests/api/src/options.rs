//! Shared public-REST helpers for options contracts, quotes, orders and accounts.

use std::time::Duration;

use rust_decimal::Decimal;
use serde_json::{Map, Value, json};

use crate::assertions::{
    Failure, TestResult, ensure, poll_until, require_json_array, require_json_object,
    require_status,
};
use crate::client::{Client, Response};
use crate::flows::{transfer_request, value_decimal, wait_transfer_complete};
use crate::oracle::{OptionAccountOracle, OptionPositionOracle, parse_decimal_value};
use crate::stack::TestContext;

pub fn contract(client: &mut Client, symbol: &str) -> TestResult<Value> {
    let response = client.get("/options/v1/contract", &[("symbol", symbol.to_string())])?;
    Ok(Value::Object(
        require_json_object(&response, Some(200))?.clone(),
    ))
}

pub fn contracts(client: &mut Client, underlying: Option<&str>) -> TestResult<Vec<Value>> {
    let mut query: Vec<(&'static str, String)> = Vec::new();
    if let Some(underlying) = underlying {
        query.push(("underlying", underlying.to_string()));
    }
    let response = client.get("/options/v1/contracts", &query)?;
    Ok(require_json_array(&response, Some(200))?.clone())
}

pub fn chain(client: &mut Client, symbol: &str, limit: usize) -> TestResult<Value> {
    let response = client.get(
        "/options/v1/chain",
        &[("symbol", symbol.to_string()), ("limit", limit.to_string())],
    )?;
    Ok(Value::Object(
        require_json_object(&response, Some(200))?.clone(),
    ))
}

pub fn mark(client: &mut Client, symbol: &str) -> TestResult<Value> {
    let response = client.get("/options/v1/mark", &[("symbol", symbol.to_string())])?;
    Ok(Value::Object(
        require_json_object(&response, Some(200))?.clone(),
    ))
}

pub fn mark_price(mark_view: &Value) -> TestResult<Decimal> {
    let price = value_decimal(mark_view, "markPrice")?;
    ensure(
        price > Decimal::ZERO && mark_view.get("healthy").and_then(Value::as_bool) == Some(true),
        format!("options mark not healthy/positive: {mark_view}"),
    )?;
    Ok(price)
}

pub fn account(client: &mut Client, symbol: &str, user: u64) -> TestResult<Value> {
    let response = client.get(
        "/options/v1/account",
        &[
            ("symbol", symbol.to_string()),
            ("user_id", user.to_string()),
        ],
    )?;
    Ok(Value::Object(
        require_json_object(&response, Some(200))?.clone(),
    ))
}

pub fn account_underlying(client: &mut Client, underlying: &str, user: u64) -> TestResult<Value> {
    let response = client.get(
        "/options/v1/account",
        &[
            ("underlying", underlying.to_string()),
            ("user_id", user.to_string()),
        ],
    )?;
    Ok(Value::Object(
        require_json_object(&response, Some(200))?.clone(),
    ))
}

pub fn account_numbers(body: &Value) -> TestResult<(Decimal, Decimal)> {
    let account = body
        .get("account")
        .ok_or_else(|| Failure::new(format!("options account missing account block: {body}")))?;
    Ok((
        value_decimal(account, "available")?,
        value_decimal(account, "held")?,
    ))
}

pub fn margin(client: &mut Client, symbol: &str, user: u64) -> TestResult<Value> {
    let response = client.get(
        "/options/v1/margin",
        &[
            ("symbol", symbol.to_string()),
            ("user_id", user.to_string()),
        ],
    )?;
    Ok(Value::Object(
        require_json_object(&response, Some(200))?.clone(),
    ))
}

pub fn positions(client: &mut Client, symbol: &str, user: u64) -> TestResult<Vec<Value>> {
    let response = client.get(
        "/options/v1/positions",
        &[
            ("symbol", symbol.to_string()),
            ("user_id", user.to_string()),
        ],
    )?;
    Ok(require_json_array(&response, Some(200))?.clone())
}

pub fn positions_underlying(
    client: &mut Client,
    underlying: &str,
    user: u64,
) -> TestResult<Vec<Value>> {
    let response = client.get(
        "/options/v1/positions",
        &[
            ("underlying", underlying.to_string()),
            ("user_id", user.to_string()),
        ],
    )?;
    Ok(require_json_array(&response, Some(200))?.clone())
}

pub fn positions_page(client: &mut Client, symbol: &str, user: u64) -> TestResult<Value> {
    let response = client.get(
        "/options/v1/positions",
        &[
            ("symbol", symbol.to_string()),
            ("user_id", user.to_string()),
        ],
    )?;
    Ok(Value::Array(
        require_json_array(&response, Some(200))?.clone(),
    ))
}

pub fn overview(client: &mut Client, symbol: &str, user: u64) -> TestResult<Value> {
    let response = client.get(
        "/options/v1/overview",
        &[
            ("symbol", symbol.to_string()),
            ("user_id", user.to_string()),
        ],
    )?;
    Ok(Value::Object(
        require_json_object(&response, Some(200))?.clone(),
    ))
}

pub fn state(client: &mut Client, symbol: &str, user: u64) -> TestResult<Value> {
    let response = client.get(
        "/options/v1/state",
        &[
            ("symbol", symbol.to_string()),
            ("user_id", user.to_string()),
        ],
    )?;
    Ok(Value::Object(
        require_json_object(&response, Some(200))?.clone(),
    ))
}

pub fn settlements_for(client: &mut Client, symbol: &str, user: u64) -> TestResult<Value> {
    let response = client.get(
        "/options/v1/settlement",
        &[
            ("symbol", symbol.to_string()),
            ("user_id", user.to_string()),
        ],
    )?;
    Ok(Value::Object(
        require_json_object(&response, Some(200))?.clone(),
    ))
}

pub fn orders(
    client: &mut Client,
    symbol: &str,
    user: u64,
    open: bool,
    limit: usize,
) -> TestResult<Vec<Value>> {
    let response = client.get(
        "/options/v1/orders",
        &[
            ("symbol", symbol.to_string()),
            ("user_id", user.to_string()),
            ("open", open.to_string()),
            ("limit", limit.to_string()),
        ],
    )?;
    Ok(require_json_array(&response, Some(200))?.clone())
}

pub fn order(client: &mut Client, symbol: &str, order_id: &str) -> TestResult<Value> {
    let response = client.get(
        &format!("/options/v1/orders/{order_id}"),
        &[("symbol", symbol.to_string())],
    )?;
    Ok(Value::Object(
        require_json_object(&response, Some(200))?.clone(),
    ))
}

#[allow(clippy::too_many_arguments)]
pub fn quote(
    client: &mut Client,
    symbol: &str,
    user: u64,
    side: &str,
    price: &str,
    volume: &str,
    reduce_only: bool,
    leverage: Option<u32>,
    margin_mode: Option<&str>,
) -> TestResult<Response> {
    let mut query: Vec<(&'static str, String)> = vec![
        ("symbol", symbol.to_string()),
        ("user_id", user.to_string()),
        ("side", side.to_string()),
        ("price", price.to_string()),
        ("volume", volume.to_string()),
        ("reduce_only", reduce_only.to_string()),
    ];
    if let Some(leverage) = leverage {
        query.push(("leverage", leverage.to_string()));
    }
    if let Some(mode) = margin_mode {
        query.push(("margin_mode", mode.to_string()));
    }
    client.get("/options/v1/margin/quote", &query)
}

#[derive(Debug, Clone, Default)]
pub struct TicketOptions<'a> {
    pub tif: Option<&'a str>,
    pub post_only: bool,
    pub reduce_only: bool,
    pub margin_mode: Option<&'a str>,
    pub leverage: Option<u32>,
    pub expected_risk_epoch: Option<u64>,
    pub max_initial_margin: Option<&'a str>,
    pub wait_ms: Option<u64>,
}

pub fn ticket(
    symbol: &str,
    user: u64,
    side: &str,
    price: &str,
    volume: &str,
    client_order_id: &str,
    extra: TicketOptions<'_>,
) -> Value {
    let mut object = Map::new();
    object.insert("symbol".to_string(), json!(symbol));
    object.insert("user_id".to_string(), json!(user));
    object.insert("side".to_string(), json!(side));
    object.insert("price".to_string(), json!(price));
    object.insert("volume".to_string(), json!(volume));
    object.insert("client_order_id".to_string(), json!(client_order_id));
    if let Some(tif) = extra.tif {
        object.insert("tif".to_string(), json!(tif));
    }
    if extra.post_only {
        object.insert("post_only".to_string(), json!(true));
    }
    if extra.reduce_only {
        object.insert("reduce_only".to_string(), json!(true));
    }
    if let Some(mode) = extra.margin_mode {
        object.insert("margin_mode".to_string(), json!(mode));
    }
    if let Some(leverage) = extra.leverage {
        object.insert("leverage".to_string(), json!(leverage));
    }
    if let Some(epoch) = extra.expected_risk_epoch {
        object.insert("expected_risk_epoch".to_string(), json!(epoch));
    }
    if let Some(margin) = extra.max_initial_margin {
        object.insert("max_initial_margin".to_string(), json!(margin));
    }
    if let Some(wait_ms) = extra.wait_ms {
        object.insert("wait_ms".to_string(), json!(wait_ms));
    }
    Value::Object(object)
}

pub fn place_bound(
    client: &mut Client,
    symbol: &str,
    payload: &Value,
    timeout: Duration,
    interval: Duration,
    label: &str,
) -> TestResult<(Value, Value)> {
    let response = client.post_json("/options/v1/orders", payload, true)?;
    require_status(&response, &[200, 202])?;
    let placement = response.body.clone();
    let order_id = placement
        .get("order_id")
        .or_else(|| placement.get("intent_id"))
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::new(format!("{label}: missing order_id in {placement}")))?;
    poll_until(label, timeout, interval, || {
        let row = order(client, symbol, order_id)?;
        let status = row.get("status").and_then(Value::as_str).unwrap_or("");
        if !matches!(status, "PENDING_NEW" | "ACCEPTED" | "") {
            Ok(Some((placement.clone(), row)))
        } else {
            Ok(None)
        }
    })
}

pub fn wait_order_status(
    client: &mut Client,
    symbol: &str,
    order_id: &str,
    wanted: &[&str],
    timeout: Duration,
    interval: Duration,
    label: &str,
) -> TestResult<Value> {
    poll_until(label, timeout, interval, || {
        let row = order(client, symbol, order_id)?;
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

pub fn wait_order_terminal(
    client: &mut Client,
    symbol: &str,
    order_id: &str,
    timeout: Duration,
    interval: Duration,
    label: &str,
) -> TestResult<Value> {
    poll_until(label, timeout, interval, || {
        let row = order(client, symbol, order_id)?;
        let status = row.get("status").and_then(Value::as_str).unwrap_or("");
        if matches!(status, "FILLED" | "CANCELED" | "REJECTED" | "EXPIRED") {
            Ok(Some(row))
        } else {
            Ok(None)
        }
    })
}

pub fn cancel_order(
    client: &mut Client,
    symbol: &str,
    order_id: &str,
    timeout: Duration,
    interval: Duration,
    label: &str,
) -> TestResult<Value> {
    let response = client.delete(
        &format!("/options/v1/orders/{order_id}"),
        &[
            ("symbol", symbol.to_string()),
            ("wait_ms", "2000".to_string()),
        ],
    )?;
    if response.status == 200 && response.is_json() {
        let row = Value::Object(require_json_object(&response, None)?.clone());
        if row.get("status").and_then(Value::as_str) == Some("CANCELED") {
            return Ok(row);
        }
    } else if response.status != 202 {
        require_status(&response, &[200, 202])?;
    }
    wait_order_status(
        client,
        symbol,
        order_id,
        &["CANCELED"],
        timeout,
        interval,
        label,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn amend_order(
    client: &mut Client,
    symbol: &str,
    order_id: &str,
    price: &str,
    volume: &str,
    timeout: Duration,
    interval: Duration,
    label: &str,
) -> TestResult<Value> {
    let response = client.post_json(
        &format!("/options/v1/orders/{order_id}/amend?symbol={symbol}&wait_ms=2000"),
        &json!({"price": price, "volume": volume}),
        true,
    )?;
    if response.status == 200 && response.is_json() {
        return Ok(Value::Object(
            require_json_object(&response, Some(200))?.clone(),
        ));
    }
    require_status(&response, &[200, 202])?;
    poll_until(label, timeout, interval, || {
        let row = order(client, symbol, order_id)?;
        let order_block = row.get("order").cloned().unwrap_or(Value::Null);
        let matches_terms = order_block.get("price").and_then(Value::as_str) == Some(price)
            && order_block.get("volume").and_then(Value::as_str) == Some(volume);
        let status = row.get("status").and_then(Value::as_str).unwrap_or("");
        if matches_terms && status != "PENDING_AMEND" {
            Ok(Some(row))
        } else {
            Ok(None)
        }
    })
}

pub fn best_bid_ask(client: &mut Client, symbol: &str) -> TestResult<(Decimal, Decimal)> {
    // The external options maker briefly withdraws one side while refreshing
    // quotes; poll the public depth for a bounded interval so fixture reads do
    // not race that gap.
    let started = std::time::Instant::now();
    loop {
        let response = client.get(
            "/eapi/v1/depth",
            &[("symbol", symbol.to_string()), ("limit", "10".to_string())],
        )?;
        let attempt = (|| -> TestResult<(Decimal, Decimal)> {
            let body = require_json_object(&response, Some(200))?;
            let bid = body
                .get("bids")
                .and_then(Value::as_array)
                .and_then(|rows| rows.first())
                .and_then(|row| row.get(0))
                .ok_or_else(|| Failure::new(format!("options depth missing bid: {body:?}")))?;
            let ask = body
                .get("asks")
                .and_then(Value::as_array)
                .and_then(|rows| rows.first())
                .and_then(|row| row.get(0))
                .ok_or_else(|| Failure::new(format!("options depth missing ask: {body:?}")))?;
            Ok((
                parse_decimal_value(bid, "options.bid")?,
                parse_decimal_value(ask, "options.ask")?,
            ))
        })();
        match attempt {
            Ok(pair) => return Ok(pair),
            Err(error) => {
                if started.elapsed() >= Duration::from_secs(10) {
                    return Err(error);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

pub fn interior_price(bid: Decimal, ask: Decimal, tick: Decimal) -> TestResult<Decimal> {
    if tick <= Decimal::ZERO || bid <= Decimal::ZERO || ask <= bid {
        return Err(Failure::new(format!(
            "invalid options spread bid={bid} ask={ask} tick={tick}"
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
            "no options interior tick: bid={bid} ask={ask} tick={tick}"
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
        "no second interior options tick around {current}"
    )))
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
        .ok_or_else(|| Failure::new("options deposit missing transfer_id"))?
        .to_string();
    let timeout = ctx.timing().transfer_timeout();
    let interval = ctx.timing().poll_interval();
    wait_transfer_complete(
        &mut ctx.client,
        user,
        &transfer_id,
        Some(symbol),
        timeout,
        interval,
    )?;
    Ok(transfer_id)
}

pub fn withdraw_all_collateral(
    ctx: &mut TestContext,
    user: u64,
    symbol: &str,
    timeout: Duration,
    interval: Duration,
) -> TestResult<Decimal> {
    let body = account(&mut ctx.client, symbol, user)?;
    let (available, _) = account_numbers(&body)?;
    if available <= Decimal::ZERO {
        return Ok(Decimal::ZERO);
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let client_transfer_id = ctx.client_id(&format!("opt-withdraw-{user}-{stamp}"));
    let response = transfer_request(
        &mut ctx.client,
        user,
        symbol,
        "withdraw",
        &available.to_string(),
        &client_transfer_id,
        true,
    )?;
    require_status(&response, &[202])?;
    let response_body = require_json_object(&response, Some(202))?.clone();
    let transfer_id = response_body["transfer_id"]
        .as_str()
        .ok_or_else(|| Failure::new("options withdrawal missing transfer_id"))?
        .to_string();
    let transfer_timeout = ctx.timing().transfer_timeout();
    wait_transfer_complete(
        &mut ctx.client,
        user,
        &transfer_id,
        Some(symbol),
        transfer_timeout,
        interval,
    )?;
    poll_until(
        &format!("options user {user} collateral withdrawn"),
        timeout,
        interval,
        || {
            let body = account(&mut ctx.client, symbol, user)?;
            let (available, held) = account_numbers(&body)?;
            if available.is_zero() && held.is_zero() {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        },
    )?;
    Ok(available)
}

pub fn cleanup_options(
    ctx: &mut TestContext,
    symbol: &str,
    user: u64,
    prefix: &str,
    timeout: Duration,
    interval: Duration,
) -> TestResult<()> {
    let open = orders(&mut ctx.client, symbol, user, true, 256)?;
    for row in open {
        let client_id = row
            .get("clientOrderId")
            .or_else(|| row.get("client_order_id"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if !client_id.contains(prefix) {
            continue;
        }
        let order_id = row
            .get("order")
            .and_then(|order| order.get("id"))
            .and_then(Value::as_str)
            .or_else(|| row.get("intent_id").and_then(Value::as_str))
            .ok_or_else(|| Failure::new(format!("options open order missing id: {row}")))?;
        let _ = cancel_order(
            &mut ctx.client,
            symbol,
            order_id,
            timeout,
            interval,
            &format!("cleanup {client_id}"),
        )?;
    }
    let remaining = orders(&mut ctx.client, symbol, user, true, 256)?
        .into_iter()
        .filter(|row| {
            row.get("clientOrderId")
                .or_else(|| row.get("client_order_id"))
                .and_then(Value::as_str)
                .is_some_and(|client_id| client_id.contains(prefix))
        })
        .count();
    ensure(
        remaining == 0,
        format!("options cleanup left {remaining} open orders with prefix {prefix:?}"),
    )?;
    let deadline = std::time::Instant::now() + timeout;
    let mut attempts = 0usize;
    loop {
        let rows = positions(&mut ctx.client, symbol, user)?;
        let Some(position) = rows
            .iter()
            .find_map(|row| row.get("position"))
            .filter(|position| {
                value_decimal(position, "size")
                    .map(|size| !size.is_zero())
                    .unwrap_or(false)
            })
        else {
            break;
        };
        if std::time::Instant::now() >= deadline {
            return Err(Failure::new(
                "options cleanup failed to flatten position before timeout",
            ));
        }
        let size = value_decimal(position, "size")?;
        let Ok((bid, ask)) = best_bid_ask(&mut ctx.client, symbol) else {
            std::thread::sleep(interval);
            continue;
        };
        let (side, price) = if size > Decimal::ZERO {
            ("Sell", bid)
        } else {
            ("Buy", ask)
        };
        let payload = ticket(
            symbol,
            user,
            side,
            &price.to_string(),
            &size.abs().to_string(),
            &ctx.client_id(&format!("opt-cleanup-flat-{attempts}")),
            TicketOptions {
                tif: Some("IOC"),
                reduce_only: true,
                wait_ms: Some(2_000),
                ..Default::default()
            },
        );
        attempts += 1;
        if let Ok(response) = ctx.client.post_json("/options/v1/orders", &payload, true)
            && matches!(response.status, 200 | 202)
            && let Some(order_id) = response
                .body
                .get("order_id")
                .and_then(Value::as_str)
                .map(str::to_string)
        {
            let _ = wait_order_terminal(
                &mut ctx.client,
                symbol,
                &order_id,
                Duration::from_secs(2),
                interval,
                "options cleanup flatten",
            );
        }
        std::thread::sleep(interval);
    }
    Ok(())
}

pub fn position_row(rows: &[Value], contract_id: u64) -> Option<Value> {
    rows.iter()
        .find(|row| {
            row.get("position")
                .and_then(|position| position.get("contract"))
                .and_then(Value::as_u64)
                == Some(contract_id)
        })
        .and_then(|row| row.get("position"))
        .cloned()
}

pub fn position_oracle(rows: &[Value], contract_id: u64) -> TestResult<OptionPositionOracle> {
    let Some(position) = position_row(rows, contract_id) else {
        return Ok(OptionPositionOracle::default());
    };
    Ok(OptionPositionOracle {
        size: value_decimal(&position, "size")?,
        entry_price: value_decimal(&position, "entry_price")?,
        margin: value_decimal(&position, "margin")?,
        realized_pnl: value_decimal(&position, "realized_pnl")?,
    })
}

pub fn account_oracle(
    client: &mut Client,
    symbol: &str,
    user: u64,
    contract_id: u64,
) -> TestResult<OptionAccountOracle> {
    let body = account(client, symbol, user)?;
    let (available, held) = account_numbers(&body)?;
    let rows = positions(client, symbol, user)?;
    Ok(OptionAccountOracle {
        available,
        held,
        position: position_oracle(&rows, contract_id)?,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn wait_account_oracle(
    client: &mut Client,
    symbol: &str,
    user: u64,
    contract_id: u64,
    expected: &OptionAccountOracle,
    timeout: Duration,
    interval: Duration,
    label: &str,
) -> TestResult<()> {
    poll_until(label, timeout, interval, || {
        let current = account_oracle(client, symbol, user, contract_id)?;
        if current == *expected {
            Ok(Some(()))
        } else {
            Ok(None)
        }
    })
    .map_err(|error| Failure::new(format!("{label}: expected {expected:?}; {error}")))
}

pub fn place_raw(client: &mut Client, payload: &Value) -> TestResult<Response> {
    client.post_json("/options/v1/orders", payload, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oracle::decimal_text;
    use rust_decimal::Decimal;

    #[test]
    fn ticket_builder_and_spread_helpers_shape() {
        let payload = ticket(
            "QQQ-270212-650-C",
            7,
            "Buy",
            "38.65",
            "1",
            "cid",
            TicketOptions {
                tif: Some("GTX"),
                post_only: true,
                reduce_only: false,
                margin_mode: Some("MARGIN"),
                leverage: Some(3),
                expected_risk_epoch: Some(11),
                max_initial_margin: Some("14000"),
                wait_ms: Some(2000),
            },
        );
        assert_eq!(payload["tif"], "GTX");
        assert_eq!(payload["post_only"], true);
        assert_eq!(payload["leverage"], 3);
        assert_eq!(payload["expected_risk_epoch"], 11);
        assert_eq!(payload["max_initial_margin"], "14000");
        let dec = |text: &str| Decimal::from_str_exact(text).unwrap();
        let tick = dec("0.01");
        let mid = interior_price(dec("38.54"), dec("38.78"), tick).unwrap();
        assert_eq!(decimal_text(mid), "38.66");
        assert_eq!(
            decimal_text(next_interior_tick(mid, dec("38.54"), dec("38.78"), tick).unwrap()),
            "38.67"
        );
        assert!(interior_price(dec("38.54"), dec("38.55"), tick).is_err());
    }

    #[test]
    fn account_number_parser_requires_nested_block() {
        let body = json!({"account": {"available": "10", "held": "2"}});
        assert_eq!(
            account_numbers(&body).unwrap(),
            (Decimal::from(10), Decimal::from(2))
        );
        assert!(account_numbers(&json!({})).is_err());
        assert!(account_numbers(&json!({"account": {"available": "10"}})).is_err());
    }
}
