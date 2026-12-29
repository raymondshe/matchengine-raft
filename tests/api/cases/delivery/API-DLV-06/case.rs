// API-DLV-06: Delivery settlement records, inverse payout math and idempotency.

use rust_decimal::Decimal;
use serde_json::Value;

use crate::assertions::{
    Failure, TestResult, ensure, require_json_object,
};
use crate::delivery::{
    contract, contracts, mark, settlements,
};
use crate::fixtures::delivery_ledger_cli;
use crate::flows::{value_decimal, value_str};
use crate::oracle::{
    decimal_text, delivery_fee_base, delivery_realized_pnl, parse_decimal_str,
};
use crate::stack::TestContext;

pub const CASE_ID: &str = "API-DLV-06";
pub const CASE_NAME: &str = "Settlement and no double settlement";
pub const SUITE: &str = "delivery";
pub const DESCRIPTION: &str =
    "Historical expired-contract settlement record immutability, exact inverse payout and settlement-fee math on per-user records, idempotent settle-batch retry with no duplicate payout, conflicting retry rejection, active-contract null settlement, per-user filter gap and pinned live-payout fixture gap.";

fn settlement_terms(
    ctx: &mut TestContext,
    symbol: &str,
    limit: usize,
) -> TestResult<Value> {
    settlements(&mut ctx.client, symbol, limit)
}

