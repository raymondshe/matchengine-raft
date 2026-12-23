//! Pure quarterly delivery listing/rollover planner.
//!
//! Computes the current and next quarter's last-Friday expiry in UTC,
//! deterministic contract/symbol ids and dated slugs, and the two contract
//! specs. It never talks to Kubernetes; the operator materializer applies the
//! result and reports immutable conflicts instead of rewriting live objects.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use serde::Deserialize;
use serde::Serialize;

use crate::model::AssetClass;
use crate::model::AssetId;
use crate::model::DeliveryContractSpec;
use crate::model::DeliveryContractType;
use crate::model::DeliveryListingSpec;
use crate::model::DeliveryMarginTierSpec;
use crate::model::DeliveryMarkConfig;
use crate::model::delivery_display_symbol;

const MS_PER_DAY: i64 = 86_400_000;
const MS_PER_HOUR: i64 = 3_600_000;
const MS_PER_MINUTE: i64 = 60_000;

/// One planned quarterly contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedDeliveryContract {
    pub contract: DeliveryContractSpec,
    pub symbol_id: u32,
    /// Expiry-scoped display family (`BTC-USD-261225`).
    pub family: String,
    /// Deterministic supervisor slot within the placement shard.
    pub slot: u16,
    /// Engine HTTP port (`httpBasePort + slot`), 0 when the shard has no base.
    pub http_port: u16,
    /// The symbol already exists in the catalog with this deterministic name.
    pub existing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryPlanConflict {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryPlan {
    pub generated_at_ms: u64,
    pub service: String,
    pub asset: String,
    pub current: Option<PlannedDeliveryContract>,
    pub next: Option<PlannedDeliveryContract>,
    /// Next contract-rollover instant for the current plan.
    pub next_rollover_at_ms: u64,
    pub conflicts: Vec<DeliveryPlanConflict>,
}

/// Inputs available from the catalog. Everything is read-only.
pub struct PlanContext<'a> {
    pub now_ms: u64,
    pub service: &'a str,
    pub asset: &'a str,
    /// Existing active `(slot, symbol)` pairs in the placement shard.
    pub existing_slots: &'a [(u16, String)],
    /// Existing symbol names owned by this service.
    pub existing_symbols: &'a BTreeSet<String>,
    /// `SymbolShard.spec.packing.maxProcessesPerPod` when the shard exists.
    pub shard_capacity: Option<u32>,
    /// `SymbolShard.spec.network.httpBasePort` when the shard exists.
    pub http_base_port: Option<u16>,
    /// Retired deterministic contract ids suppressed from planning.
    pub retired_contracts: &'a BTreeSet<u32>,
    /// Retired symbol slugs suppressed from planning.
    pub retired_symbols: &'a BTreeSet<String>,
}

fn conflict(code: &str, message: impl Into<String>) -> DeliveryPlanConflict {
    DeliveryPlanConflict {
        code: code.to_string(),
        message: message.into(),
    }
}

fn fail(conflicts: &mut Vec<DeliveryPlanConflict>, code: &str, message: String) {
    conflicts.push(conflict(code, message));
}

fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let year = i64::from(year) - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let month = i64::from(month);
    let day = i64::from(day);
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    (
        (year + i64::from(month <= 2)) as i32,
        month as u32,
        day as u32,
    )
}

/// Unix weekday with Monday = 0, ... Sunday = 6.
fn weekday_monday0(days: i64) -> i64 {
    (days + 3).rem_euclid(7)
}

fn last_weekday_of_month(year: i32, month: u32, weekday: i64) -> u32 {
    let next_month = if month == 12 { 1 } else { month + 1 };
    let next_year = if month == 12 { year + 1 } else { year };
    let last_day = days_from_civil(next_year, next_month, 1) - 1;
    let last_weekday = weekday_monday0(last_day);
    let delta = (last_weekday - weekday).rem_euclid(7);
    civil_from_days(last_day - delta).2
}

