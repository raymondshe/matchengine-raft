// API-CON-01: contract inventory and discovery agreement.

use std::collections::BTreeMap;

use rust_decimal::Decimal;
use serde_json::Value;

use crate::assertions::{
    ensure, expect_no_internal_leaks, require_json_array, require_json_object, ErrorExpectation,
    TestResult,
};
use crate::flows::{
    expect_decimal_field, value_bool, value_decimal, value_i64, value_str, value_u64,
};
use crate::routes::{check_repo_contract, coverage_summary};
use crate::stack::TestContext;

pub const CASE_ID: &str = "API-CON-01";
pub const CASE_NAME: &str = "Contract inventory and discovery agreement";
pub const SUITE: &str = "foundation";
pub const DESCRIPTION: &str =
    "Route manifest parity, product discovery metadata, precision, precision aliases and no internal topology leaks.";

fn symbol_map<'a>(rows: &'a [Value], label: &str) -> TestResult<BTreeMap<&'a str, &'a Value>> {
    let mut result = BTreeMap::new();
    for row in rows {
        let symbol = row
            .get("symbol")
            .and_then(Value::as_str)
            .ok_or_else(|| crate::assertions::Failure::new(format!("{label}: malformed symbol row {row}")))?;
        result.insert(symbol, row);
    }
    Ok(result)
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let (errors, manifest) = check_repo_contract(&ctx.settings.repo_root)?;
    ensure(
        errors.is_empty(),
        format!("route manifest is not in sync with source:\n{}", errors.join("\n")),
    )?;
    let summary = coverage_summary(&manifest);
    ensure(
        summary.total == manifest.source.expected_public_route_count,
        format!(
            "manifest route count {} != {}",
            summary.total, manifest.source.expected_public_route_count
        ),
    )?;
    ensure(summary.unowned == 0, format!("manifest has {} unowned routes", summary.unowned))?;

    let profile = &ctx.profile;
    let client = &mut ctx.client;
    let patterns = &profile.internal_leak_patterns;

    // ------------------------------------------------------------ native catalog
    let backends_response = client.get("/api/v1/backends", &[])?;
    let backends_map = require_json_object(&backends_response, Some(200))?;
    let backends = Value::Object(backends_map.clone());
    expect_no_internal_leaks(&backends, patterns)?;
    for key in ["delivery", "options", "perpetual", "spot", "targets"] {
        ensure(
            backends.get(key).is_some(),
            format!("/api/v1/backends missing key {key:?}"),
        )?;
    }
    let targets = symbol_map(
        backends
            .get("targets")
            .and_then(Value::as_array)
            .ok_or_else(|| crate::assertions::Failure::new("backends.targets must be a list"))?,
        "backends.targets",
    )?;

    struct Expect<'a> {
        symbol: &'a str,
        product: &'a str,
        target_id: &'a str,
        price_tick: &'a str,
        step: &'a str,
        price_decimals: u8,
        quantity_decimals: u8,
        status: &'a str,
    }
    let expect_target = |expect: Expect<'_>, check_phase: Option<&str>| -> TestResult<()> {
        let row = *targets
            .get(expect.symbol)
            .ok_or_else(|| crate::assertions::Failure::new(format!("/api/v1/backends missing target {}", expect.symbol)))?;
        ensure(
            value_str(row, "product")? == expect.product,
            format!("{}: product mismatch", expect.symbol),
        )?;
        ensure(
            value_str(row, "targetId")? == expect.target_id,
            format!("{}: targetId mismatch", expect.symbol),
        )?;
        expect_decimal_field(row, "priceTick", expect.price_tick, &format!("{}.priceTick", expect.symbol))?;
        expect_decimal_field(row, "stepSize", expect.step, &format!("{}.stepSize", expect.symbol))?;
        ensure(
            value_u64(row, "priceDecimals")? == expect.price_decimals as u64,
            format!("{}: priceDecimals mismatch", expect.symbol),
        )?;
        ensure(
            value_u64(row, "quantityDecimals")? == expect.quantity_decimals as u64,
            format!("{}: quantityDecimals mismatch", expect.symbol),
        )?;
        ensure(
            value_str(row, "tradingStatus")? == expect.status,
            format!("{}: unexpected tradingStatus", expect.symbol),
        )?;
        if let Some(phase) = check_phase {
            ensure(
                value_str(row, "phase")? == phase,
                format!("{}: phase expected {phase}", expect.symbol),
            )?;
        }
        Ok(())
    };
    expect_target(
        Expect {
            symbol: &profile.symbols.spot.symbol,
            product: "spot",
            target_id: &profile.symbols.spot.target_id,
            price_tick: &profile.symbols.spot.price_tick,
            step: &profile.symbols.spot.quantity_step,
            price_decimals: profile.symbols.spot.price_decimals,
            quantity_decimals: profile.symbols.spot.quantity_decimals,
            status: "TRADING",
        },
        Some("trading"),
    )?;
    expect_target(
        Expect {
            symbol: &profile.symbols.spot.closed_symbol.symbol,
            product: "spot",
            target_id: &profile.symbols.spot.closed_symbol.target_id,
            price_tick: &profile.symbols.spot.closed_symbol.price_tick,
            step: &profile.symbols.spot.closed_symbol.quantity_step,
            price_decimals: profile.symbols.spot.closed_symbol.price_decimals,
            quantity_decimals: profile.symbols.spot.closed_symbol.quantity_decimals,
            status: &profile.symbols.spot.closed_symbol.trading_status,
        },
        Some("closed"),
    )?;
    expect_target(
        Expect {
            symbol: &profile.symbols.perp.symbol,
            product: "perpetual",
            target_id: &profile.symbols.perp.target_id,
            price_tick: &profile.symbols.perp.price_tick,
            step: &profile.symbols.perp.quantity_step,
            price_decimals: profile.symbols.perp.price_decimals,
            quantity_decimals: profile.symbols.perp.quantity_decimals,
            status: "TRADING",
        },
        Some("trading"),
    )?;
    expect_target(
        Expect {
            symbol: &profile.symbols.delivery.symbol,
            product: "delivery",
            target_id: &profile.symbols.delivery.target_id,
            price_tick: &profile.symbols.delivery.price_tick,
            step: &profile.symbols.delivery.quantity_step,
            price_decimals: profile.symbols.delivery.price_decimals,
            quantity_decimals: profile.symbols.delivery.quantity_decimals,
            status: "TRADING",
        },
        Some("trading"),
    )?;
    expect_target(
        Expect {
            symbol: &profile.symbols.options.symbol,
            product: "options",
            target_id: &profile.symbols.options.target_id,
            price_tick: &profile.symbols.options.price_tick,
            step: &profile.symbols.options.quantity_step,
            price_decimals: profile.symbols.options.price_decimals,
            quantity_decimals: profile.symbols.options.quantity_decimals,
            status: "TRADING",
        },
        Some("trading"),
    )?;

    // ------------------------------------------------------------ spot exchangeInfo
    let spot_exchange_response = client.get("/api/v3/exchangeInfo", &[])?;
    let spot_exchange_map = require_json_object(&spot_exchange_response, Some(200))?;
    let spot_exchange = Value::Object(spot_exchange_map.clone());
    expect_no_internal_leaks(&spot_exchange, patterns)?;
    ensure(value_str(&spot_exchange, "timezone")? == "UTC", "spot exchangeInfo timezone must be UTC")?;
    ensure(value_i64(&spot_exchange, "serverTime")? > 0, "spot serverTime missing")?;
    let spot_symbols = symbol_map(
        spot_exchange["symbols"]
            .as_array()
            .ok_or_else(|| crate::assertions::Failure::new("spot symbols missing"))?,
        "exchangeInfo.symbols",
    )?;
    let gbp = *spot_symbols
        .get(profile.symbols.spot.symbol.as_str())
        .ok_or_else(|| crate::assertions::Failure::new("spot exchangeInfo missing GBPUSD"))?;
    ensure(value_str(gbp, "status")? == "TRADING" && value_str(gbp, "tradingStatus")? == "TRADING", "GBPUSD status mismatch")?;
    ensure(
        value_str(gbp, "baseAsset")? == profile.symbols.spot.base_asset
            && value_str(gbp, "quoteAsset")? == profile.symbols.spot.quote_asset,
        "GBPUSD assets mismatch",
    )?;
    ensure(
        value_str(gbp, "baseAssetClass")? == profile.symbols.spot.base_class
            && value_str(gbp, "quoteAssetClass")? == profile.symbols.spot.quote_class,
        "GBPUSD asset classes mismatch",
    )?;
    ensure(
        value_str(gbp, "feeAssetPolicy")? == profile.symbols.spot.fee_asset_policy,
        "GBPUSD feeAssetPolicy mismatch",
    )?;
    let gbp_order_types: Vec<&str> = gbp["orderTypes"]
        .as_array()
        .ok_or_else(|| crate::assertions::Failure::new("GBPUSD orderTypes missing"))?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let mut sorted_gbp = gbp_order_types.clone();
    sorted_gbp.sort_unstable();
    let mut allow_spot: Vec<&str> = manifest
        .order_type_allowlist
        .spot_compat
        .advertised
        .iter()
        .map(String::as_str)
        .collect();
    allow_spot.sort_unstable();
    ensure(sorted_gbp == allow_spot, format!("spot orderTypes mismatch: {gbp_order_types:?}"))?;
    ensure(sorted_gbp == {
        let mut from_profile: Vec<&str> = profile.symbols.spot.order_types.iter().map(String::as_str).collect();
        from_profile.sort_unstable();
        from_profile
    }, "spot orderTypes vs profile mismatch")?;
    ensure(value_bool(gbp, "icebergAllowed")?, "GBPUSD icebergAllowed must be true")?;
    ensure(value_bool(gbp, "quoteOrderQtyMarketAllowed")?, "GBPUSD quoteOrderQtyMarketAllowed must be true")?;
    ensure(!value_bool(gbp, "cancelReplaceAllowed")?, "GBPUSD cancelReplaceAllowed expected false")?;
    let gbp_filters = gbp["filters"]
        .as_array()
        .ok_or_else(|| crate::assertions::Failure::new("GBPUSD filters missing"))?;
    let price_filter = gbp_filters
        .iter()
        .find(|row| row.get("filterType").and_then(Value::as_str) == Some("PRICE_FILTER"))
        .ok_or_else(|| crate::assertions::Failure::new("GBPUSD PRICE_FILTER missing"))?;
    let lot_filter = gbp_filters
        .iter()
        .find(|row| row.get("filterType").and_then(Value::as_str) == Some("LOT_SIZE"))
        .ok_or_else(|| crate::assertions::Failure::new("GBPUSD LOT_SIZE missing"))?;
    expect_decimal_field(price_filter, "tickSize", &profile.symbols.spot.price_tick, "spot tickSize")?;
    expect_decimal_field(lot_filter, "stepSize", &profile.symbols.spot.quantity_step, "spot stepSize")?;
    ensure(
        value_str(gbp, "targetId")? == profile.symbols.spot.target_id
            && value_str(gbp, "marketDataSymbol")? == profile.symbols.spot.target_id,
        "GBPUSD targetId/marketDataSymbol mismatch",
    )?;
    let spy = *spot_symbols
        .get(profile.symbols.spot.closed_symbol.symbol.as_str())
        .ok_or_else(|| crate::assertions::Failure::new("spot exchangeInfo missing SPYIUSD"))?;
    ensure(
        value_str(spy, "status")? == profile.symbols.spot.closed_symbol.exchange_status
            && value_str(spy, "tradingStatus")? == profile.symbols.spot.closed_symbol.trading_status,
        "SPYIUSD closed status mismatch",
    )?;
    let hours = spy
        .get("marketHours")
        .and_then(Value::as_object)
        .ok_or_else(|| crate::assertions::Failure::new("SPYIUSD marketHours missing"))?;
    ensure(hours.get("status").and_then(Value::as_str) == Some("closed"), "SPYIUSD marketHours closed status missing")?;
    ensure(
        hours.get("nextOpenTs").and_then(Value::as_i64).is_some()
            && hours.get("nextCloseTs").and_then(Value::as_i64).is_some(),
        "SPYIUSD marketHours next timestamps missing",
    )?;
    ensure(
        hours.get("sessionPhase").and_then(Value::as_str).is_some_and(|value| !value.is_empty()),
        "SPYIUSD sessionPhase missing",
    )?;

    // ------------------------------------------------------------ perp exchangeInfo
    let perp_exchange_response = client.get("/fapi/v1/exchangeInfo", &[])?;
    let perp_exchange_map = require_json_object(&perp_exchange_response, Some(200))?;
    let perp_exchange = Value::Object(perp_exchange_map.clone());
    expect_no_internal_leaks(&perp_exchange, patterns)?;
    ensure(value_str(&perp_exchange, "timezone")? == "UTC", "perp exchangeInfo timezone must be UTC")?;
    let perp_symbols = symbol_map(
        perp_exchange["symbols"]
            .as_array()
            .ok_or_else(|| crate::assertions::Failure::new("perp symbols missing"))?,
        "fapi.exchangeInfo.symbols",
    )?;
    let btc = *perp_symbols
        .get(profile.symbols.perp.symbol.as_str())
        .ok_or_else(|| crate::assertions::Failure::new("perp exchangeInfo missing BTCUSDT-PERP"))?;
    ensure(value_str(btc, "status")? == "TRADING" && value_str(btc, "tradingStatus")? == "TRADING", "BTCUSDT-PERP status mismatch")?;
    ensure(
        value_str(btc, "contractType")? == "PERPETUAL" && value_str(btc, "marginAsset")? == profile.symbols.perp.margin_asset,
        "BTCUSDT-PERP contractType/marginAsset mismatch",
    )?;
    ensure(
        value_str(btc, "pair")? == profile.symbols.perp.pair
            && value_str(btc, "baseAsset")? == profile.symbols.perp.base_asset
            && value_str(btc, "quoteAsset")? == profile.symbols.perp.quote_asset,
        "BTCUSDT-PERP pair/assets mismatch",
    )?;
    ensure(
        value_u64(btc, "pricePrecision")? == profile.symbols.perp.price_decimals as u64
            && value_u64(btc, "quantityPrecision")? == profile.symbols.perp.quantity_decimals as u64,
        "BTCUSDT-PERP precision decimals mismatch",
    )?;
    expect_decimal_field(btc, "priceTick", &profile.symbols.perp.price_tick, "perp priceTick")?;
    expect_decimal_field(btc, "quantityStep", &profile.symbols.perp.quantity_step, "perp quantityStep")?;
    let tif: Vec<&str> = btc["timeInForce"]
        .as_array()
        .ok_or_else(|| crate::assertions::Failure::new("perp timeInForce missing"))?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    ensure(
        {
            let mut left = tif.clone();
            left.sort_unstable();
            let mut right: Vec<&str> = profile.symbols.perp.time_in_force.iter().map(String::as_str).collect();
            right.sort_unstable();
            left == right
        },
        "perp timeInForce mismatch",
    )?;
    let advertised: Vec<&str> = btc["orderTypes"]
        .as_array()
        .ok_or_else(|| crate::assertions::Failure::new("perp orderTypes missing"))?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    ensure(
        {
            let mut left = advertised.clone();
            left.sort_unstable();
            let mut right: Vec<&str> = profile.symbols.perp.advertised_order_types.iter().map(String::as_str).collect();
            right.sort_unstable();
            left == right
        },
        "perp advertised orderTypes mismatch",
    )?;
    ensure(
        {
            let mut left = advertised.clone();
            left.sort_unstable();
            let mut right: Vec<&str> = manifest
                .order_type_allowlist
                .perp_compat
                .advertised
                .iter()
                .map(String::as_str)
                .collect();
            right.sort_unstable();
            left == right
        },
        "perp advertised orderTypes diverge from manifest allowlist",
    )?;
    let gap_types: std::collections::BTreeSet<&str> = manifest
        .order_type_allowlist
        .perp_compat
        .advertised
        .iter()
        .filter(|value| !manifest.order_type_allowlist.perp_compat.accepted.contains(value))
        .map(String::as_str)
        .collect();
    for required in ["STOP", "STOP_MARKET", "TAKE_PROFIT", "TAKE_PROFIT_MARKET"] {
        ensure(gap_types.contains(required), format!("manifest must document perp gap type {required}"))?;
    }
    ensure(value_i64(&perp_exchange, "serverTime")? > 0, "perp serverTime missing")?;
    ensure(perp_symbols.contains_key(profile.symbols.perp.secondary_symbol.as_str()), "perp exchangeInfo missing secondary symbol")?;
    let perp_filters = btc["filters"]
        .as_array()
        .ok_or_else(|| crate::assertions::Failure::new("perp filters missing"))?;
    let perp_price_filter = perp_filters
        .iter()
        .find(|row| row.get("filterType").and_then(Value::as_str) == Some("PRICE_FILTER"))
        .ok_or_else(|| crate::assertions::Failure::new("perp PRICE_FILTER missing"))?;
    let perp_lot_filter = perp_filters
        .iter()
        .find(|row| row.get("filterType").and_then(Value::as_str) == Some("LOT_SIZE"))
        .ok_or_else(|| crate::assertions::Failure::new("perp LOT_SIZE missing"))?;
    expect_decimal_field(perp_price_filter, "tickSize", &profile.symbols.perp.price_tick, "perp tickSize")?;
    expect_decimal_field(perp_lot_filter, "stepSize", &profile.symbols.perp.quantity_step, "perp stepSize")?;

    // ------------------------------------------------------------ delivery discovery
    let delivery_response = client.get("/delivery/v1/contracts", &[])?;
    let delivery_rows = require_json_array(&delivery_response, Some(200))?
        .clone();
    let delivery_value = Value::Array(delivery_rows.clone());
    expect_no_internal_leaks(&delivery_value, patterns)?;
    let delivery_map = symbol_map(&delivery_rows, "delivery.contracts")?;
    for symbol in [
        &profile.symbols.delivery.symbol,
        &profile.symbols.delivery.expired_symbol,
        &profile.symbols.delivery.secondary_symbol,
        &profile.symbols.delivery.secondary_expired_symbol,
    ] {
        ensure(
            delivery_map.contains_key(symbol.as_str()),
            format!("delivery contracts missing symbol {symbol}"),
        )?;
    }
    let live_contract = *delivery_map
        .get(profile.symbols.delivery.symbol.as_str())
        .ok_or_else(|| crate::assertions::Failure::new("delivery live contract missing"))?;
    ensure(value_str(live_contract, "contractType")? == profile.symbols.delivery.contract_type, "delivery contractType mismatch")?;
    ensure(
        value_str(live_contract, "status")? == "trading" && value_str(live_contract, "tradingStatus")? == "TRADING",
        "delivery live status mismatch",
    )?;
    ensure(
        value_str(live_contract, "baseAsset")? == profile.symbols.delivery.base_asset
            && value_str(live_contract, "quoteAsset")? == profile.symbols.delivery.quote_asset,
        "delivery assets mismatch",
    )?;
    ensure(
        value_str(live_contract, "feeAssetPolicy")? == profile.symbols.delivery.fee_asset_policy,
        "delivery feeAssetPolicy mismatch",
    )?;
    for (key, expected, label) in [
        ("multiplier", profile.symbols.delivery.multiplier.as_str(), "delivery.multiplier"),
        ("makerFee", profile.symbols.delivery.maker_fee_rate.as_str(), "delivery.makerFee"),
        ("makerFeeRate", profile.symbols.delivery.maker_fee_rate.as_str(), "delivery.makerFeeRate"),
        ("takerFee", profile.symbols.delivery.taker_fee_rate.as_str(), "delivery.takerFee"),
        ("takerFeeRate", profile.symbols.delivery.taker_fee_rate.as_str(), "delivery.takerFeeRate"),
        ("settlementFee", profile.symbols.delivery.settlement_fee_rate.as_str(), "delivery.settlementFee"),
    ] {
        expect_decimal_field(live_contract, key, expected, label)?;
    }
    ensure(
        value_u64(live_contract, "maxLeverage")? == profile.symbols.delivery.max_leverage as u64,
        "delivery maxLeverage mismatch",
    )?;
    ensure(
        value_u64(live_contract, "priceDecimals")? == profile.symbols.delivery.price_decimals as u64
            && value_u64(live_contract, "quantityDecimals")? == profile.symbols.delivery.quantity_decimals as u64,
        "delivery precision decimals mismatch",
    )?;
    expect_decimal_field(live_contract, "priceTick", &profile.symbols.delivery.price_tick, "delivery priceTick")?;
    expect_decimal_field(live_contract, "qtyStep", &profile.symbols.delivery.quantity_step, "delivery qtyStep")?;
    ensure(value_u64(live_contract, "priceBandBps")? == profile.symbols.delivery.price_band_bps, "delivery priceBandBps mismatch")?;
    ensure(value_u64(live_contract, "maxMarkAgeMs")? == profile.symbols.delivery.mark_max_age_ms, "delivery maxMarkAgeMs mismatch")?;
    let cutoff = value_i64(live_contract, "cutoffTime")?;
    let expiry = value_i64(live_contract, "expiryTs")?;
    let settlement = value_i64(live_contract, "settlementTs")?;
    ensure(cutoff > 0 && cutoff < expiry && expiry < settlement, "delivery timestamp ordering invalid")?;
    ensure(value_i64(live_contract, "lastTradeTs")? == expiry, "delivery lastTradeTs expected to equal expiryTs")?;
    let expired = *delivery_map
        .get(profile.symbols.delivery.expired_symbol.as_str())
        .ok_or_else(|| crate::assertions::Failure::new("delivery expired contract missing"))?;
    ensure(
        value_str(expired, "status")? == "delisted"
            && value_str(expired, "tradingStatus")? == profile.symbols.delivery.expired_status,
        "delivery expired contract status mismatch",
    )?;
    ensure(value_str(expired, "contractType")? == "currentQuarter", "delivery expired contractType mismatch")?;
    let delivery_mark_response = client.get(
        &format!("/delivery/v1/mark/{}", profile.symbols.delivery.symbol),
        &[],
    )?;
    let delivery_mark_map = require_json_object(&delivery_mark_response, Some(200))?;
    let delivery_mark = Value::Object(delivery_mark_map.clone());
    expect_no_internal_leaks(&delivery_mark, patterns)?;
    ensure(value_decimal(&delivery_mark, "mark")? > Decimal::ZERO, "delivery mark must be positive")?;
    ensure(value_decimal(&delivery_mark, "index")? > Decimal::ZERO, "delivery index must be positive")?;
    ensure(value_decimal(&delivery_mark, "fundingRate")?.is_zero(), "delivery fundingRate must be zero")?;
    ensure(value_decimal(&delivery_mark, "basisEma")?.is_zero(), "delivery basisEma must be zero")?;
    ensure(value_bool(&delivery_mark, "healthy")?, "delivery mark healthy must be true")?;
    ensure(
        value_u64(&delivery_mark, "contract")? == profile.symbols.delivery.contract,
        "delivery mark contract id mismatch",
    )?;
    ensure(
        delivery_mark.get("sources").and_then(Value::as_array).is_some(),
        "delivery mark sources must be a list",
    )?;
    ensure(delivery_mark.get("epoch").is_some(), "delivery mark epoch missing")?;

    // ------------------------------------------------------------ options discovery
    let options = &profile.symbols.options;
    let contract_response = client.get(
        "/options/v1/contract",
        &[("symbol", options.symbol.clone())],
    )?;
    let contract_map = require_json_object(&contract_response, Some(200))?;
    let contract = Value::Object(contract_map.clone());
    expect_no_internal_leaks(&contract, patterns)?;
    ensure(
        value_str(&contract, "symbol")? == options.symbol
            && value_str(&contract, "targetId")? == options.target_id,
        "options contract symbol/targetId mismatch",
    )?;
    ensure(
        value_str(&contract, "underlying")? == options.underlying
            && value_str(&contract, "underlyingCode")? == options.underlying_code,
        "options contract underlying mismatch",
    )?;
    ensure(
        value_str(&contract, "side")? == options.side && value_str(&contract, "right")? == "call",
        "options contract side/right mismatch",
    )?;
    ensure(value_u64(&contract, "contractId")? == options.contract_id, "options contractId mismatch")?;
    for (key, expected, label) in [
        ("strikePrice", options.strike.as_str(), "options strikePrice"),
        ("strike", options.strike.as_str(), "options strike alias"),
        ("multiplier", options.multiplier.as_str(), "options multiplier"),
        ("priceTick", options.price_tick.as_str(), "options priceTick"),
        ("quantityStep", options.quantity_step.as_str(), "options quantityStep"),
        ("stepSize", options.quantity_step.as_str(), "options stepSize"),
        ("qtyStep", options.quantity_step.as_str(), "options qtyStep"),
        ("makerFeeRate", options.maker_fee_rate.as_str(), "options makerFeeRate"),
        ("takerFeeRate", options.taker_fee_rate.as_str(), "options takerFeeRate"),
    ] {
        expect_decimal_field(&contract, key, expected, label)?;
    }
    ensure(value_u64(&contract, "maxLeverage")? == options.max_leverage as u64, "options maxLeverage mismatch")?;
    ensure(
        value_u64(&contract, "priceDecimals")? == options.price_decimals as u64
            && value_u64(&contract, "quantityDecimals")? == options.quantity_decimals as u64,
        "options precision decimals mismatch",
    )?;
    ensure(
        value_str(&contract, "status")? == "trading" && value_str(&contract, "tradingStatus")? == "TRADING",
        "options contract status mismatch",
    )?;
    ensure(
        value_u64(&contract, "expiryDate")? == options.expiry_ts
            && value_u64(&contract, "settlementTs")? == options.settlement_ts
            && value_u64(&contract, "cutoffTime")? == options.cutoff_ts,
        "options expiry/settlement/cutoff mismatch",
    )?;
    ensure(
        value_str(&contract, "maxOrder")? == "1000"
            && value_str(&contract, "minOrder")? == "1"
            && value_bool(&contract, "autoExercise")?,
        "options trading metadata mismatch",
    )?;

    let contracts_response = client.get(
        "/options/v1/contracts",
        &[("symbol", options.symbol.clone())],
    )?;
    let contracts_rows = require_json_array(&contracts_response, Some(200))?.clone();
    expect_no_internal_leaks(&Value::Array(contracts_rows.clone()), patterns)?;
    let contracts_map = symbol_map(&contracts_rows, "options.contracts")?;
    ensure(contracts_map.contains_key(options.symbol.as_str()), "options contracts list missing profile symbol")?;
    let all_contracts_response = client.get("/options/v1/contracts", &[])?;
    let all_contract_rows = require_json_array(&all_contracts_response, Some(200))?;
    let all_contracts = symbol_map(all_contract_rows, "options.contracts")?;
    ensure(all_contracts.contains_key(options.put_symbol.as_str()), "options contracts list missing put symbol")?;

    let chain_response = client.get(
        "/options/v1/chain",
        &[("symbol", options.symbol.clone()), ("limit", "2".to_string())],
    )?;
    let chain_map = require_json_object(&chain_response, Some(200))?;
    let chain = Value::Object(chain_map.clone());
    expect_no_internal_leaks(&chain, patterns)?;
    ensure(value_str(&chain, "underlying")? == options.underlying, "options chain underlying mismatch")?;
    ensure(
        value_u64(&chain, "limit")? == 2 && value_u64(&chain, "offset")? == 0,
        "options chain pagination metadata mismatch",
    )?;
    ensure(value_u64(&chain, "total")? >= 1, "options chain total missing")?;
    ensure(
        value_u64(&chain, "revision")? == options.chain_revision,
        format!("options chain revision mismatch: {}", chain["revision"]),
    )?;
    let chain_rows = chain["contracts"]
        .as_array()
        .ok_or_else(|| crate::assertions::Failure::new("options chain contracts missing"))?;
    ensure(chain_rows.len() == 2, "options chain limit=2 must return two contracts")?;
    let chain_map = symbol_map(chain_rows, "options.chain.contracts")?;
    let chain_row = *chain_map
        .get(options.symbol.as_str())
        .ok_or_else(|| crate::assertions::Failure::new("options chain first page missing profile symbol"))?;
    ensure(
        value_u64(chain_row, "contractId")? == options.contract_id
            && value_str(chain_row, "option_side")? == options.side,
        "options chain row identity mismatch",
    )?;
    ensure(
        value_str(chain_row, "tradingStatus")? == "TRADING" && value_str(chain_row, "status")? == "trading",
        "options chain row status mismatch",
    )?;
    expect_decimal_field(chain_row, "multiplier", &options.multiplier, "chain multiplier")?;
    for key in ["mark", "iv", "stressImPerContract", "stressMmPerContract"] {
        ensure(
            value_decimal(chain_row, key)? > Decimal::ZERO,
            format!("options chain {key} must be positive"),
        )?;
    }
    let greeks = chain_row
        .get("greeks")
        .and_then(Value::as_object)
        .ok_or_else(|| crate::assertions::Failure::new("options chain greeks missing"))?;
    for key in ["delta", "gamma", "theta", "vega", "rho"] {
        ensure(greeks.contains_key(key), format!("options chain greeks missing {key}"))?;
    }

    let options_mark_response = client.get(
        "/options/v1/mark",
        &[("symbol", options.symbol.clone())],
    )?;
    let mark_map = require_json_object(&options_mark_response, Some(200))?;
    let options_mark = Value::Object(mark_map.clone());
    expect_no_internal_leaks(&options_mark, patterns)?;
    ensure(
        value_str(&options_mark, "symbol")? == options.symbol
            && value_u64(&options_mark, "contractId")? == options.contract_id,
        "options mark identity mismatch",
    )?;
    ensure(
        value_str(&options_mark, "underlying")? == options.underlying,
        "options mark underlying mismatch",
    )?;
    let mark_healthy = value_bool(&options_mark, "healthy")?;
    if !mark_healthy {
        ensure(
            value_bool(&options_mark, "degraded")?
                && options_mark
                    .get("sourceError")
                    .and_then(Value::as_str)
                    .is_some_and(|error| !error.is_empty()),
            "degraded options mark must report degraded=true and a sourceError",
        )?;
    }
    for key in ["markPrice", "bidIV", "askIV", "delta", "gamma", "vega", "rho", "stressInitialMargin"] {
        ensure(
            value_decimal(&options_mark, key)? > Decimal::ZERO,
            format!("options mark {key} must be positive"),
        )?;
    }
    ensure(options_mark.get("theta").is_some(), "options mark theta missing")?;
    ensure(value_str(&options_mark, "multiplier")? == options.multiplier, "options mark multiplier mismatch")?;
    ensure(
        value_u64(&options_mark, "expiryDate")? == options.expiry_ts
            && value_u64(&options_mark, "settlementTs")? == options.settlement_ts,
        "options mark expiry/settlement mismatch",
    )?;

    let eapi_exchange_response = client.get("/eapi/v1/exchangeInfo", &[])?;
    let eapi_exchange_map = require_json_object(&eapi_exchange_response, Some(200))?;
    let eapi_exchange = Value::Object(eapi_exchange_map.clone());
    expect_no_internal_leaks(&eapi_exchange, patterns)?;
    let eapi_symbols = symbol_map(
        eapi_exchange["optionSymbols"]
            .as_array()
            .ok_or_else(|| crate::assertions::Failure::new("eapi optionSymbols missing"))?,
        "eapi.optionSymbols",
    )?;
    let eapi_row = *eapi_symbols
        .get(options.symbol.as_str())
        .ok_or_else(|| crate::assertions::Failure::new("eapi exchangeInfo missing QQQ call"))?;
    ensure(
        value_u64(eapi_row, "contractId")? == options.contract_id
            && value_str(eapi_row, "underlying")? == options.underlying,
        "eapi option symbol identity mismatch",
    )?;
    ensure(
        value_str(eapi_row, "side")? == options.side
            && value_str(eapi_row, "status")? == "TRADING"
            && value_str(eapi_row, "tradingStatus")? == "TRADING",
        "eapi option symbol status/side mismatch",
    )?;
    for (key, expected, label) in [
        ("multiplier", options.multiplier.as_str(), "eapi multiplier"),
        ("priceTick", options.price_tick.as_str(), "eapi priceTick"),
        ("quantityStep", options.quantity_step.as_str(), "eapi quantityStep"),
        ("stepSize", options.quantity_step.as_str(), "eapi stepSize"),
    ] {
        expect_decimal_field(eapi_row, key, expected, label)?;
    }
    ensure(
        value_u64(eapi_row, "expiryDate")? == options.expiry_ts
            && value_u64(eapi_row, "cutoffTime")? == options.cutoff_ts
            && value_u64(eapi_row, "settlementTs")? == options.settlement_ts,
        "eapi option expiry/cutoff/settlement mismatch",
    )?;
    ensure(value_str(eapi_row, "targetId")? == options.target_id, "eapi option targetId mismatch")?;
    ensure(
        matches!(value_str(eapi_row, "contractType")?, "ETF_OPTIONS" | "OPTIONS"),
        "eapi option contractType missing",
    )?;
    let eapi_filters = eapi_row["filters"]
        .as_array()
        .ok_or_else(|| crate::assertions::Failure::new("eapi filters missing"))?;
    let eapi_price_filter = eapi_filters
        .iter()
        .find(|row| row.get("filterType").and_then(Value::as_str) == Some("PRICE_FILTER"))
        .ok_or_else(|| crate::assertions::Failure::new("eapi PRICE_FILTER missing"))?;
    expect_decimal_field(eapi_price_filter, "tickSize", &options.price_tick, "eapi tickSize")?;
    expect_decimal_field(eapi_price_filter, "stepSize", &options.quantity_step, "eapi stepSize filter")?;
    for key in ["optionAssets", "optionContracts"] {
        ensure(
            eapi_exchange.get(key).and_then(Value::as_array).is_some(),
            format!("eapi exchangeInfo missing {key}"),
        )?;
    }
    ensure(
        eapi_exchange["optionAssets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item.get("name").and_then(Value::as_str) == Some(options.quote_asset.as_str())),
        "eapi exchangeInfo optionAssets missing USD",
    )?;
    ensure(
        eapi_exchange["optionContracts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| {
                item.get("underlying").and_then(Value::as_str) == Some(options.underlying.as_str())
                    && item.get("baseAsset").and_then(Value::as_str) == Some(options.base_asset.as_str())
                    && item.get("quoteAsset").and_then(Value::as_str) == Some(options.quote_asset.as_str())
            }),
        "eapi exchangeInfo optionContracts missing QQQ/USD",
    )?;

    // ------------------------------------------------------------ public endpoints and gaps
    let ping_response = client.get("/eapi/v1/ping", &[])?;
    let ping = require_json_object(&ping_response, Some(200))?;
    ensure(ping.is_empty(), format!("eapi ping expected empty object, got {ping:?}"))?;
    for endpoint in ["/api/v3/time", "/eapi/v1/time"] {
        let response = client.get(endpoint, &[])?;
        let body = require_json_object(&response, Some(200))?;
        ensure(
            body.get("serverTime").and_then(Value::as_i64).is_some(),
            format!("{endpoint} missing integer serverTime"),
        )?;
    }
    for (endpoint, query) in [
        ("/api/v3/depth", vec![("symbol", profile.symbols.spot.symbol.clone()), ("limit", "5".into())]),
        ("/fapi/v1/depth", vec![("symbol", profile.symbols.perp.symbol.clone()), ("limit", "5".into())]),
        ("/eapi/v1/depth", vec![("symbol", options.symbol.clone()), ("limit", "10".into())]),
    ] {
        let response = client.get(endpoint, &query)?;
        let body = require_json_object(&response, Some(200))?;
        ensure(
            body.get("bids").and_then(Value::as_array).is_some()
                && body.get("asks").and_then(Value::as_array).is_some(),
            format!("{endpoint} missing bids/asks arrays"),
        )?;
    }
    let index_response = client.get(
        "/eapi/v1/index",
        &[("underlying", options.underlying.clone())],
    )?;
    let index_body = require_json_object(&index_response, Some(200))?;
    ensure(
        index_body
            .get("indexPrice")
            .and_then(Value::as_str)
            .and_then(|value| crate::oracle::parse_decimal_str(value, "indexPrice").ok())
            .is_some_and(|value| value > Decimal::ZERO),
        "eapi indexPrice must be positive",
    )?;
    let index_gap_response = client.get(
        "/eapi/v1/index",
        &[("underlying", options.underlying_code.clone())],
    )?;
    let index_gap = manifest
        .known_gaps
        .iter()
        .find(|gap| gap.id == "options-index-requires-api-underlying")
        .ok_or_else(|| crate::assertions::Failure::new("manifest missing options-index gap"))?;
    let index_code = index_gap
        .pinned_error
        .as_ref()
        .map(|error| error.code)
        .unwrap_or(-1121);
    crate::assertions::expect_shared_error(&index_gap_response, 400, index_code, "invalid_symbol", None)?;
    for (endpoint, symbol) in [
        ("/api/v3/klines", profile.symbols.spot.symbol.clone()),
        ("/fapi/v1/klines", profile.symbols.perp.symbol.clone()),
    ] {
        let response = client.get(
            endpoint,
            &[
                ("symbol", symbol),
                ("interval", "1m".to_string()),
                ("limit", "2".to_string()),
            ],
        )?;
        crate::assertions::expect_error_envelope(
            &response,
            &ErrorExpectation {
                status: Some(503),
                code: Some(-1001),
                kind: Some("unavailable"),
                retryable: Some(true),
                retry_after_ms: Some(Some(1000)),
                ..Default::default()
            },
        )?;
    }
    ensure(
        profile.known_gaps.kline_history_requires_market_data,
        "profile must declare kline_history_requires_market_data gap",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn symbol_map_indexes_rows_and_rejects_malformed() {
        let rows = vec![json!({"symbol": "A"}), json!({"symbol": "B"})];
        let map = symbol_map(&rows, "test").unwrap();
        assert_eq!(map.len(), 2);
        assert_eq!(map.get("A").unwrap()["symbol"], "A");
        assert!(symbol_map(&[json!({"symbol": 1})], "test").is_err());
    }

    #[test]
    fn case_metadata_is_well_formed() {
        assert!(crate::routes::is_valid_case_id(CASE_ID));
        assert_eq!(SUITE, "foundation");
        assert!(!CASE_NAME.is_empty());
    }
}