fn ensure_historical_settlement(
    ctx: &mut TestContext,
    contract_id: &str,
    symbol: &str,
) -> TestResult<String> {
    let existing = settlement_terms(ctx, symbol, 100)?;
    if existing.get("settlement").is_some_and(|value| !value.is_null()) {
        return Ok(decimal_text(value_decimal(
            existing
                .get("settlement")
                .ok_or_else(|| Failure::new("settlement missing"))?,
            "settlementPrice",
        )?));
    }
    // Fresh lab fallback: drive the already-expired historical contract to a
    // deterministic settled/delisted record through the fixture CLI.
    let _ = delivery_ledger_cli(
        ctx,
        &["contract-status", "--contract", contract_id, "--status", "expiry_halt"],
    )?;
    let mark_view = mark(&mut ctx.client, symbol)?;
    let price = value_decimal(&mark_view, "mark")?;
    ensure(price > Decimal::ZERO, "expired delivery mark must be positive")?;
    let rows = contracts(&mut ctx.client)?;
    let row = contract(&rows, symbol)?;
    let settlement_ts = row
        .get("settlementTs")
        .and_then(Value::as_u64)
        .ok_or_else(|| Failure::new("expired contract missing settlementTs"))?;
    let price_text = decimal_text(price);
    let settlement_ts_text = settlement_ts.to_string();
    let window_start_text = settlement_ts.saturating_sub(1_800_000).to_string();
    let window_end_text = settlement_ts.to_string();
    let _ = delivery_ledger_cli(
        ctx,
        &[
            "settle-batch",
            "--contract",
            contract_id,
            "--epoch",
            "1",
            "--price",
            &price_text,
            "--settlement-ts",
            &settlement_ts_text,
            "--window-start-ms",
            &window_start_text,
            "--window-end-ms",
            &window_end_text,
            "--sample-count",
            "1800",
            "--evidence",
            "dlv06 fixture settlement",
        ],
    )?;
    let _ = delivery_ledger_cli(
        ctx,
        &["contract-status", "--contract", contract_id, "--status", "delisted"],
    );
    let after = settlement_terms(ctx, symbol, 100)?;
    let settlement = after
        .get("settlement")
        .filter(|value| !value.is_null())
        .ok_or_else(|| Failure::new(format!("failed to create historical settlement: {after}")))?;
    Ok(decimal_text(value_decimal(settlement, "settlementPrice")?))
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let profile = ctx.profile.symbols.delivery.clone();
    let expired_symbol = profile.expired_symbol.as_str();
    let live_symbol = profile.symbol.as_str();
    let multiplier = parse_decimal_str(&profile.multiplier, "multiplier")?;
    let settlement_rate = parse_decimal_str(&profile.settlement_fee_rate, "settlement fee")?;
    let contract_id = profile.expired_contract.to_string();

    for gap in [
        "delivery-settlement-records-user-filter-ignored",
        "delivery-live-settlement-payout-fixture-required",
        "delivery-time-driven-expiry-clock-fixture-required",
    ] {
        ensure(
            ctx.manifest.known_gaps.iter().any(|entry| entry.id == gap),
            format!("manifest missing pinned settlement gap {gap}"),
        )?;
    }

    // Active contract has no premature settlement record.
    let live = settlement_terms(ctx, live_symbol, 100)?;
    ensure(
        live.get("symbol").and_then(Value::as_str) == Some(live_symbol)
            && live
                .get("settlement")
                .is_some_and(Value::is_null)
            && require_json_array_from(&live, "records")?.is_empty(),
        format!("active delivery contract should have no settlement yet: {live}"),
    )?;

    // Historical expired contract is settled/delisted and immutable.
    let _ = ensure_historical_settlement(ctx, &contract_id, expired_symbol)?;
    let rows = contracts(&mut ctx.client)?;
    let expired = contract(&rows, expired_symbol)?;
    ensure(
        expired.get("status").and_then(Value::as_str) == Some("delisted")
            && expired.get("tradingStatus").and_then(Value::as_str) == Some("EXPIRED"),
        format!("expired delivery contract status mismatch: {expired}"),
    )?;
    let before = settlement_terms(ctx, expired_symbol, 100)?;
    let settlement = before
        .get("settlement")
        .filter(|value| !value.is_null())
        .ok_or_else(|| Failure::new(format!("expired settlement missing: {before}")))?;
    let settlement_price = value_decimal(settlement, "settlementPrice")?;
    let settlement_ts = settlement
        .get("settlementTs")
        .and_then(Value::as_u64)
        .ok_or_else(|| Failure::new("settlement missing settlementTs"))?;
    let epoch = settlement
        .get("epoch")
        .and_then(Value::as_u64)
        .ok_or_else(|| Failure::new("settlement missing epoch"))?;
    let created_seq = settlement
        .get("createdSeq")
        .and_then(Value::as_u64)
        .ok_or_else(|| Failure::new("settlement missing createdSeq"))?;
    let sample_count = settlement
        .get("sampleCount")
        .and_then(Value::as_u64)
        .ok_or_else(|| Failure::new("settlement missing sampleCount"))?;
    let window_start = settlement
        .get("windowStartMs")
        .and_then(Value::as_u64)
        .ok_or_else(|| Failure::new("settlement missing windowStartMs"))?;
    let window_end = settlement
        .get("windowEndMs")
        .and_then(Value::as_u64)
        .ok_or_else(|| Failure::new("settlement missing windowEndMs"))?;
    let evidence = value_str(settlement, "evidence")?;
    let contract_settlement_ts = expired
        .get("settlementTs")
        .and_then(Value::as_u64)
        .ok_or_else(|| Failure::new("expired contract missing settlementTs"))?;
    let min_samples = expired
        .get("minSettlementSamples")
        .and_then(Value::as_u64)
        .unwrap_or(1800);
    ensure(
        epoch > 0
            && created_seq > 0
            && sample_count >= min_samples
            && settlement_price > Decimal::ZERO
            && settlement_ts == contract_settlement_ts
            && window_start < window_end
            && evidence.contains(&format!("mean_index={}", decimal_text(settlement_price))),
        format!("expired settlement record fields mismatch: {settlement}"),
    )?;
    ensure(
        before.get("contract").and_then(Value::as_u64) == Some(profile.expired_contract)
            && before.get("symbol").and_then(Value::as_str) == Some(expired_symbol),
        "expired settlement envelope identity mismatch",
    )?;

    let records = require_json_array_from(&before, "records")?;
    if records.is_empty() {
        ensure(
            ctx.manifest
                .known_gaps
                .iter()
                .any(|gap| gap.id == "delivery-live-settlement-payout-fixture-required"),
            "empty historical settlement records must be explained by pinned fixture gap",
        )?;
    }
    for record in records {
        let contracts_count = value_decimal(record, "contracts")?;
        let entry_price = value_decimal(record, "entryPrice")?;
        let record_price = value_decimal(record, "settlementPrice")?;
        let fee = value_decimal(record, "settlementFee")?;
        let pnl = value_decimal(record, "realizedPnl")?;
        let shortfall = value_decimal(record, "shortfall")?;
        let is_long = record
            .get("long")
            .and_then(Value::as_bool)
            .ok_or_else(|| Failure::new(format!("settlement row missing long: {record}")))?;
        let signed = if is_long {
            contracts_count
        } else {
            -contracts_count
        };
        let expected_pnl =
            delivery_realized_pnl(signed, entry_price, record_price, multiplier)?;
        let expected_fee = delivery_fee_base(
            contracts_count,
            multiplier,
            record_price,
            settlement_rate,
        )?;
        ensure(
            record_price == settlement_price
                && record.get("contract").and_then(Value::as_u64)
                    == Some(profile.expired_contract)
                && record.get("seq").and_then(Value::as_u64) == Some(created_seq)
                && value_decimal(record, "contracts")? > Decimal::ZERO
                && entry_price > Decimal::ZERO
                && pnl == expected_pnl
                && fee == expected_fee
                && shortfall >= Decimal::ZERO
                && record.get("user").and_then(Value::as_u64).is_some(),
            format!(
                "settlement row math mismatch: {record}; expected pnl={expected_pnl} fee={expected_fee}"
            ),
        )?;
    }

    // Limit is honored and user_id is ignored (pinned gap).
    let limited = settlement_terms(ctx, expired_symbol, 1)?;
    let limited_records = require_json_array_from(&limited, "records")?;
    ensure(
        limited_records.len() == records.len().min(1),
        format!("settlement limit=1 mismatch: {limited}"),
    )?;
    let filtered_response = ctx.client.get(
        "/delivery/v1/settlements",
        &[
            ("symbol", expired_symbol.to_string()),
            ("user_id", "1".to_string()),
            ("limit", "100".to_string()),
        ],
    )?;
    let filtered = Value::Object(require_json_object(&filtered_response, Some(200))?.clone());
    let filtered_records = require_json_array_from(&filtered, "records")?;
    ensure(
        filtered_records.len() == records.len()
            && filtered.get("settlement") == before.get("settlement"),
        format!("user_id filter unexpectedly changed settlement response: {filtered}"),
    )?;
    if !filtered_records.is_empty() {
        ensure(
            filtered_records
                .iter()
                .any(|row| row.get("user").and_then(Value::as_u64) == Some(1)),
            "expected historical settlement row for user 1",
        )?;
    }

    // Idempotent settle-batch retry: returns done without changing the record.
    let settlement_price_text = decimal_text(settlement_price);
    let settlement_ts_text = settlement_ts.to_string();
    let window_start_text = window_start.to_string();
    let window_end_text = window_end.to_string();
    let sample_count_text = sample_count.to_string();
    let epoch_text = epoch.to_string();
    let retry_output = delivery_ledger_cli(
        ctx,
        &[
            "settle-batch",
            "--contract",
            &contract_id,
            "--epoch",
            &epoch_text,
            "--price",
            &settlement_price_text,
            "--settlement-ts",
            &settlement_ts_text,
            "--window-start-ms",
            &window_start_text,
            "--window-end-ms",
            &window_end_text,
            "--sample-count",
            &sample_count_text,
            "--evidence",
            "dlv06 idempotent retry",
        ],
    )?;
    let after_retry = settlement_terms(ctx, expired_symbol, 100)?;
    ensure(
        after_retry == before,
        format!(
            "idempotent settle-batch retry changed public records: before={before} after={after_retry} output={retry_output}"
        ),
    )?;

    // Conflicting settlement terms for the existing epoch must be rejected.
    let conflict_price = decimal_text(settlement_price + Decimal::ONE);
    let conflict = delivery_ledger_cli(
        ctx,
        &[
            "settle-batch",
            "--contract",
            &contract_id,
            "--epoch",
            &epoch_text,
            "--price",
            &conflict_price,
            "--settlement-ts",
            &settlement_ts_text,
            "--window-start-ms",
            &window_start_text,
            "--window-end-ms",
            &window_end_text,
            "--sample-count",
            &sample_count_text,
            "--evidence",
            "dlv06 conflict retry",
        ],
    );
    if let Ok(output) = conflict {
        ensure(
            output.contains("Rejected")
                || output.contains("Conflict")
                || output.contains("conflict")
                || !output.contains("\"done\": true"),
            format!("conflicting settlement epoch unexpectedly succeeded: {output}"),
        )?;
    }
    let after_conflict = settlement_terms(ctx, expired_symbol, 100)?;
    ensure(
        after_conflict == before,
        "conflicting settlement retry mutated public records",
    )?;
    let missing_symbol = ctx
        .client
        .get("/delivery/v1/settlements", &[("symbol", "NOPE".to_string())])?;
    ensure(
        missing_symbol.status == 400,
        format!(
            "unknown delivery settlement symbol should be 400: {}",
            missing_symbol.summary()
        ),
    )?;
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
    fn settlement_array_helper_and_math_work() {
        let body = json!({"records": [{"user": 1}]});
        assert_eq!(require_json_array_from(&body, "records").unwrap().len(), 1);
        assert!(require_json_array_from(&body, "missing").is_err());
        let pnl = delivery_realized_pnl(
            Decimal::ONE,
            Decimal::from_str_exact("49505").unwrap(),
            Decimal::from_str_exact("49829.546233333333333333").unwrap(),
            Decimal::from(100),
        )
        .unwrap();
        assert_eq!(decimal_text(pnl), "0.000013156506235893");
        let fee = delivery_fee_base(
            Decimal::ONE,
            Decimal::from(100),
            Decimal::from_str_exact("49829.546233333333333333").unwrap(),
            Decimal::from_str_exact("0.0005").unwrap(),
        )
        .unwrap();
        assert_eq!(decimal_text(fee), "0.00000101");
    }
}
