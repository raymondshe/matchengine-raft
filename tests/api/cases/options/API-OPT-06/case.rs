// API-OPT-06: Options expiry, exercise and settlement contract gap pins.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::assertions::{
    Failure, TestResult, ensure, expect_legacy_error, expect_shared_error,
};
use crate::options::{contract, contracts, settlements_for};
use crate::stack::TestContext;

pub const CASE_ID: &str = "API-OPT-06";
pub const CASE_NAME: &str = "Expiry, exercise and cash settlement";
pub const SUITE: &str = "options";
pub const DESCRIPTION: &str =
    "Pins the controlled-expiry fixture boundary: active contract settlement is null (no early exercise), public exerciseHistory is an array, historical settled contracts remain in retained metadata with autoExercise/settled status, retired contracts are not addressable by native settlement/eapi mark, and unsigned eapi exerciseRecord/bill require the unconfigured API key; live automatic exercise/settlement payout and idempotency require the pinned fixture gap.";

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let profile = ctx.profile.symbols.options.clone();
    let active_symbol = profile.symbol.as_str();
    for gap in [
        "options-expiry-exercise-settlement-fixture-required",
        "options-retired-contract-settlement-not-addressable",
        "options-private-auth-unconfigured-on-quickstart",
    ] {
        ensure(
            ctx.manifest.known_gaps.iter().any(|entry| entry.id == gap)
                || (gap == "options-private-auth-unconfigured-on-quickstart"
                    && ctx
                        .profile
                        .known_gaps
                        .options_private_auth_unconfigured_on_quickstart),
            format!("manifest/profile missing options expiry gap {gap}"),
        )?;
    }

    // Active contract has no early settlement/exercise.
    let active_settlement = settlements_for(&mut ctx.client, active_symbol, 1000)?;
    ensure(
        active_settlement.get("settlement").is_some_and(Value::is_null)
            && active_settlement.get("user").and_then(Value::as_u64) == Some(1000),
        format!("active options contract should have null settlement: {active_settlement}"),
    )?;
    let exercise_history = ctx.client.get("/eapi/v1/exerciseHistory", &[])?;
    let history_rows = crate::assertions::require_json_array(&exercise_history, Some(200))?;
    ensure(
        history_rows.is_empty(),
        format!("unexpected public options exercise history rows: {history_rows:?}"),
    )?;

    // Historical settled contracts stay in retained metadata with autoExercise.
    let catalog = contracts(&mut ctx.client, Some(&profile.underlying_code))?;
    let settled: Vec<&Value> = catalog
        .iter()
        .filter(|row| row.get("status").and_then(Value::as_str) == Some("settled"))
        .collect();
    ensure(
        !settled.is_empty(),
        "options contracts catalog should retain historical settled contracts",
    )?;
    let retired_symbol = settled[0]
        .get("symbol")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::new("settled contract missing symbol"))?
        .to_string();
    ensure(
        settled[0].get("autoExercise").and_then(Value::as_bool) == Some(true)
            && settled[0]
                .get("settlementTs")
                .and_then(Value::as_u64)
                .is_some()
            && settled[0]
                .get("expiryTs")
                .and_then(Value::as_u64)
                .is_some(),
        format!("settled contract metadata mismatch: {}", settled[0]),
    )?;
    let retired_by_symbol = contracts(&mut ctx.client, None)?
        .into_iter()
        .find(|row| row.get("symbol").and_then(Value::as_str) == Some(retired_symbol.as_str()))
        .ok_or_else(|| Failure::new("retained contracts lookup missed settled symbol"))?;
    ensure(
        retired_by_symbol
            .get("status")
            .and_then(Value::as_str)
            == Some("settled"),
        "retained settled contract status mismatch",
    )?;

    // Retired historical contracts are not in the BFF active target catalog.
    let response = ctx.client.get(
        "/options/v1/settlement",
        &[
            ("symbol", retired_symbol.clone()),
            ("user_id", "1000".to_string()),
        ],
    )?;
    expect_legacy_error(&response, 404, -1121, "unknown_target", None)?;
    let eapi_mark = ctx
        .client
        .get("/eapi/v1/mark", &[("symbol", retired_symbol.clone())])?;
    expect_shared_error(&eapi_mark, 400, -1121, "invalid_symbol", None)?;

    // Historical/active contract count remains the configured chain.
    let active_contract = contract(&mut ctx.client, active_symbol)?;
    ensure(
        active_contract.get("autoExercise").and_then(Value::as_bool) == Some(true)
            && active_contract.get("expiryTs").and_then(Value::as_u64)
                == Some(profile.expiry_ts)
            && active_contract.get("settlementTs").and_then(Value::as_u64)
                == Some(profile.settlement_ts),
        format!("active contract expiry metadata mismatch: {active_contract}"),
    )?;
    let retired_symbols: BTreeSet<&str> = settled
        .iter()
        .filter_map(|row| row.get("symbol").and_then(Value::as_str))
        .collect();
    ensure(
        !retired_symbols.is_empty() && retired_symbols.len() <= catalog.len(),
        "settled symbol set invalid",
    )?;

    // Private signed exercise/settlement projections require API key.
    for path in [
        "/eapi/v1/exerciseRecord",
        "/eapi/v1/bill",
    ] {
        let response = ctx.client.get(path, &[])?;
        expect_shared_error(&response, 401, -2014, "bad_api_key", None)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn btree_set_import_is_used() {
        let mut set = BTreeSet::new();
        set.insert("QQQ-261225-600-C");
        assert!(set.contains("QQQ-261225-600-C"));
    }
}