fn parse_hhmm(value: &str) -> Result<(u32, u32), String> {
    let value = value.trim();
    let (hour, minute) = value
        .split_once(':')
        .ok_or_else(|| format!("expiryTimeUtc {value:?} must be HH:MM"))?;
    let hour: u32 = hour
        .parse()
        .map_err(|_| format!("expiryTimeUtc {value:?} must be HH:MM"))?;
    let minute: u32 = minute
        .parse()
        .map_err(|_| format!("expiryTimeUtc {value:?} must be HH:MM"))?;
    if hour >= 24 || minute >= 60 {
        return Err(format!("expiryTimeUtc {value:?} must be 00:00..=23:59"));
    }
    Ok((hour, minute))
}

fn yymmdd(expiry_ts: u64) -> String {
    let (year, month, day) = civil_from_days((expiry_ts / 86_400_000) as i64);
    format!("{:02}{:02}{:02}", year.rem_euclid(100), month, day)
}

fn decimal_parts(value: &str) -> Option<(&str, Option<&str>)> {
    let text = value.trim();
    if text.is_empty() || text.starts_with(['+', '-']) {
        return None;
    }
    let mut parts = text.split('.');
    let whole = parts.next()?;
    let fraction = parts.next();
    if parts.next().is_some() || whole.is_empty() || !whole.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    if let Some(fraction) = fraction
        && (fraction.is_empty() || !fraction.chars().all(|ch| ch.is_ascii_digit()))
    {
        return None;
    }
    Some((whole, fraction))
}

fn positive_decimal(value: &str) -> bool {
    decimal_parts(value).is_some_and(|(whole, fraction)| {
        whole.chars().any(|ch| ch != '0')
            || fraction.is_some_and(|fraction| fraction.chars().any(|ch| ch != '0'))
    })
}

fn nonnegative_decimal(value: &str) -> bool {
    decimal_parts(value).is_some()
}

fn rate_below_one(value: &str) -> bool {
    decimal_parts(value).is_some_and(|(whole, _)| whole.chars().all(|ch| ch == '0'))
}

