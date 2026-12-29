// API-DLV-01: Delivery contract discovery, aliases, inverse metadata and mark reads.

use rust_decimal::Decimal;
use serde_json::Value;

use crate::assertions::{
    Failure, TestResult, ensure, expect_legacy_error, expect_shared_error, require_json_array,
    require_json_object,
};
use crate::delivery::{
    contract, contracts, mark, shared_account_body,
};
use crate::flows::value_decimal;
use crate::oracle::{parse_decimal_value, parse_decimal_str};
use crate::stack::TestContext;

pub const CASE_ID: &str = "API-DLV-01";
pub const CASE_NAME: &str = "Contract discovery and lifecycle metadata";
pub const SUITE: &str = "delivery";
pub const DESCRIPTION: &str =
    "Current/next-quarter BTC and ETH contract metadata, dated symbol and display-alias resolution, inverse multiplier/margin/fee terms, expiry/cutoff/settlement timestamps, mark health and no-funding fields/endpoints.";

fn expect_field(value: &Value, key: &str, expected: &str, label: &str) -> TestResult<()> {
    ensure(
        crate::flows::value_str(value, key)? == expected,
        format!("{label}.{key} mismatch: {value}"),
    )
}

fn check_mark_no_funding(mark: &Value, contract: u64, label: &str) -> TestResult<()> {
    ensure(
        mark.get("contract").and_then(Value::as_u64) == Some(contract),
        format!("{label}: mark contract mismatch: {mark}"),
    )?;
    let mark_price = value_decimal(mark, "mark")?;
    let index = value_decimal(mark, "index")?;
    ensure(
        mark_price > Decimal::ZERO && index > Decimal::ZERO,
        format!("{label}: mark/index must be positive: {mark}"),
    )?;
    ensure(
        value_decimal(mark, "fundingRate")?.is_zero()
            && value_decimal(mark, "basisEma")?.is_zero()
            && mark.get("nextFundingMs").and_then(Value::as_u64) == Some(0)
            && mark.get("fundingEpoch").and_then(Value::as_u64) == Some(0),
        format!("{label}: delivery mark must carry zero funding/basis fields: {mark}"),
    )?;
    ensure(
        mark.get("healthy").and_then(Value::as_bool) == Some(true)
            && mark.get("live").and_then(Value::as_bool) == Some(true),
        format!("{label}: delivery mark must be live and healthy: {mark}"),
    )?;
    let sources = mark
        .get("sources")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new(format!("{label}: mark missing sources: {mark}")))?;
    ensure(
        !sources.is_empty()
            && sources.iter().any(|source| {
                source
                    .as_str()
                    .is_some_and(|name| !name.eq_ignore_ascii_case("mock"))
            }),
        format!("{label}: delivery mark must expose a live source: {mark}"),
    )?;
    let timestamp = mark
        .get("timestampMs")
        .and_then(Value::as_u64)
        .ok_or_else(|| Failure::new(format!("{label}: mark missing timestampMs")))?;
    ensure(
        timestamp > 0
            && mark.get("timestamp_ms").and_then(Value::as_u64) == Some(timestamp)
            && mark.get("epoch").is_some(),
        format!("{label}: mark timestamp/epoch invalid: {mark}"),
    )?;
    Ok(())
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let profile = ctx.profile.symbols.delivery.clone();
    let rows = contracts(&mut ctx.client)?;
    ensure(
        rows.len() == 4,
        format!("expected four delivery contracts, got {}: {rows:?}", rows.len()),
    )?;

    let expected: [(&str, &str, u64, &str, &str, &str, u64); 4] = [
        (
            profile.expired_symbol.as_str(),
            profile.expired_target.as_str(),
            profile.expired_contract,
            "currentQuarter",
            "delisted",
            profile.expired_status.as_str(),
            1u64,
        ),
        (
            profile.symbol.as_str(),
            profile.target.as_str(),
            profile.contract,
            profile.contract_type.as_str(),
            "trading",
            "TRADING",
            2u64,
        ),
        (
            profile.secondary_expired_symbol.as_str(),
            "ethusd-261225",
            1,
            "currentQuarter",
            "delisted",
            profile.expired_status.as_str(),
            1u64,
        ),
        (
            profile.secondary_symbol.as_str(),
            "ethusd-270326",
            2,
            "nextQuarter",
            "trading",
            "TRADING",
            2u64,
        ),
    ];
    for (
        symbol,
        target,
        contract_id,
        contract_type,
        status,
        trading_status,
        ledger_contract,
    ) in expected
    {
        let row = contract(&rows, symbol)?;
        let is_btc = symbol.starts_with("BTC");
        let (base, quote, symbol_id) = if is_btc {
            ("BTC", "USD", if ledger_contract == 1 { 101 } else { 102 })
        } else {
            ("ETH", "USD", if ledger_contract == 1 { 103 } else { 104 })
        };
        ensure(
            row.get("id").and_then(Value::as_str) == Some(target)
                && row.get("targetId").and_then(Value::as_str) == Some(target)
                && row.get("contract").and_then(Value::as_u64) == Some(contract_id)
                && row.get("contractId").and_then(Value::as_u64) == Some(contract_id)
                && row.get("contractType").and_then(Value::as_str) == Some(contract_type)
                && row.get("baseAsset").and_then(Value::as_str) == Some(base)
                && row.get("quoteAsset").and_then(Value::as_str) == Some(quote)
                && row.get("symbolId").and_then(Value::as_u64) == Some(symbol_id)
                && row.get("status").and_then(Value::as_str) == Some(status)
                && row.get("tradingStatus").and_then(Value::as_str) == Some(trading_status)
                && row.get("insurancePool").and_then(Value::as_u64) == Some(1),
            format!("delivery contract identity/status mismatch for {symbol}: {row}"),
        )?;
        ensure(
            row.get("phase").and_then(Value::as_str) == Some("trading"),
            format!("delivery contract phase mismatch for {symbol}: {row}"),
        )?;
        for (key, value) in [
            ("multiplier", profile.multiplier.as_str()),
            ("priceTick", profile.price_tick.as_str()),
            ("qtyStep", profile.quantity_step.as_str()),
            ("minOrder", "1"),
            ("maxOrder", "1000000"),
            ("maxPosition", "1000000"),
            ("makerFee", profile.maker_fee_rate.as_str()),
            ("makerFeeRate", profile.maker_fee_rate.as_str()),
            ("takerFee", profile.taker_fee_rate.as_str()),
            ("takerFeeRate", profile.taker_fee_rate.as_str()),
            ("settlementFee", profile.settlement_fee_rate.as_str()),
            ("feeAssetPolicy", profile.fee_asset_policy.as_str()),
        ] {
            expect_field(row, key, value, symbol)?;
        }
        ensure(
            row.get("maxLeverage").and_then(Value::as_u64) == Some(profile.max_leverage as u64)
                && row.get("priceBandBps").and_then(Value::as_u64)
                    == Some(profile.price_band_bps)
                && row.get("maxMarkAgeMs").and_then(Value::as_u64) == Some(profile.mark_max_age_ms)
                && row.get("maxMarkDeviationBps").and_then(Value::as_u64) == Some(500)
                && row.get("settlementWindowMs").and_then(Value::as_u64) == Some(1_800_000)
                && row.get("minSettlementSamples").and_then(Value::as_u64) == Some(1800),
            format!("delivery risk/window metadata mismatch for {symbol}: {row}"),
        )?;
        let expiry = row
            .get("expiryTs")
            .and_then(Value::as_u64)
            .ok_or_else(|| Failure::new(format!("{symbol} missing expiryTs")))?;
        let cutoff = row
            .get("cutoffTime")
            .and_then(Value::as_u64)
            .ok_or_else(|| Failure::new(format!("{symbol} missing cutoffTime")))?;
        let settlement = row
            .get("settlementTs")
            .and_then(Value::as_u64)
            .ok_or_else(|| Failure::new(format!("{symbol} missing settlementTs")))?;
        let last_trade = row
            .get("lastTradeTs")
            .and_then(Value::as_u64)
            .ok_or_else(|| Failure::new(format!("{symbol} missing lastTradeTs")))?;
        ensure(
            cutoff < expiry && expiry == last_trade && expiry < settlement && settlement - expiry == 5000,
            format!(
                "{symbol}: timestamp ordering invalid cutoff={cutoff} expiry={expiry} last={last_trade} settlement={settlement}"
            ),
        )?;
        let alias = row
            .get("displayAlias")
            .and_then(Value::as_str)
            .ok_or_else(|| Failure::new(format!("{symbol} missing displayAlias")))?;
        ensure(
            !alias.is_empty()
                && (alias == "BTCUSD_QUARTER"
                    || alias == "BTCUSD_NEXT_QUARTER"
                    || alias == "ETHUSD_QUARTER"
                    || alias == "ETHUSD_NEXT_QUARTER"),
            format!("{symbol}: unexpected delivery alias {alias}"),
        )?;
    }
    ensure(
        contract(&rows, &profile.symbol)?
            .get("displayAlias")
            .and_then(Value::as_str)
            == Some("BTCUSD_NEXT_QUARTER")
            && contract(&rows, &profile.expired_symbol)?
                .get("displayAlias")
                .and_then(Value::as_str)
                == Some("BTCUSD_QUARTER"),
        "BTC quarterly display aliases mismatch",
    )?;

    // Alias/target resolution through the public mark route.
    let current_alias = mark(&mut ctx.client, "BTCUSD_QUARTER")?;
    check_mark_no_funding(&current_alias, profile.expired_contract, "BTCUSD_QUARTER")?;
    let next_alias = mark(&mut ctx.client, "BTCUSD_NEXT_QUARTER")?;
    check_mark_no_funding(&next_alias, profile.contract, "BTCUSD_NEXT_QUARTER")?;
    let live_by_symbol = mark(&mut ctx.client, &profile.symbol)?;
    check_mark_no_funding(&live_by_symbol, profile.contract, &profile.symbol)?;
    let live_by_target = mark(&mut ctx.client, &profile.target)?;
    ensure(
        value_decimal(&live_by_target, "mark")? == value_decimal(&live_by_symbol, "mark")?
            || live_by_target.get("contract") == live_by_symbol.get("contract"),
        "delivery mark target-id alias mismatch",
    )?;
    let eth_alias = mark(&mut ctx.client, "ETHUSD_NEXT_QUARTER")?;
    check_mark_no_funding(&eth_alias, 2, "ETHUSD_NEXT_QUARTER")?;
    ensure(
        eth_alias.get("sources").and_then(Value::as_array).is_some(),
        "ETH delivery mark missing sources",
    )?;

    let unknown_mark = ctx.client.get("/delivery/v1/mark/NOPE", &[])?;
    expect_legacy_error(&unknown_mark, 400, -1121, "invalid_symbol", None)?;

    // Delivery has no funding: shared account exposes null funding, mark fields
    // are zero, and the perp funding/premium endpoints reject the symbol.
    let shared = shared_account_body(&mut ctx.client, &profile.target, 1000)?;
    ensure(
        shared
            .get("risk")
            .and_then(|risk| risk.get("funding"))
            .is_some_and(Value::is_null),
        format!("delivery account risk.funding must be null: {shared}"),
    )?;
    let shared_instrument = shared
        .get("instrument")
        .and_then(Value::as_u64)
        .ok_or_else(|| Failure::new("delivery shared account missing instrument"))?;
    ensure(
        shared_instrument == profile.contract,
        format!("delivery shared signal instrument mismatch: {shared_instrument}"),
    )?;
    let funding_response = ctx
        .client
        .get("/fapi/v1/fundingRate", &[("symbol", profile.symbol.clone())])?;
    expect_shared_error(&funding_response, 400, -1121, "invalid_symbol", None)?;
    let premium_response = ctx
        .client
        .get("/fapi/v1/premiumIndex", &[("symbol", profile.symbol.clone())])?;
    expect_shared_error(&premium_response, 400, -1121, "invalid_symbol", None)?;
    let unknown_funding = ctx.client.get("/delivery/v1/funding", &[])?;
    ensure(
        unknown_funding.status == 404,
        format!(
            "delivery funding route should not exist: {}",
            unknown_funding.summary()
        ),
    )?;

    // Contract fields use exact decimal strings (no JSON numbers).
    let price_tick = parse_decimal_value(
        contract(&rows, &profile.symbol)?
            .get("priceTick")
            .ok_or_else(|| Failure::new("missing priceTick"))?,
        "priceTick",
    )?;
    ensure(
        price_tick == parse_decimal_str(&profile.price_tick, "profile tick")?,
        "delivery priceTick parse mismatch",
    )?;
    let _ = require_json_array;
    let _ = require_json_object;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn no_funding_validator_rejects_nonzero_funding_fields() {
        let valid = json!({
            "contract": 2,
            "mark": "48000",
            "index": "48000",
            "fundingRate": "0",
            "basisEma": "0",
            "nextFundingMs": 0,
            "fundingEpoch": 0,
            "healthy": true,
            "live": true,
            "sources": ["binance"],
            "timestampMs": 1,
            "timestamp_ms": 1,
            "epoch": 1
        });
        assert!(check_mark_no_funding(&valid, 2, "t").is_ok());
        let mut bad = valid.clone();
        bad["fundingRate"] = json!("0.001");
        assert!(check_mark_no_funding(&bad, 2, "t").is_err());
        let mut bad_source = valid.clone();
        bad_source["sources"] = json!(["mock"]);
        assert!(check_mark_no_funding(&bad_source, 2, "t").is_err());
        assert!(expect_field(&valid, "mark", "48000", "t").is_ok());
        assert!(expect_field(&valid, "mark", "1", "t").is_err());
    }
}
