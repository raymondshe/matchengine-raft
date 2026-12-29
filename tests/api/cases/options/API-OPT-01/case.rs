// API-OPT-01: Options contract, chain, mark and margin quote metadata.

use rust_decimal::Decimal;
use serde_json::Value;

use crate::assertions::{
    Failure, TestResult, ensure, expect_legacy_error, poll_until, require_json_object,
    require_status,
};
use crate::flows::value_decimal;
use crate::options::{
    account, account_numbers, chain, cleanup_options, contract, contracts, deposit_collateral,
    mark, mark_price, place_bound, quote, ticket, withdraw_all_collateral, TicketOptions,
};
use crate::oracle::{
    decimal_text, fixed_raw_div, fixed_raw_mul, floor_multiple, parse_decimal_str,
};
use crate::stack::TestContext;

pub const CASE_ID: &str = "API-OPT-01";
pub const CASE_NAME: &str = "Contract, chain and quote metadata";
pub const SUITE: &str = "options";
pub const DESCRIPTION: &str =
    "Canonical options contract/chain metadata, mark/IV/Greeks/stress terms, chain ETag/paging, margin quote formulas, quote-to-placement hold parity for a resting buy, cancellation release, and contract-status quote gate.";

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let profile = ctx.profile.symbols.options.clone();
    let user = ctx.user("options")?;
    let symbol = profile.symbol.as_str();
    let tick = parse_decimal_str(&profile.price_tick, "options tick")?;
    let prefix = "-opt01-";

    cleanup_options(
        ctx,
        symbol,
        user,
        prefix,
        order_timeout,
        poll_interval,
    )?;
    let _ = withdraw_all_collateral(ctx, user, symbol, order_timeout, poll_interval)?;

    // ------------------------------------------------------------ contract metadata
    let contract_view = contract(&mut ctx.client, symbol)?;
    ensure(
        contract_view.get("symbol").and_then(Value::as_str) == Some(symbol)
            && contract_view.get("targetId").and_then(Value::as_str)
                == Some(profile.target_id.as_str())
            && contract_view.get("contractId").and_then(Value::as_u64)
                == Some(profile.contract_id)
            && contract_view.get("underlying").and_then(Value::as_str)
                == Some(profile.underlying.as_str())
            && contract_view.get("underlyingCode").and_then(Value::as_str)
                == Some(profile.underlying_code.as_str())
            && contract_view.get("side").and_then(Value::as_str) == Some("CALL")
            && contract_view.get("right").and_then(Value::as_str) == Some("call")
            && contract_view.get("status").and_then(Value::as_str) == Some("trading")
            && contract_view.get("tradingStatus").and_then(Value::as_str) == Some("TRADING")
            && contract_view.get("autoExercise").and_then(Value::as_bool) == Some(true),
        format!("options contract identity mismatch: {contract_view}"),
    )?;
    for (key, wanted) in [
        ("strike", profile.strike.as_str()),
        ("strikePrice", profile.strike.as_str()),
        ("multiplier", profile.multiplier.as_str()),
        ("priceTick", profile.price_tick.as_str()),
        ("qtyStep", profile.quantity_step.as_str()),
        ("quantityStep", profile.quantity_step.as_str()),
        ("stepSize", profile.quantity_step.as_str()),
        ("makerFeeRate", profile.maker_fee_rate.as_str()),
        ("takerFeeRate", profile.taker_fee_rate.as_str()),
        ("quoteAsset", profile.quote_asset.as_str()),
        ("settlementAsset", profile.settlement_asset.as_str()),
    ] {
        ensure(
            contract_view.get(key).and_then(Value::as_str) == Some(wanted),
            format!("options contract {key} mismatch: {contract_view}"),
        )?;
    }
    ensure(
        contract_view.get("maxLeverage").and_then(Value::as_u64)
            == Some(profile.max_leverage as u64)
            && contract_view.get("expiryTs").and_then(Value::as_u64)
                == Some(profile.expiry_ts)
            && contract_view.get("expiryDate").and_then(Value::as_u64)
                == Some(profile.expiry_ts)
            && contract_view.get("lastTradeTs").and_then(Value::as_u64)
                == Some(profile.expiry_ts)
            && contract_view.get("cutoffTime").and_then(Value::as_u64)
                == Some(profile.cutoff_ts)
            && contract_view.get("settlementTs").and_then(Value::as_u64)
                == Some(profile.settlement_ts)
            && contract_view.get("priceDecimals").and_then(Value::as_u64)
                == Some(profile.price_decimals as u64)
            && contract_view
                .get("quantityDecimals")
                .and_then(Value::as_u64)
                == Some(profile.quantity_decimals as u64)
            && contract_view.get("quoteDecimals").and_then(Value::as_u64)
                == Some(profile.quote_decimals as u64)
            && contract_view.get("marketDataSymbol").and_then(Value::as_str)
                == Some(symbol.to_ascii_lowercase().as_str()),
        format!("options contract terms/precision mismatch: {contract_view}"),
    )?;

    let catalog = contracts(&mut ctx.client, Some(&profile.underlying_code))?;
    let symbols: Vec<&str> = catalog
        .iter()
        .filter_map(|row| row.get("symbol").and_then(Value::as_str))
        .collect();
    for needed in [
        symbol,
        profile.put_symbol.as_str(),
        profile.other_strike_symbol.as_str(),
    ] {
        ensure(
            symbols.contains(&needed),
            format!("options catalog missing {needed}: {symbols:?}"),
        )?;
    }
    ensure(
        catalog.iter().any(|row| {
            row.get("status").and_then(Value::as_str) == Some("settled")
                && row
                    .get("symbol")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.starts_with("QQQ-"))
        }),
        "options catalog should retain historical settled contracts",
    )?;

    // ------------------------------------------------------------ chain and mark
    let chain_response = ctx.client.get(
        "/options/v1/chain",
        &[
            ("symbol", symbol.to_string()),
            ("limit", "100".to_string()),
        ],
    )?;
    require_status(&chain_response, &[200])?;
    let etag = chain_response
        .header("etag")
        .ok_or_else(|| Failure::new("options chain missing ETag header"))?
        .to_string();
    let chain_body = require_json_object(&chain_response, Some(200))?.clone();
    ensure(
        chain_body.get("total").and_then(Value::as_u64) == Some(14)
            && chain_body.get("underlying").and_then(Value::as_str)
                == Some(profile.underlying.as_str())
            && chain_body.get("revision").and_then(Value::as_u64) == Some(profile.chain_revision),
        format!("options chain envelope mismatch: {chain_body:?}"),
    )?;
    let rows = chain_body
        .get("contracts")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new("options chain missing contracts array"))?;
    ensure(rows.len() == 14, "options chain expected 14 contracts")?;
    let row = rows
        .iter()
        .find(|row| row.get("symbol").and_then(Value::as_str) == Some(symbol))
        .ok_or_else(|| Failure::new("options chain missing profile contract"))?;
    ensure(
        row.get("contractId").and_then(Value::as_u64) == Some(profile.contract_id)
            && row.get("strike").and_then(Value::as_str) == Some(profile.strike.as_str())
            && row.get("right").and_then(Value::as_str) == Some("Call")
            && row.get("tradingStatus").and_then(Value::as_str) == Some("TRADING")
            && row.get("status").and_then(Value::as_str) == Some("trading")
            && value_decimal(row, "bid")? > Decimal::ZERO
            && value_decimal(row, "ask")? >= value_decimal(row, "bid")?
            && value_decimal(row, "mark")? > Decimal::ZERO
            && value_decimal(row, "iv")? > Decimal::ZERO
            && value_decimal(row, "stressImPerContract")? > Decimal::ZERO
            && value_decimal(row, "stressMmPerContract")? > Decimal::ZERO,
        format!("options chain row mismatch: {row}"),
    )?;
    let greeks = row
        .get("greeks")
        .ok_or_else(|| Failure::new(format!("options chain row missing greeks: {row}")))?;
    for key in ["delta", "gamma", "vega", "theta", "rho"] {
        ensure(
            value_decimal(greeks, key).is_ok(),
            format!("options chain greeks missing {key}: {greeks}"),
        )?;
    }
    let not_modified = ctx.client.get_headers(
        "/options/v1/chain",
        &[
            ("symbol", symbol.to_string()),
            ("limit", "100".to_string()),
        ],
        &[("If-None-Match", etag.clone())],
    )?;
    ensure(
        not_modified.status == 304,
        format!("options chain If-None-Match should be 304: {}", not_modified.summary()),
    )?;
    let page = chain(&mut ctx.client, symbol, 5)?;
    ensure(
        page.get("total").and_then(Value::as_u64) == Some(14)
            && require_json_array_from(&page, "contracts")?.len() == 5,
        format!("options chain limit page mismatch: {page}"),
    )?;

    let mark_view = mark(&mut ctx.client, symbol)?;
    let mark_value = mark_price(&mark_view)?;
    ensure(
        mark_view.get("contractId").and_then(Value::as_u64) == Some(profile.contract_id)
            && mark_view.get("symbol").and_then(Value::as_str) == Some(symbol)
            && mark_view.get("tradingStatus").and_then(Value::as_str) == Some("TRADING")
            && value_decimal(&mark_view, "markIV")? > Decimal::ZERO
            && value_decimal(&mark_view, "underlyingPrice")? > Decimal::ZERO
            && value_decimal(&mark_view, "stressInitialMargin")? > Decimal::ZERO
            && value_decimal(&mark_view, "stressMaintenanceMargin")? > Decimal::ZERO
            && value_decimal(&mark_view, "highPriceLimit")? > mark_value
            && value_decimal(&mark_view, "lowPriceLimit")? < mark_value
            && value_decimal(&mark_view, "lowPriceLimit")? > Decimal::ZERO
            && mark_view.get("underlyingTsMs").and_then(Value::as_u64).is_some(),
        format!("options mark view mismatch: {mark_view}"),
    )?;
    for key in ["delta", "gamma", "theta", "vega", "rho"] {
        ensure(
            value_decimal(&mark_view, key).is_ok(),
            format!("options mark missing {key}: {mark_view}"),
        )?;
    }

    // ------------------------------------------------------------ quote vs placement parity
    deposit_collateral(ctx, user, symbol, "5000", "opt01-deposit")?;
    let baseline = account(&mut ctx.client, symbol, user)?;
    let (available_before, held_before) = account_numbers(&baseline)?;
    ensure(
        available_before == Decimal::from(5000) && held_before.is_zero(),
        format!("options quote baseline mismatch: {baseline}"),
    )?;
    let price = floor_multiple(
        mark_value * Decimal::from_str_exact("0.99").unwrap(),
        tick,
    )?;
    let price_text = decimal_text(price);
    let quote_response = quote(
        &mut ctx.client,
        symbol,
        user,
        "BUY",
        &price_text,
        "1",
        false,
        None,
        None,
    )?;
    let quote_body = Value::Object(require_json_object(&quote_response, Some(200))?.clone());
    let multiplier = parse_decimal_str(&profile.multiplier, "multiplier")?;
    let taker_rate = parse_decimal_str(&profile.taker_fee_rate, "taker rate")?;
    let premium = fixed_raw_mul(fixed_raw_mul(price, multiplier)?, Decimal::ONE)?;
    let fee = fixed_raw_mul(premium, taker_rate)?;
    let required_hold = premium + fee;
    ensure(
        quote_body.get("user").and_then(Value::as_u64) == Some(user)
            && quote_body.get("contract").and_then(Value::as_u64) == Some(profile.contract_id)
            && quote_body.get("side").and_then(Value::as_str) == Some("Buy")
            && value_decimal(&quote_body, "premium")? == premium
            && value_decimal(&quote_body, "fee")? == fee
            && value_decimal(&quote_body, "required_hold")? == required_hold
            && value_decimal(&quote_body, "effective_leverage")?
                == fixed_raw_div(premium, required_hold)?
            && value_decimal(&quote_body, "available")? == available_before
            && quote_body.get("risk_epoch").and_then(Value::as_u64).is_some(),
        format!("options BUY quote formula mismatch: {quote_body}; price={price}"),
    )?;
    let order_cid = ctx.client_id("opt01-parity");
    let payload = ticket(
        symbol,
        user,
        "Buy",
        &price_text,
        "1",
        &order_cid,
        TicketOptions {
            tif: Some("GTC"),
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (placement, order_row) = place_bound(
        &mut ctx.client,
        symbol,
        &payload,
        order_timeout,
        poll_interval,
        "opt01 quote parity order",
    )?;
    let order_id = order_row["order"]["id"]
        .as_str()
        .ok_or_else(|| Failure::new("opt01 order missing id"))?
        .to_string();
    ensure(
        placement.get("held").and_then(Value::as_str) == Some(decimal_text(required_hold).as_str())
            && order_row.get("status").and_then(Value::as_str) == Some("NEW")
            && value_decimal(&order_row["order"], "hold_amount")? == required_hold
            && value_decimal(&order_row["order"], "price")? == price
            && value_decimal(&order_row["order"], "volume")? == Decimal::ONE,
        format!("options placement hold mismatch: placement={placement} row={order_row}"),
    )?;
    poll_until(
        "opt01 account hold after placement",
        order_timeout,
        poll_interval,
        || {
            let body = account(&mut ctx.client, symbol, user)?;
            let (available, held) = account_numbers(&body)?;
            if available == available_before - required_hold && held == required_hold {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        },
    )?;
    let cancelled = crate::options::cancel_order(
        &mut ctx.client,
        symbol,
        &order_id,
        order_timeout,
        poll_interval,
        "opt01 cancel parity order",
    )?;
    ensure(
        cancelled.get("status").and_then(Value::as_str) == Some("CANCELED"),
        format!("opt01 cancel mismatch: {cancelled}"),
    )?;
    poll_until(
        "opt01 account release",
        order_timeout,
        poll_interval,
        || {
            let body = account(&mut ctx.client, symbol, user)?;
            let (available, held) = account_numbers(&body)?;
            if available == available_before && held == held_before {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        },
    )?;

    // Retired historical contracts remain visible in metadata, but the BFF
    // target catalog no longer addresses them by symbol: the pinned behavior
    // is 404 unknown_target rather than options_contract_not_trading.
    let settled_symbol = catalog
        .iter()
        .find(|row| row.get("status").and_then(Value::as_str) == Some("settled"))
        .and_then(|row| row.get("symbol").and_then(Value::as_str))
        .ok_or_else(|| Failure::new("catalog missing settled options contract"))?
        .to_string();
    ensure(
        ctx.manifest
            .known_gaps
            .iter()
            .any(|gap| gap.id == "options-retired-contract-quote-unknown-target"),
        "manifest missing retired-contract quote gap",
    )?;
    let settled_quote = quote(
        &mut ctx.client,
        &settled_symbol,
        user,
        "BUY",
        "1.00",
        "1",
        false,
        None,
        None,
    )?;
    expect_legacy_error(
        &settled_quote,
        404,
        -1121,
        "unknown_target",
        None,
    )?;

    let _ = withdraw_all_collateral(ctx, user, symbol, order_timeout, poll_interval)?;
    Ok(())
}

fn require_json_array_from<'a>(body: &'a Value, key: &str) -> TestResult<&'a Vec<Value>> {
    body.get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new(format!("missing array {key} in {body}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chain_array_helper_validates_shape() {
        let body = json!({"contracts": [{"symbol": "QQQ-270212-650-C"}]});
        assert_eq!(require_json_array_from(&body, "contracts").unwrap().len(), 1);
        assert!(require_json_array_from(&body, "missing").is_err());
        assert_eq!(
            fixed_raw_mul(Decimal::from(3865), Decimal::from_str_exact("0.0003").unwrap()).unwrap(),
            Decimal::from_str_exact("1.1595").unwrap()
        );
    }
}