/// Plan the current and next quarterly contracts.
pub fn plan_quarters(listing: &DeliveryListingSpec, context: &PlanContext<'_>) -> DeliveryPlan {
    let mut conflicts = Vec::new();
    let mut plan = DeliveryPlan {
        generated_at_ms: context.now_ms,
        service: context.service.to_string(),
        asset: context.asset.to_string(),
        current: None,
        next: None,
        next_rollover_at_ms: 0,
        conflicts: Vec::new(),
    };
    if !listing.enabled {
        plan.conflicts.push(conflict(
            "listing_disabled",
            "spec.listing.enabled is false",
        ));
        return plan;
    }
    let asset = context.asset.trim();
    if asset.is_empty() {
        fail(
            &mut conflicts,
            "asset_required",
            "spec.asset is required".to_string(),
        );
    }
    if listing.placement.shard.trim().is_empty() {
        fail(
            &mut conflicts,
            "listing_shard_required",
            "listing.placement.shard is required when the planner is enabled".to_string(),
        );
    }
    if listing.placement.first_contract_id == 0 {
        fail(
            &mut conflicts,
            "listing_first_contract_id_required",
            "listing.placement.firstContractId must be nonzero".to_string(),
        );
    }
    if listing.placement.first_symbol_id == 0 {
        fail(
            &mut conflicts,
            "listing_first_symbol_id_required",
            "listing.placement.firstSymbolId must be nonzero".to_string(),
        );
    }
    if listing.placement.epoch_year == 0 {
        fail(
            &mut conflicts,
            "listing_epoch_year_required",
            "listing.placement.epochYear must be nonzero".to_string(),
        );
    }
    let (hour, minute) = match parse_hhmm(&listing.expiry_time_utc) {
        Ok(parsed) => parsed,
        Err(message) => {
            fail(&mut conflicts, "invalid_expiry_time", message);
            (8, 0)
        }
    };
    if listing.quarter_months.is_empty()
        || !listing
            .quarter_months
            .iter()
            .all(|month| (1..=12).contains(month))
    {
        fail(
            &mut conflicts,
            "invalid_quarter_months",
            "quarterMonths must be a non-empty subset of 1..=12".to_string(),
        );
    }
    if !listing.expiry_weekday.trim().eq_ignore_ascii_case("friday") {
        fail(
            &mut conflicts,
            "unsupported_expiry_weekday",
            "expiryWeekday must be friday".to_string(),
        );
    }
    if listing.listing_delay_after_settlement_ms > 30 * 86_400_000 {
        fail(
            &mut conflicts,
            "invalid_listing_delay",
            "listingDelayAfterSettlementMs must be at most 30 days".to_string(),
        );
    }
    let contract = &listing.contract;
    if !positive_decimal(&contract.multiplier)
        || !positive_decimal(&contract.price_tick)
        || !positive_decimal(&contract.qty_step)
        || !positive_decimal(&contract.min_order)
        || !positive_decimal(&contract.max_order)
        || !positive_decimal(&contract.max_position)
        || contract.max_leverage == 0
        || contract.price_band_bps == 0
        || contract.insurance_pool == 0
        || contract.cutoff_before_expiry_ms == 0
        || contract.cutoff_before_expiry_ms >= 86_400_000
        || contract.settlement_window_ms == 0
        || contract.min_settlement_samples == 0
        || u64::from(contract.min_settlement_samples) > contract.settlement_window_ms / 1_000
        || contract.max_mark_age_ms == 0
        || contract.max_mark_deviation_bps == 0
        || contract.base_decimals > 18
        || contract.quote_decimals > 18
    {
        fail(
            &mut conflicts,
            "invalid_contract_template",
            "listing.contract has invalid bounds/decimals".to_string(),
        );
    }
    for (field, value) in [
        ("makerFee", contract.maker_fee.as_str()),
        ("takerFee", contract.taker_fee.as_str()),
        ("liquidationFee", contract.liquidation_fee.as_str()),
        ("maintenanceMargin", contract.maintenance_margin.as_str()),
    ] {
        if !rate_below_one(value) {
            fail(
                &mut conflicts,
                "invalid_contract_template",
                format!("listing.contract.{field} must be a decimal in [0, 1)"),
            );
        }
    }
    if !nonnegative_decimal(&contract.maintenance_amount) {
        fail(
            &mut conflicts,
            "invalid_contract_template",
            "listing.contract.maintenanceAmount must be non-negative".to_string(),
        );
    }
    if let Some(fee) = contract.settlement_fee.as_deref()
        && !rate_below_one(fee)
    {
        fail(
            &mut conflicts,
            "invalid_contract_template",
            "listing.contract.settlementFee must be a decimal in [0, 1)".to_string(),
        );
    }
    for tier in &contract.margin_tiers {
        if !positive_decimal(&tier.max_notional_base)
            || tier.max_leverage == 0
            || !rate_below_one(&tier.maintenance_margin_rate)
            || !nonnegative_decimal(&tier.maintenance_amount_base)
        {
            fail(
                &mut conflicts,
                "invalid_contract_template",
                "listing.contract.marginTiers are invalid".to_string(),
            );
            break;
        }
    }
    if contract
        .mark
        .mock_index
        .as_deref()
        .map(str::trim)
        .is_some_and(|mock| !mock.is_empty() && !positive_decimal(mock))
    {
        fail(
            &mut conflicts,
            "invalid_contract_template",
            "listing.contract.mark.mockIndex must be a positive decimal".to_string(),
        );
    }
    if !conflicts.is_empty() {
        plan.conflicts = conflicts;
        return plan;
    }

    let now_days = (context.now_ms / 86_400_000) as i64;
    let (now_year, _, _) = civil_from_days(now_days);
    let mut dates: Vec<(u64, i32, u32, u64)> = Vec::new();
    for year in (now_year - 1)..=(now_year + 2) {
        for month in &listing.quarter_months {
            let day = last_weekday_of_month(year, *month, 4);
            let expiry_ts = (days_from_civil(year, *month, day) * MS_PER_DAY
                + i64::from(hour) * MS_PER_HOUR
                + i64::from(minute) * MS_PER_MINUTE) as u64;
            let rollover_at = expiry_ts
                .saturating_add(contract.settlement_delay_ms)
                .saturating_add(listing.listing_delay_after_settlement_ms);
            if rollover_at > context.now_ms {
                dates.push((expiry_ts, year, *month, rollover_at));
            }
        }
    }
    dates.sort_by_key(|entry| entry.0);
    if dates.len() < 2 {
        plan.conflicts.push(conflict(
            "insufficient_calendar",
            "quarterMonths produced fewer than two future expiries".to_string(),
        ));
        return plan;
    }
    let epoch_year = listing.placement.epoch_year as i32;
    let capacity = context.shard_capacity.unwrap_or(u32::from(u16::MAX));
    let mut occupied: BTreeMap<u16, String> = context.existing_slots.iter().cloned().collect();
    let existing_by_symbol: BTreeMap<&str, u16> = context
        .existing_slots
        .iter()
        .map(|(slot, symbol)| (symbol.as_str(), *slot))
        .collect();
    let mut planned = Vec::new();
    for (expiry_ts, year, month, rollover_at) in dates {
        if planned.len() >= 2 {
            break;
        }
        let quarter_index = (month - 1) / 3;
        if year < epoch_year {
            fail(
                &mut conflicts,
                "listing_epoch_year",
                format!("contract year {year} precedes placement.epochYear {epoch_year}"),
            );
            continue;
        }
        let quarter_offset = (year - epoch_year) as u64 * 4 + u64::from(quarter_index);
        let contract_id64 =
            u64::from(listing.placement.first_contract_id).saturating_add(quarter_offset);
        let symbol_id64 =
            u64::from(listing.placement.first_symbol_id).saturating_add(quarter_offset);
        if contract_id64 > u64::from(u32::MAX) || symbol_id64 > u64::from(u32::MAX) {
            fail(
                &mut conflicts,
                "contract_id_overflow",
                "planned contract or symbol id exceeds u32".to_string(),
            );
            continue;
        }
        let contract_id = contract_id64 as u32;
        let symbol_id = symbol_id64 as u32;
        let slug = format!(
            "{}{}-{}",
            asset.to_ascii_lowercase(),
            "usd",
            yymmdd(expiry_ts)
        );
        // Administratively retired ids/slugs are never re-listed; skip them
        // before assigning current/next labels or consuming a shard slot.
        if context.retired_contracts.contains(&contract_id)
            || context.retired_symbols.contains(&slug)
        {
            continue;
        }
        let planned_index = planned.len();
        let contract_type = if planned_index == 0 {
            DeliveryContractType::CurrentQuarter
        } else {
            DeliveryContractType::NextQuarter
        };
        let display_alias = if planned_index == 0 {
            format!("{}USD_QUARTER", asset.to_ascii_uppercase())
        } else {
            format!("{}USD_NEXT_QUARTER", asset.to_ascii_uppercase())
        };
        let family = delivery_display_symbol(asset, "USD", expiry_ts);
        let existing = context.existing_symbols.contains(&slug);
        let slot = match existing_by_symbol.get(slug.as_str()) {
            Some(slot) => *slot,
            None => {
                let Some(slot) = (0..capacity)
                    .map(|slot| slot as u16)
                    .find(|slot| !occupied.contains_key(slot))
                else {
                    fail(
                        &mut conflicts,
                        "capacity_exceeded",
                        format!(
                            "placement shard has {capacity} children per pod; {slug} needs a free slot"
                        ),
                    );
                    continue;
                };
                occupied.insert(slot, slug.clone());
                slot
            }
        };
        let http_port = context
            .http_base_port
            .map(|base| u32::from(base) + u32::from(slot))
            .filter(|port| *port <= u32::from(u16::MAX))
            .map_or(0, |port| port as u16);
        if context.http_base_port.is_some() && http_port == 0 {
            fail(
                &mut conflicts,
                "port_overflow",
                format!("{slug} http port exceeds u16"),
            );
            continue;
        }
        let spec = DeliveryContractSpec {
            symbol: slug,
            target: u64::from(contract_id),
            contract: contract_id,
            engine_id: None,
            contract_type,
            display_alias: Some(display_alias),
            multiplier: contract.multiplier.clone(),
            price_tick: contract.price_tick.clone(),
            qty_step: contract.qty_step.clone(),
            min_order: contract.min_order.clone(),
            max_order: contract.max_order.clone(),
            max_position: contract.max_position.clone(),
            max_leverage: contract.max_leverage,
            maker_fee: contract.maker_fee.clone(),
            taker_fee: contract.taker_fee.clone(),
            settlement_fee: contract.settlement_fee.clone(),
            liquidation_fee: contract.liquidation_fee.clone(),
            maintenance_margin: contract.maintenance_margin.clone(),
            maintenance_amount: contract.maintenance_amount.clone(),
            margin_tiers: contract
                .margin_tiers
                .iter()
                .map(|tier| DeliveryMarginTierSpec {
                    max_notional_base: tier.max_notional_base.clone(),
                    max_leverage: tier.max_leverage,
                    maintenance_margin_rate: tier.maintenance_margin_rate.clone(),
                    maintenance_amount_base: tier.maintenance_amount_base.clone(),
                })
                .collect(),
            price_band_bps: contract.price_band_bps,
            insurance_pool: contract.insurance_pool,
            expiry_ts,
            last_trade_ts: expiry_ts,
            settlement_ts: expiry_ts.saturating_add(contract.settlement_delay_ms),
            cutoff_before_expiry_ms: contract.cutoff_before_expiry_ms,
            settlement_window_ms: contract.settlement_window_ms,
            min_settlement_samples: contract.min_settlement_samples,
            settlement_sources: contract.settlement_sources.clone(),
            delist_after_ms: contract.delist_after_ms,
            status: crate::model::DeliveryContractStatus::Trading,
            max_mark_age_ms: contract.max_mark_age_ms,
            max_mark_deviation_bps: contract.max_mark_deviation_bps,
            mark: DeliveryMarkConfig {
                live: contract.mark.live,
                mock_index: contract.mark.mock_index.clone(),
            },
            admin_close: false,
            admin_close_price: String::new(),
        };
        planned.push((
            PlannedDeliveryContract {
                contract: spec,
                symbol_id,
                family,
                slot,
                http_port,
                existing,
            },
            rollover_at,
        ));
    }
    if conflicts.is_empty() && planned.len() == 2 {
        plan.next_rollover_at_ms = planned[0].1;
        let mut iter = planned.into_iter().map(|(item, _)| item);
        plan.current = iter.next();
        plan.next = iter.next();
    }
    plan.conflicts = conflicts;
    plan
}

/// Resolve the concrete asset ids used by a planned TradingSymbol.
pub fn planned_symbol_assets(listing: &DeliveryListingSpec, asset: &str) -> (AssetId, AssetId) {
    (
        AssetId {
            code: asset.trim().to_ascii_uppercase(),
            class: AssetClass::Crypto,
            decimals: listing.contract.base_decimals,
        },
        AssetId {
            code: "USD".to_string(),
            class: AssetClass::Fiat,
            decimals: listing.contract.quote_decimals,
        },
    )
}

/// Validate listing fields that do not depend on a catalog.
pub fn validate_listing(listing: &DeliveryListingSpec) -> Result<(), String> {
    let now_ms = crate::store::now_epoch().saturating_mul(1_000);
    let retired_contracts = BTreeSet::new();
    let retired_symbols = BTreeSet::new();
    let plan = plan_quarters(
        listing,
        &PlanContext {
            now_ms,
            service: "validation",
            asset: "BTC",
            existing_slots: &[],
            existing_symbols: &BTreeSet::new(),
            shard_capacity: None,
            http_base_port: None,
            retired_contracts: &retired_contracts,
            retired_symbols: &retired_symbols,
        },
    );
    if plan.conflicts.is_empty() {
        Ok(())
    } else {
        Err(plan
            .conflicts
            .iter()
            .map(|conflict| format!("{}: {}", conflict.code, conflict.message))
            .collect::<Vec<_>>()
            .join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DeliveryListingContract;
    use crate::model::DeliveryListingPlacement;
    use crate::model::DeliveryListingSpec;

    fn listing() -> DeliveryListingSpec {
        DeliveryListingSpec {
            enabled: true,
            placement: DeliveryListingPlacement {
                shard: "quick-delivery".to_string(),
                first_contract_id: 1,
                first_symbol_id: 101,
                epoch_year: 2026,
            },
            dry_run: false,
            contract: DeliveryListingContract {
                mark: DeliveryMarkConfig {
                    live: true,
                    mock_index: Some("60000".to_string()),
                },
                ..DeliveryListingContract::default()
            },
            ..DeliveryListingSpec::default()
        }
    }

    static EMPTY_RETIRED_IDS: std::sync::LazyLock<BTreeSet<u32>> =
        std::sync::LazyLock::new(BTreeSet::new);
    static EMPTY_RETIRED_SYMBOLS: std::sync::LazyLock<BTreeSet<String>> =
        std::sync::LazyLock::new(BTreeSet::new);

    fn context<'a>(
        now_ms: u64,
        existing_slots: &'a [(u16, String)],
        existing_symbols: &'a BTreeSet<String>,
    ) -> PlanContext<'a> {
        PlanContext {
            now_ms,
            service: "delivery-btc",
            asset: "BTC",
            existing_slots,
            existing_symbols,
            shard_capacity: Some(4),
            http_base_port: Some(21301),
            retired_contracts: &EMPTY_RETIRED_IDS,
            retired_symbols: &EMPTY_RETIRED_SYMBOLS,
        }
    }

    #[test]
    fn plans_current_and_next_quarter_deterministically() {
        let empty_slots: Vec<(u16, String)> = Vec::new();
        let empty_symbols = BTreeSet::new();
        // 2026-12-22 12:00 UTC
        let now = 1_798_142_400_000u64;
        let plan = plan_quarters(&listing(), &context(now, &empty_slots, &empty_symbols));
        assert!(plan.conflicts.is_empty(), "{:?}", plan.conflicts);
        let current = plan.current.expect("current");
        let next = plan.next.expect("next");
        assert_eq!(current.contract.contract, 4);
        assert_eq!(current.symbol_id, 104);
        assert_eq!(current.contract.symbol, "btcusd-261225");
        assert_eq!(current.contract.expiry_ts, 1_798_185_600_000);
        assert_eq!(current.contract.settlement_ts, 1_798_185_605_000);
        assert_eq!(
            current.contract.contract_type,
            DeliveryContractType::CurrentQuarter
        );
        assert_eq!(
            current.contract.display_alias.as_deref(),
            Some("BTCUSD_QUARTER")
        );
        assert_eq!(current.family, "BTC-USD-261225");
        assert_eq!(current.slot, 0);
        assert_eq!(current.http_port, 21301);
        assert_eq!(next.contract.contract, 5);
        assert_eq!(next.symbol_id, 105);
        assert_eq!(next.contract.symbol, "btcusd-270326");
        assert_eq!(next.contract.expiry_ts, 1_806_048_000_000);
        assert_eq!(
            next.contract.contract_type,
            DeliveryContractType::NextQuarter
        );
        assert_eq!(
            next.contract.display_alias.as_deref(),
            Some("BTCUSD_NEXT_QUARTER")
        );
        assert_eq!(next.slot, 1);
        assert_eq!(next.http_port, 21302);
        assert_eq!(plan.next_rollover_at_ms, 1_798_189_205_000);
    }

    #[test]
    fn rollover_promotes_next_and_lists_a_new_next() {
        let empty_slots: Vec<(u16, String)> = Vec::new();
        let empty_symbols = BTreeSet::new();
        let before = plan_quarters(
            &listing(),
            &context(1_798_189_204_999, &empty_slots, &empty_symbols),
        );
        assert_eq!(
            before
                .current
                .as_ref()
                .map(|contract| contract.contract.contract),
            Some(4)
        );
        assert_eq!(
            before
                .next
                .as_ref()
                .map(|contract| contract.contract.contract),
            Some(5)
        );
        let after = plan_quarters(
            &listing(),
            &context(1_798_189_205_000, &empty_slots, &empty_symbols),
        );
        let current = after.current.expect("current");
        let next = after.next.expect("next");
        assert_eq!(current.contract.contract, 5);
        assert_eq!(current.contract.symbol, "btcusd-270326");
        assert_eq!(current.contract.expiry_ts, 1_806_048_000_000);
        assert_eq!(
            current.contract.contract_type,
            DeliveryContractType::CurrentQuarter
        );
        assert_eq!(
            current.contract.display_alias.as_deref(),
            Some("BTCUSD_QUARTER")
        );
        assert_eq!(next.contract.contract, 6);
        assert_eq!(next.contract.symbol, "btcusd-270625");
        assert_eq!(next.contract.expiry_ts, 1_813_910_400_000);
        assert_eq!(
            next.contract.contract_type,
            DeliveryContractType::NextQuarter
        );
        assert_eq!(
            next.contract.display_alias.as_deref(),
            Some("BTCUSD_NEXT_QUARTER")
        );
    }

    #[test]
    fn reuses_existing_slot_and_probes_around_occupied_slots() {
        let slots = vec![
            (0u16, "other".to_string()),
            (1u16, "btcusd-261225".to_string()),
        ];
        let symbols = BTreeSet::from(["btcusd-261225".to_string()]);
        let plan = plan_quarters(&listing(), &context(1_798_142_400_000, &slots, &symbols));
        assert!(plan.conflicts.is_empty(), "{:?}", plan.conflicts);
        let current = plan.current.expect("current");
        let next = plan.next.expect("next");
        assert!(current.existing);
        assert_eq!(current.slot, 1);
        assert!(!next.existing);
        assert_eq!(next.slot, 2);
        assert_eq!(next.http_port, 21303);
    }

    #[test]
    fn rejects_bad_listing_configuration() {
        let empty_slots: Vec<(u16, String)> = Vec::new();
        let empty_symbols = BTreeSet::new();
        let mut bad = listing();
        bad.expiry_weekday = "monday".to_string();
        let plan = plan_quarters(
            &bad,
            &context(1_798_142_400_000, &empty_slots, &empty_symbols),
        );
        assert!(
            plan.conflicts
                .iter()
                .any(|conflict| conflict.code == "unsupported_expiry_weekday")
        );

        let mut bad = listing();
        bad.quarter_months.clear();
        let plan = plan_quarters(
            &bad,
            &context(1_798_142_400_000, &empty_slots, &empty_symbols),
        );
        assert!(
            plan.conflicts
                .iter()
                .any(|conflict| conflict.code == "invalid_quarter_months")
        );

        let mut bad = listing();
        bad.contract.price_tick = "0".to_string();
        let plan = plan_quarters(
            &bad,
            &context(1_798_142_400_000, &empty_slots, &empty_symbols),
        );
        assert!(
            plan.conflicts
                .iter()
                .any(|conflict| conflict.code == "invalid_contract_template")
        );

        let mut bad = listing();
        bad.placement.epoch_year = 2027;
        let plan = plan_quarters(
            &bad,
            &context(1_798_142_400_000, &empty_slots, &empty_symbols),
        );
        assert!(
            plan.conflicts
                .iter()
                .any(|conflict| conflict.code == "listing_epoch_year")
        );

        let mut bad = listing();
        bad.enabled = false;
        let plan = plan_quarters(
            &bad,
            &context(1_798_142_400_000, &empty_slots, &empty_symbols),
        );
        assert_eq!("listing_disabled", plan.conflicts[0].code);
    }
}
