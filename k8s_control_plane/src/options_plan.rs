//! Pure daily options chain planner (no Kubernetes writes).
//!
//! The planner resolves the next live expiry dates from the schedule
//! timezone, builds the strike ladder, derives deterministic contract ids and
//! reports conflicts against the existing catalog. `plan` is pure: the
//! read-only manager endpoint and the operator's D1 actuation both call it.
//!
//! Time handling is deliberately self-contained. The supported zones are
//! `UTC` and `America/New_York`; US Eastern DST follows the current federal
//! rule (second Sunday of March to first Sunday of November), which is enough
//! for the US equity sessions this planner targets. Session times (09:30 and
//! 16:00) are never inside the ambiguous 02:00–03:00 transition window.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use serde::Deserialize;
use serde::Serialize;

use crate::model::OptionContractBinding;
use crate::model::OptionListingSpec;

const MS_PER_DAY: i64 = 86_400_000;
const HOUR_MS: i64 = 3_600_000;
/// Hard caps keep a malformed CR or preview query from turning the pure
/// planner into a multi-billion-iteration loop.
const MAX_LADDER_SIDE: u32 = 2048;
const MAX_LIVE_EXPIRIES: u32 = 32;
const MAX_LEAD_TRADING_DAYS: u32 = 60;
const MAX_UNDERLYING_LEN: usize = 32;

/// One planned contract. `contract`, `target` and `symbol_id` are the same
/// value by construction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedContract {
    pub series: String,
    pub symbol: String,
    pub strike: String,
    pub right: String,
    pub contract: u32,
    pub target: u64,
    pub symbol_id: u32,
    /// Deterministic supervisor slot within the placement shard.
    pub slot: u16,
    /// Engine HTTP port (`httpBasePort + slot`); 0 when the shard has no base.
    pub http_port: u16,
    /// The series already exists in the catalog with this deterministic name.
    pub existing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedExpiry {
    /// Exchange trading date, `YYYY-MM-DD`.
    pub date: String,
    /// `OptionExpiry`/date name, e.g. `qqq-261214`.
    pub expiry: String,
    pub open_ts: u64,
    pub last_trade_ts: u64,
    pub expiry_ts: u64,
    pub settlement_ts: u64,
    /// When this date is due to be listed.
    pub listing_at_ms: u64,
    /// The listing time has passed and the session has not.
    pub due: bool,
    pub contracts: Vec<PlannedContract>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanConflict {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChainCapacity {
    pub shard: String,
    pub max_processes_per_pod: u32,
    pub live_contracts: u32,
    pub planned_contracts: u32,
    pub remaining: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChainPlan {
    pub generated_at_ms: u64,
    pub underlying: String,
    pub timezone: String,
    pub next_listing_at_ms: u64,
    pub expiries: Vec<PlannedExpiry>,
    pub conflicts: Vec<PlanConflict>,
    pub capacity: Option<ChainCapacity>,
}

/// Inputs the operator/endpoint already has. Everything is read-only.
pub struct PlanContext<'a> {
    pub now_ms: u64,
    /// Lowercase `OptionUnderlying.name` (for example `qqq`).
    pub underlying: &'a str,
    /// Anchor price for the strike ladder. `None` means the configured
    /// `fixedAnchor` (when `strike.anchor = fixed`), otherwise the plan reports
    /// `anchor_missing`.
    pub anchor: Option<&'a str>,
    /// Existing bindings on `OptionLedgerService.spec.contracts`.
    pub bindings: &'a [OptionContractBinding],
    /// Existing `OptionSeries` names in the catalog.
    pub existing_series: &'a BTreeSet<String>,
    /// `SymbolShard.spec.packing.maxProcessesPerPod` when the shard exists.
    pub shard_capacity: Option<u32>,
    /// `SymbolShard.spec.network.httpBasePort` when the shard exists.
    pub http_base_port: Option<u16>,
    /// Occupied `(slot, series)` pairs in the placement shard.
    pub existing_slots: &'a [(u16, String)],
}

fn conflict(code: &str, message: impl Into<String>) -> PlanConflict {
    PlanConflict {
        code: code.to_string(),
        message: message.into(),
    }
}

/// Plan the next live dates, strikes and ids without writing anything.
pub fn plan_chain(listing: &OptionListingSpec, context: &PlanContext<'_>) -> ChainPlan {
    let mut conflicts = Vec::new();
    let mut plan = ChainPlan {
        generated_at_ms: context.now_ms,
        underlying: context.underlying.to_string(),
        timezone: listing.timezone.clone(),
        next_listing_at_ms: 0,
        expiries: Vec::new(),
        conflicts: Vec::new(),
        capacity: None,
    };
    if !listing.enabled {
        conflicts.push(conflict(
            "listing_disabled",
            "spec.listing.enabled is false",
        ));
        plan.conflicts = conflicts;
        return plan;
    }
    let cadence = match parse_cadence(listing) {
        Ok(cadence) => cadence,
        Err(conflict) => {
            conflicts.push(conflict);
            plan.conflicts = conflicts;
            return plan;
        }
    };
    let Some(zone) = Zone::parse(&listing.timezone) else {
        conflicts.push(conflict(
            "unsupported_timezone",
            format!(
                "timezone {:?} is not supported; use UTC or America/New_York",
                listing.timezone
            ),
        ));
        plan.conflicts = conflicts;
        return plan;
    };
    if context.underlying.trim().is_empty() {
        conflicts.push(conflict(
            "underlying_required",
            "listing.underlying (or the ?underlying= query) is required",
        ));
        plan.conflicts = conflicts;
        return plan;
    }
    if !valid_underlying(context.underlying) {
        conflicts.push(conflict(
            "invalid_underlying",
            format!(
                "underlying {:?} must be a 1..={MAX_UNDERLYING_LEN}-character DNS label",
                context.underlying
            ),
        ));
        plan.conflicts = conflicts;
        return plan;
    }
    let placement = &listing.placement;
    if placement.first_contract_id == 0 {
        conflicts.push(conflict(
            "first_contract_id_required",
            "listing.placement.firstContractId must be a nonzero per-underlying base",
        ));
    }
    if placement.contract_id_block < 2 {
        conflicts.push(conflict(
            "invalid_contract_id_block",
            "listing.placement.contractIdBlock must be at least 2",
        ));
    }
    let session = &listing.session;
    let (Ok(open_gate), Ok(close_seconds)) = (
        parse_open_hhmm(&session.open_time),
        parse_hhmm(&session.expiry_time),
    ) else {
        conflicts.push(conflict(
            "invalid_session_time",
            "session openTime must be empty (no pre-open gate) or HH:MM; expiryTime must be HH:MM",
        ));
        plan.conflicts = conflicts;
        return plan;
    };
    if let Some(open_seconds) = open_gate
        && close_seconds <= open_seconds
    {
        conflicts.push(conflict(
            "invalid_session_window",
            "session expiryTime must be after openTime",
        ));
    }
    if session.live_expiries == 0 || session.live_expiries > MAX_LIVE_EXPIRIES {
        conflicts.push(conflict(
            "invalid_live_expiries",
            format!(
                "session.liveExpiries must be 1..={MAX_LIVE_EXPIRIES}, got {}",
                session.live_expiries
            ),
        ));
    }
    if session.listing_lead_trading_days > MAX_LEAD_TRADING_DAYS {
        conflicts.push(conflict(
            "invalid_listing_lead",
            format!(
                "session.listingLeadTradingDays must be 0..={MAX_LEAD_TRADING_DAYS}, got {}",
                session.listing_lead_trading_days
            ),
        ));
    }
    let calendar = match Calendar::parse(&listing.calendar) {
        Ok(calendar) => calendar,
        Err(message) => {
            conflicts.push(conflict("invalid_calendar", message));
            plan.conflicts = conflicts;
            return plan;
        }
    };
    if !conflicts.is_empty() {
        plan.conflicts = conflicts;
        return plan;
    }

    let retired: BTreeSet<&str> = listing.retired_dates.iter().map(String::as_str).collect();
    let open_seconds = open_gate.unwrap_or(0);
    let dates = live_dates(
        &calendar,
        zone,
        context.now_ms,
        close_seconds,
        session,
        cadence,
        &retired,
    );
    let anchor = context
        .anchor
        .filter(|anchor| !anchor.trim().is_empty())
        .or_else(|| {
            (listing.strike.anchor.eq_ignore_ascii_case("fixed")
                && !listing.strike.fixed_anchor.trim().is_empty())
            .then_some(listing.strike.fixed_anchor.as_str())
        });
    let ladder = anchor.map(|anchor| {
        strike_ladder(
            anchor,
            &listing.strike.spacing,
            listing.strike.each_side,
            listing.strike.min_strikes,
            listing.strike.max_strikes,
            placement.contract_id_block,
        )
        .map_err(|(code, message)| conflict(code, message))
    });
    let ladder = match ladder {
        Some(Ok(ladder)) => Some(ladder),
        Some(Err(conflict)) => {
            conflicts.push(conflict);
            None
        }
        None => {
            conflicts.push(conflict(
                "anchor_missing",
                "no live/previous-close anchor was supplied; pass ?anchor=<price> or configure strike.fixedAnchor",
            ));
            None
        }
    };

    let mut planned = 0u32;
    // Slots assigned in this planning pass. `existing_slots` only covers the
    // catalog, so a new date's contracts must also avoid each other.
    let mut planned_slots: BTreeSet<u32> = BTreeSet::new();
    for date in dates {
        let (year, month, day) = date;
        let day_index = days_from_civil(year, month, day);
        let close_seconds = calendar.close_seconds(day_index, close_seconds);
        let expiry_ts = wall_ms(year, month, day, close_seconds, zone);
        let last_trade_ts = expiry_ts;
        let settlement_ts = expiry_ts.saturating_add(session.settlement_delay_ms);
        // An empty `session.openTime` omits the pre-open gate: contracts are
        // trading as soon as the operator lists/materializes the date. A
        // configured wall time gates until that time on the expiry date.
        let session_open_ts = wall_ms(year, month, day, open_seconds, zone);
        let open_ts = if open_gate.is_some() {
            session_open_ts
        } else {
            0
        };
        let listing_at = listing_time(
            &calendar,
            zone,
            year,
            month,
            day,
            session,
            session_open_ts,
            close_seconds,
        );
        let expiry = format!(
            "{}-{:02}{:02}{:02}",
            context.underlying.to_ascii_lowercase(),
            year.rem_euclid(100),
            month,
            day
        );
        let mut expiry_plan = PlannedExpiry {
            date: format!("{year:04}-{month:02}-{day:02}"),
            expiry,
            open_ts,
            last_trade_ts,
            expiry_ts,
            settlement_ts,
            listing_at_ms: listing_at,
            due: listing_at <= context.now_ms && last_trade_ts > context.now_ms,
            contracts: Vec::new(),
        };
        if last_trade_ts <= context.now_ms {
            // A stale date is never newly listed.
            continue;
        }
        // A daily chain is centered on the live index when it is created, then
        // frozen. Re-centering an already-bound date would shift contract ids
        // relative to strikes and collide with the ledger. Only a consistent
        // generated binding (target == contract) freezes the date; malformed
        // bindings still go through conflict detection below.
        if context.bindings.iter().any(|binding| {
            u64::from(binding.contract) == binding.target
                && binding
                    .series
                    .starts_with(&format!("{}-", expiry_plan.expiry))
        }) {
            plan.expiries.push(expiry_plan);
            continue;
        }
        if let Some(ladder) = &ladder {
            let contracts_per_date = (ladder.len() * 2) as u32;
            let ring = if session.live_expiries == 0 {
                0
            } else {
                (day_index.max(0) as u64 % u64::from(session.live_expiries)) as u32
            };
            let base = u64::from(placement.first_contract_id)
                .saturating_add((day_index.max(0) as u64) * u64::from(placement.contract_id_block));
            let block_end = base.saturating_add(u64::from(placement.contract_id_block) - 1);
            if base > u64::from(u32::MAX) || block_end > u64::from(u32::MAX) {
                conflicts.push(conflict(
                    "contract_id_overflow",
                    format!(
                        "date {} base id {base} with block {} exceeds u32",
                        expiry_plan.date, placement.contract_id_block
                    ),
                ));
                plan.expiries.push(expiry_plan);
                continue;
            }
            let mut manual_date = false;
            'contracts: for (strike_index, strike) in ladder.iter().enumerate() {
                for (right_bit, right) in [(0u32, "call"), (1u32, "put")] {
                    let id = base + (strike_index as u64) * 2 + u64::from(right_bit);
                    if id > u64::from(u32::MAX) {
                        conflicts.push(conflict(
                            "contract_id_overflow",
                            format!("contract id {id} exceeds u32"),
                        ));
                        continue;
                    }
                    let contract = id as u32;
                    let series = format!("{}-{}-{}", expiry_plan.expiry, strike.0, &right[..1]);
                    let existing = context.existing_series.contains(&series);
                    // A manual/static chain with the same date and strike wins
                    // over the daily planner. Recreating the series would
                    // collide with its existing binding, so skip the whole
                    // date instead of reporting a conflict.
                    if existing
                        && context
                            .bindings
                            .iter()
                            .any(|binding| binding.series == series && binding.contract != contract)
                    {
                        expiry_plan.contracts.clear();
                        manual_date = true;
                        break 'contracts;
                    }
                    // Keep an existing series' slot so a reconcile never
                    // rewrites a live deployment. New contracts start at the
                    // deterministic date-ring slot and probe upward past any
                    // occupied slot (for example a shard's static contracts),
                    // so a daily date can be added to a populated shard.
                    let mut slot =
                        ring * contracts_per_date + (strike_index as u32) * 2 + right_bit;
                    if existing
                        && let Some((existing_slot, _)) = context
                            .existing_slots
                            .iter()
                            .find(|(_, existing_series)| existing_series == &series)
                    {
                        slot = u32::from(*existing_slot);
                    } else if !existing {
                        let taken: BTreeSet<u32> = context
                            .existing_slots
                            .iter()
                            .filter(|(_, existing_series)| existing_series != &series)
                            .map(|(existing_slot, _)| u32::from(*existing_slot))
                            .chain(planned_slots.iter().copied())
                            .collect();
                        let capacity = context.shard_capacity.unwrap_or(u32::from(u16::MAX));
                        while slot < capacity && taken.contains(&slot) {
                            slot += 1;
                        }
                    }
                    planned_slots.insert(slot);
                    let http_port = context
                        .http_base_port
                        .map(|base| u32::from(base) + slot)
                        .filter(|port| *port <= u32::from(u16::MAX))
                        .map_or(0, |port| port as u16);
                    if !existing && slot > u32::from(u16::MAX) {
                        conflicts.push(conflict(
                            "slot_overflow",
                            format!("{series} slot {slot} exceeds u16"),
                        ));
                    } else if !existing
                        && let Some(capacity) = context.shard_capacity
                        && slot >= capacity
                    {
                        conflicts.push(conflict(
                            "capacity_exceeded",
                            format!(
                                "shard {} has {capacity} children per pod; {series} needs slot {slot}",
                                placement.shard
                            ),
                        ));
                    }
                    if !existing
                        && slot <= u32::from(u16::MAX)
                        && let Some((_, occupied)) = context
                            .existing_slots
                            .iter()
                            .find(|(existing_slot, _)| u32::from(*existing_slot) == slot)
                        && occupied != &series
                    {
                        conflicts.push(conflict(
                            "slot_conflict",
                            format!(
                                "{series} slot {slot} is occupied by {occupied} in shard {}",
                                placement.shard
                            ),
                        ));
                    }
                    if !existing && context.http_base_port.is_some() && http_port == 0 {
                        conflicts.push(conflict(
                            "port_overflow",
                            format!("{series} http port exceeds u16"),
                        ));
                    }
                    let planned_contract = PlannedContract {
                        series: series.clone(),
                        symbol: series.clone(),
                        strike: strike.0.clone(),
                        right: right.to_string(),
                        contract,
                        target: id,
                        symbol_id: contract,
                        slot: slot as u16,
                        http_port,
                        existing,
                    };
                    if let Some(binding) = context.bindings.iter().find(|binding| {
                        binding.contract == contract
                            || binding.target == id
                            || binding.series == series
                    }) && (binding.contract != contract
                        || binding.target != id
                        || binding.series != series)
                    {
                        conflicts.push(conflict(
                            "contract_conflict",
                            format!(
                                "{} collides with existing binding contract={} target={} series={}",
                                series, binding.contract, binding.target, binding.series
                            ),
                        ));
                    }
                    if !planned_contract.existing {
                        planned += 1;
                    }
                    expiry_plan.contracts.push(planned_contract);
                }
            }
            if manual_date {
                plan.expiries.push(expiry_plan);
                continue;
            }
        }
        plan.expiries.push(expiry_plan);
    }

    plan.next_listing_at_ms = next_listing_at(
        &calendar,
        zone,
        context.now_ms,
        session,
        open_seconds,
        close_seconds,
        cadence,
        &retired,
    );
    let capacity = context.shard_capacity.map(|max_processes_per_pod| {
        let live = context.bindings.len() as u32;
        let remaining =
            i64::from(max_processes_per_pod) - i64::from(live) - i64::from(planned);
        if remaining < 0 {
            conflicts.push(conflict(
                "capacity_exceeded",
                format!(
                    "shard {} hosts {max_processes_per_pod} children per pod; {live} live + {planned} planned exceeds it",
                    placement.shard
                ),
            ));
        }
        ChainCapacity {
            shard: placement.shard.clone(),
            max_processes_per_pod,
            live_contracts: live,
            planned_contracts: planned,
            remaining,
        }
    });
    plan.conflicts = conflicts;
    plan.capacity = capacity;
    plan
}

/// Listing cadence selected by `spec.listing.cadence`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cadence {
    Daily,
    /// One expiry per calendar week on `expiry_weekday` (Monday = 0);
    /// non-trading target weekdays roll back to the prior trading day in the
    /// same week.
    Weekly {
        expiry_weekday: u32,
    },
}

fn parse_cadence(listing: &OptionListingSpec) -> Result<Cadence, PlanConflict> {
    if listing.cadence.eq_ignore_ascii_case("daily") {
        return Ok(Cadence::Daily);
    }
    if listing.cadence.eq_ignore_ascii_case("weekly") {
        let Some(weekday) = weekday_index(&listing.expiry_weekday) else {
            return Err(conflict(
                "invalid_expiry_weekday",
                format!(
                    "listing.expiryWeekday {:?} is not a weekday name (use Mon..Fri)",
                    listing.expiry_weekday
                ),
            ));
        };
        if weekday > 4 {
            return Err(conflict(
                "invalid_expiry_weekday",
                format!(
                    "listing.expiryWeekday {:?} must be a trading weekday Mon..Fri",
                    listing.expiry_weekday
                ),
            ));
        }
        return Ok(Cadence::Weekly {
            expiry_weekday: weekday,
        });
    }
    Err(conflict(
        "unsupported_cadence",
        format!(
            "cadence {:?} is not implemented; use daily or weekly",
            listing.cadence
        ),
    ))
}

/// Date suffix (`YYMMDD`) used in generated expiry names and `retiredDates`.
fn expiry_date_suffix(year: i32, month: u32, day: u32) -> String {
    format!("{:02}{:02}{:02}", year.rem_euclid(100), month, day)
}

/// Expiry trading day for the calendar week containing `days`. Weekly
/// holidays roll backward inside the same week (for example Friday -> Thursday);
/// a week with no trading day on or before the target is skipped.
fn weekly_expiry_day(calendar: &Calendar, days: i64, expiry_weekday: u32) -> Option<i64> {
    let week_start = days - i64::from(civil_weekday(days));
    let mut candidate = week_start + i64::from(expiry_weekday);
    loop {
        if calendar.is_trading(candidate) {
            return Some(candidate);
        }
        if candidate <= week_start {
            return None;
        }
        candidate -= 1;
    }
}

/// Resolve the next `liveExpiries` scheduled dates that still have a future
/// session. Retired dates do not consume a live slot, so closing one weekly
/// chain immediately schedules its replacement. The first trading day is
/// today while the close is in the future.
fn live_dates(
    calendar: &Calendar,
    zone: Zone,
    now_ms: u64,
    close_seconds: u32,
    session: &crate::model::OptionListingSession,
    cadence: Cadence,
    retired_dates: &BTreeSet<&str>,
) -> Vec<(i32, u32, u32)> {
    let now_date = local_date(now_ms, zone);
    // Contract-id day zero is 1970-01-01; a preview clock before the epoch
    // must not produce a negative day index.
    let cursor = days_from_civil(now_date.0, now_date.1, now_date.2).max(0);
    let mut dates = Vec::new();
    let push = |dates: &mut Vec<(i32, u32, u32)>, day: i64| {
        let (year, month, day_of_month) = civil_from_days(day);
        if retired_dates.contains(expiry_date_suffix(year, month, day_of_month).as_str()) {
            return;
        }
        let close = wall_ms_for_days(day, calendar.close_seconds(day, close_seconds), zone);
        if close > now_ms {
            dates.push((year, month, day_of_month));
        }
    };
    match cadence {
        Cadence::Daily => {
            let mut day = cursor;
            let today_close = wall_ms(now_date.0, now_date.1, now_date.2, close_seconds, zone);
            if !calendar.is_trading(day) || today_close <= now_ms {
                day = calendar.next_trading(day);
            }
            for _ in 0..3700 {
                if dates.len() >= session.live_expiries as usize {
                    break;
                }
                if calendar.is_trading(day) {
                    push(&mut dates, day);
                }
                day = calendar.next_trading(day);
            }
        }
        Cadence::Weekly { expiry_weekday } => {
            let mut week_start = cursor - i64::from(civil_weekday(cursor));
            for _ in 0..530 {
                if dates.len() >= session.live_expiries as usize {
                    break;
                }
                if let Some(day) = weekly_expiry_day(calendar, week_start, expiry_weekday) {
                    push(&mut dates, day);
                }
                week_start += 7;
            }
        }
    }
    dates
}

/// The listing time for a date. `listingLeadTradingDays = 0` lists at the
/// session open; otherwise the listing follows the close of that many trading
/// days before the date.
#[allow(clippy::too_many_arguments)]
fn listing_time(
    calendar: &Calendar,
    zone: Zone,
    year: i32,
    month: u32,
    day: u32,
    session: &crate::model::OptionListingSession,
    open_ts: u64,
    default_close_seconds: u32,
) -> u64 {
    if session.listing_lead_trading_days == 0 {
        return open_ts.saturating_add(session.listing_delay_ms);
    }
    let mut cursor = days_from_civil(year, month, day);
    for _ in 0..session.listing_lead_trading_days.min(MAX_LEAD_TRADING_DAYS) {
        cursor = calendar.previous_trading(cursor);
    }
    let close_seconds = calendar.close_seconds(cursor, default_close_seconds);
    wall_ms_for_days(cursor, close_seconds, zone).saturating_add(session.listing_delay_ms)
}

/// Next scheduled listing instant for a listing policy. Used by the status
/// projection without resolving the strike anchor (the planner reports it too
/// when a full plan is produced).
pub fn next_listing_at_for(listing: &OptionListingSpec, now_ms: u64) -> u64 {
    let Ok(cadence) = parse_cadence(listing) else {
        return now_ms.saturating_add(MS_PER_DAY as u64);
    };
    let Some(zone) = Zone::parse(&listing.timezone) else {
        return now_ms.saturating_add(MS_PER_DAY as u64);
    };
    let Ok(calendar) = Calendar::parse(&listing.calendar) else {
        return now_ms.saturating_add(MS_PER_DAY as u64);
    };
    let (Ok(open_gate), Ok(close_seconds)) = (
        parse_open_hhmm(&listing.session.open_time),
        parse_hhmm(&listing.session.expiry_time),
    ) else {
        return now_ms.saturating_add(MS_PER_DAY as u64);
    };
    let open_seconds = open_gate.unwrap_or(0);
    let retired: BTreeSet<&str> = listing.retired_dates.iter().map(String::as_str).collect();
    next_listing_at(
        &calendar,
        zone,
        now_ms,
        &listing.session,
        open_seconds,
        close_seconds,
        cadence,
        &retired,
    )
}

#[allow(clippy::too_many_arguments)]
fn next_listing_at(
    calendar: &Calendar,
    zone: Zone,
    now_ms: u64,
    session: &crate::model::OptionListingSession,
    open_seconds: u32,
    close_seconds: u32,
    cadence: Cadence,
    retired_dates: &BTreeSet<&str>,
) -> u64 {
    let now_date = local_date(now_ms, zone);
    let cursor = days_from_civil(now_date.0, now_date.1, now_date.2).max(0);
    let consider = |day: i64| -> Option<u64> {
        let (year, month, day) = civil_from_days(day);
        if retired_dates.contains(expiry_date_suffix(year, month, day).as_str()) {
            return None;
        }
        let open_ts = wall_ms(year, month, day, open_seconds, zone);
        let listing = listing_time(
            calendar,
            zone,
            year,
            month,
            day,
            session,
            open_ts,
            close_seconds,
        );
        (listing > now_ms).then_some(listing)
    };
    match cadence {
        Cadence::Daily => {
            let mut day = cursor;
            let scan = (session.live_expiries.min(MAX_LIVE_EXPIRIES) as usize + 14).min(370);
            for _ in 0..scan {
                if calendar.is_trading(day)
                    && let Some(listing) = consider(day)
                {
                    return listing;
                }
                day = calendar.next_trading(day);
            }
        }
        Cadence::Weekly { expiry_weekday } => {
            let mut week_start = cursor - i64::from(civil_weekday(cursor));
            let scan =
                (session.live_expiries.min(MAX_LIVE_EXPIRIES) as usize + retired_dates.len() + 16)
                    .min(530);
            for _ in 0..scan {
                if let Some(day) = weekly_expiry_day(calendar, week_start, expiry_weekday)
                    && let Some(listing) = consider(day)
                {
                    return listing;
                }
                week_start += 7;
            }
        }
    }
    now_ms.saturating_add(MS_PER_DAY as u64)
}

/// A supported session timezone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Zone {
    Utc,
    NewYork,
}

impl Zone {
    fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "UTC" | "Etc/UTC" | "utc" => Some(Self::Utc),
            "America/New_York" | "US/Eastern" => Some(Self::NewYork),
            _ => None,
        }
    }

    /// UTC offset in milliseconds at an instant.
    fn offset_ms(self, utc_ms: u64) -> i64 {
        self.offset_ms_i64(utc_ms as i64)
    }

    fn offset_ms_i64(self, utc_ms: i64) -> i64 {
        match self {
            Self::Utc => 0,
            Self::NewYork => {
                let days = utc_ms.div_euclid(MS_PER_DAY);
                let (year, _, _) = civil_from_days(days);
                let start = ny_dst_start_ms(year);
                let end = ny_dst_end_ms(year);
                if utc_ms >= start && utc_ms < end {
                    -4 * HOUR_MS
                } else {
                    -5 * HOUR_MS
                }
            }
        }
    }
}

fn civil_weekday(days: i64) -> u32 {
    // 1970-01-01 was Thursday; Monday = 0.
    (days + 3).rem_euclid(7) as u32
}

fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let year = i64::from(year) - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let mp = i64::from((month + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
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
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        (year + i64::from(month <= 2)) as i32,
        month as u32,
        day as u32,
    )
}

/// Local calendar date of a UTC instant in `zone`.
fn local_date(utc_ms: u64, zone: Zone) -> (i32, u32, u32) {
    let local = (utc_ms as i64).saturating_add(zone.offset_ms(utc_ms));
    civil_from_days(local.div_euclid(MS_PER_DAY))
}

/// Convert a wall-clock time on a date to UTC epoch milliseconds.
fn wall_ms(year: i32, month: u32, day: u32, seconds: u32, zone: Zone) -> u64 {
    let naive = days_from_civil(year, month, day) * MS_PER_DAY + i64::from(seconds) * 1000;
    let mut utc = naive - zone.offset_ms_i64(naive);
    utc = naive - zone.offset_ms_i64(utc);
    utc.max(0) as u64
}

fn wall_ms_for_days(days: i64, seconds: u32, zone: Zone) -> u64 {
    let (year, month, day) = civil_from_days(days);
    wall_ms(year, month, day, seconds, zone)
}

fn parse_date(value: &str) -> Option<i64> {
    let mut parts = value.trim().split('-');
    let year: i32 = parts.next()?.parse().ok()?;
    let month: u32 = parts.next()?.parse().ok()?;
    let day: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&month) || day == 0 {
        return None;
    }
    if day > days_in_month(year, month) {
        return None;
    }
    Some(days_from_civil(year, month, day))
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        _ => 0,
    }
}

fn valid_underlying(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    !lower.is_empty()
        && lower.len() <= MAX_UNDERLYING_LEN
        && !lower.starts_with('-')
        && !lower.ends_with('-')
        && lower
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
}

/// `Some(HH:MM)` when the session has a pre-open gate. An empty `openTime`
/// omits the gate and makes newly listed contracts trade immediately.
fn parse_open_hhmm(value: &str) -> Result<Option<u32>, ()> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    parse_hhmm(value).map(Some)
}

fn parse_hhmm(value: &str) -> Result<u32, ()> {
    let mut parts = value.trim().split(':');
    let hour: u32 = parts.next().ok_or(())?.parse().map_err(|_| ())?;
    let minute: u32 = parts.next().ok_or(())?.parse().map_err(|_| ())?;
    if parts.next().is_some() || hour > 23 || minute > 59 {
        return Err(());
    }
    Ok(hour * 3_600 + minute * 60)
}

fn weekday_index(value: &str) -> Option<u32> {
    match value.trim().to_ascii_lowercase().as_str() {
        "mon" | "monday" => Some(0),
        "tue" | "tues" | "tuesday" => Some(1),
        "wed" | "weds" | "wednesday" => Some(2),
        "thu" | "thur" | "thurs" | "thursday" => Some(3),
        "fri" | "friday" => Some(4),
        "sat" | "saturday" => Some(5),
        "sun" | "sunday" => Some(6),
        _ => None,
    }
}

/// A parsed exchange calendar.
struct Calendar {
    weekdays: [bool; 7],
    holidays: BTreeSet<i64>,
    early_closes: BTreeMap<i64, u32>,
}

impl Calendar {
    fn parse(spec: &crate::model::OptionListingCalendar) -> Result<Self, String> {
        let mut weekdays = [false; 7];
        for name in &spec.weekdays {
            let index = weekday_index(name)
                .ok_or_else(|| format!("unknown weekday {name:?} (use Mon..Sun)"))?;
            weekdays[index as usize] = true;
        }
        if !weekdays.iter().any(|open| *open) {
            return Err("calendar.weekdays is empty".to_string());
        }
        let mut holidays = BTreeSet::new();
        for holiday in &spec.holidays {
            let days = parse_date(holiday)
                .ok_or_else(|| format!("holiday {holiday:?} is not YYYY-MM-DD"))?;
            holidays.insert(days);
        }
        let mut early_closes = BTreeMap::new();
        for early in &spec.early_closes {
            let days = parse_date(&early.date)
                .ok_or_else(|| format!("early close date {:?} is not YYYY-MM-DD", early.date))?;
            let seconds = parse_hhmm(&early.close_time)
                .map_err(|_| format!("early close time {:?} is not HH:MM", early.close_time))?;
            early_closes.insert(days, seconds);
        }
        Ok(Self {
            weekdays,
            holidays,
            early_closes,
        })
    }

    fn is_trading(&self, days: i64) -> bool {
        self.weekdays[civil_weekday(days) as usize] && !self.holidays.contains(&days)
    }

    fn close_seconds(&self, days: i64, default: u32) -> u32 {
        self.early_closes.get(&days).copied().unwrap_or(default)
    }

    fn next_trading(&self, mut days: i64) -> i64 {
        for _ in 0..370 {
            days += 1;
            if self.is_trading(days) {
                return days;
            }
        }
        days
    }

    fn previous_trading(&self, mut days: i64) -> i64 {
        for _ in 0..370 {
            days -= 1;
            if self.is_trading(days) {
                return days;
            }
        }
        days
    }
}

fn ny_dst_start_ms(year: i32) -> i64 {
    // Second Sunday of March at 02:00 EST = 07:00 UTC.
    let march_first = days_from_civil(year, 3, 1);
    let first_sunday = 1 + i64::from((6 - civil_weekday(march_first)) % 7);
    (march_first + first_sunday + 6) * MS_PER_DAY + 7 * HOUR_MS
}

fn ny_dst_end_ms(year: i32) -> i64 {
    // First Sunday of November at 02:00 EDT = 06:00 UTC.
    let november_first = days_from_civil(year, 11, 1);
    let first_sunday = 1 + i64::from((6 - civil_weekday(november_first)) % 7);
    (november_first + first_sunday - 1) * MS_PER_DAY + 6 * HOUR_MS
}

/// A strike at micro-unit scale (6 decimal places) and its canonical text.
struct Strike(String);

fn parse_scaled6(value: &str) -> Option<i128> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let (negative, value) = match value.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, value.strip_prefix('+').unwrap_or(value)),
    };
    let (whole, fraction) = match value.split_once('.') {
        Some((whole, fraction)) => (whole, fraction),
        None => (value, ""),
    };
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    let whole = if whole.is_empty() {
        0i128
    } else {
        whole.parse::<i128>().ok()?
    };
    let mut scale = 1i128;
    let mut frac = 0i128;
    let mut round_up = false;
    for (index, ch) in fraction.chars().enumerate() {
        let digit = ch.to_digit(10)? as i128;
        if index < 6 {
            frac = frac * 10 + digit;
            scale *= 10;
        } else if index == 6 {
            // Engine/pricer decimal strings carry up to 18 places. Keep micro
            // precision and round half up at the seventh digit.
            round_up = digit >= 5;
        }
    }
    let mut value = whole
        .checked_mul(1_000_000)?
        .checked_add(frac * (1_000_000 / scale))?;
    if round_up {
        value = value.checked_add(1)?;
    }
    Some(if negative { -value } else { value })
}

fn format_scaled6(value: i128) -> String {
    let sign = if value < 0 { "-" } else { "" };
    let value = value.abs();
    let whole = value / 1_000_000;
    let fraction = value % 1_000_000;
    if fraction == 0 {
        return format!("{sign}{whole}");
    }
    let mut fraction = format!("{fraction:06}");
    while fraction.ends_with('0') {
        fraction.pop();
    }
    format!("{sign}{whole}.{fraction}")
}

fn round_to_step(value: i128, step: i128) -> Option<i128> {
    // Positive strike prices only; round half up.
    value
        .checked_add(step / 2)?
        .div_euclid(step)
        .checked_mul(step)
}

/// Build the sorted, de-duplicated strike ladder. Errors are planner conflict
/// codes.
fn strike_ladder(
    anchor: &str,
    spacing: &str,
    each_side: u32,
    min_strikes: u32,
    max_strikes: u32,
    block: u32,
) -> Result<Vec<Strike>, (&'static str, String)> {
    let anchor = parse_scaled6(anchor).ok_or((
        "invalid_anchor",
        format!("anchor {anchor:?} is not a decimal price"),
    ))?;
    if anchor <= 0 {
        return Err((
            "invalid_anchor",
            "anchor must be a positive price".to_string(),
        ));
    }
    if each_side > MAX_LADDER_SIDE {
        return Err((
            "strike_ladder_too_large",
            format!("eachSide {each_side} exceeds the planner cap {MAX_LADDER_SIDE}"),
        ));
    }
    if min_strikes > max_strikes {
        return Err((
            "invalid_min_strikes",
            format!("minStrikes {min_strikes} exceeds maxStrikes {max_strikes}"),
        ));
    }
    let spacing = parse_scaled6(spacing).ok_or((
        "invalid_strike_spacing",
        format!("spacing {spacing:?} is not a decimal"),
    ))?;
    if spacing <= 0 {
        return Err((
            "invalid_strike_spacing",
            "strike.spacing must be positive".to_string(),
        ));
    }
    let center = round_to_step(anchor, spacing).ok_or((
        "strike_ladder_overflow",
        "strike ladder arithmetic exceeds i128".to_string(),
    ))?;
    let each = i64::from(each_side);
    if each > i64::from(block) {
        return Err((
            "strike_ladder_overflow",
            format!("eachSide {each_side} exceeds contractIdBlock {block}"),
        ));
    }
    let mut values = Vec::new();
    for offset in -each..=each {
        let step = i128::from(offset).checked_mul(spacing).ok_or((
            "strike_ladder_overflow",
            "strike ladder arithmetic exceeds i128".to_string(),
        ))?;
        let value = center.checked_add(step).ok_or((
            "strike_ladder_overflow",
            "strike ladder arithmetic exceeds i128".to_string(),
        ))?;
        if value > 0 {
            values.push(value);
        }
    }
    values.sort_unstable();
    values.dedup();
    if values.len() < min_strikes as usize {
        return Err((
            "strike_ladder_too_small",
            format!(
                "{} strikes are below minStrikes {min_strikes}; increase eachSide or reduce spacing",
                values.len()
            ),
        ));
    }
    if values.len() > max_strikes as usize {
        return Err((
            "strike_ladder_too_large",
            format!("{} strikes exceed maxStrikes {max_strikes}", values.len()),
        ));
    }
    let per_right = (block / 2) as usize;
    if values.len() > per_right {
        return Err((
            "strike_ladder_overflow",
            format!(
                "{} strikes exceed the contractIdBlock/2 capacity {per_right}",
                values.len()
            ),
        ));
    }
    Ok(values
        .into_iter()
        .map(|value| Strike(format_scaled6(value)))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::OptionListingCalendar;
    use crate::model::OptionListingSession;
    use crate::model::OptionListingSpec;
    use std::collections::BTreeSet;

    fn listing() -> OptionListingSpec {
        OptionListingSpec {
            enabled: true,
            dry_run: true,
            cadence: "daily".to_string(),
            expiry_weekday: "friday".to_string(),
            timezone: "America/New_York".to_string(),
            underlying: "qqq".to_string(),
            session: OptionListingSession {
                live_expiries: 2,
                ..Default::default()
            },
            calendar: OptionListingCalendar::default(),
            strike: crate::model::OptionListingStrike {
                anchor: "fixed".to_string(),
                fixed_anchor: "630.35".to_string(),
                spacing: "10".to_string(),
                each_side: 4,
                min_strikes: 1,
                max_strikes: 41,
                ..Default::default()
            },
            contract: Default::default(),
            settlement: Default::default(),
            placement: crate::model::OptionListingPlacement {
                shard: "qqq-options".to_string(),
                shard_per_expiry: false,
                first_contract_id: 100_000_000,
                contract_id_block: 4096,
                ..Default::default()
            },
            retention: Default::default(),
            retired_dates: Vec::new(),
        }
    }

    fn context<'a>(
        now_ms: u64,
        bindings: &'a [OptionContractBinding],
        series: &'a BTreeSet<String>,
        capacity: Option<u32>,
    ) -> PlanContext<'a> {
        PlanContext {
            now_ms,
            underlying: "qqq",
            anchor: None,
            bindings,
            existing_series: series,
            shard_capacity: capacity,
            http_base_port: None,
            existing_slots: &[],
        }
    }

    fn empty_series() -> BTreeSet<String> {
        BTreeSet::new()
    }

    fn utc_ms(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> u64 {
        wall_ms(year, month, day, hour * 3600 + minute * 60, Zone::Utc)
    }

    fn ny_ms(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> u64 {
        wall_ms(year, month, day, hour * 3600 + minute * 60, Zone::NewYork)
    }

    fn conflict_codes(plan: &ChainPlan) -> Vec<&str> {
        plan.conflicts
            .iter()
            .map(|conflict| conflict.code.as_str())
            .collect()
    }

    fn plan_with_anchor(now_ms: u64, listing: &OptionListingSpec, anchor: &str) -> ChainPlan {
        let bindings = Vec::new();
        let series = empty_series();
        plan_chain(
            listing,
            &PlanContext {
                now_ms,
                underlying: "qqq",
                anchor: Some(anchor),
                bindings: &bindings,
                existing_series: &series,
                shard_capacity: None,
                http_base_port: None,
                existing_slots: &[],
            },
        )
    }

    fn plan_at_with_capacity(now_ms: u64, capacity: u32) -> ChainPlan {
        let bindings = Vec::new();
        let series = empty_series();
        plan_chain(
            &listing(),
            &context(now_ms, &bindings, &series, Some(capacity)),
        )
    }

    fn assert_conflict(spec: OptionListingSpec, code: &str) {
        let plan = plan_at(utc_ms(2026, 12, 11, 22, 0), &spec);
        assert!(
            plan.conflicts.iter().any(|conflict| conflict.code == code),
            "missing {code} in {:?}",
            conflict_codes(&plan)
        );
    }

    fn plan_at(now_ms: u64, listing: &OptionListingSpec) -> ChainPlan {
        let bindings = Vec::new();
        let series = empty_series();
        plan_chain(listing, &context(now_ms, &bindings, &series, None))
    }

    #[test]
    fn planner_matches_the_worked_id_example() {
        // Friday 2026-12-11 17:00 ET: list Monday 2026-12-14.
        let plan = plan_at(utc_ms(2026, 12, 11, 22, 0), &listing());
        assert_eq!(plan.conflicts, Vec::new());
        assert_eq!(plan.expiries.len(), 2);
        let first = &plan.expiries[0];
        assert_eq!(first.date, "2026-12-14");
        assert_eq!(first.expiry, "qqq-261214");
        let call = first
            .contracts
            .iter()
            .find(|contract| contract.strike == "650" && contract.right == "call")
            .expect("650 call");
        assert_eq!(call.series, "qqq-261214-650-c");
        assert_eq!(call.contract, 185_200_908);
        assert_eq!(call.target, 185_200_908);
        assert_eq!(call.symbol_id, 185_200_908);
        let put = first
            .contracts
            .iter()
            .find(|contract| contract.strike == "650" && contract.right == "put")
            .expect("650 put");
        assert_eq!(put.contract, 185_200_909);
        // Nine strikes, calls and puts.
        assert_eq!(first.contracts.len(), 18);
    }

    #[test]
    fn weekly_cadence_rolls_holidays_back_and_refills_retired_slots() {
        let mut spec = listing();
        spec.cadence = "weekly".to_string();
        spec.expiry_weekday = "friday".to_string();
        spec.calendar.holidays = vec!["2026-12-25".to_string(), "2027-01-01".to_string()];
        spec.session.live_expiries = 2;
        // Thursday 2026-12-24 after the close: Friday is a holiday so the
        // first scheduled weekly date is Dec 24 (already past close), then
        // Dec 31 (Jan 1 holiday rolls back to Thursday).
        let now = utc_ms(2026, 12, 24, 23, 0);
        let plan = plan_at(now, &spec);
        assert_eq!(plan.conflicts, Vec::new());
        assert_eq!(plan.expiries.len(), 2);
        assert_eq!(plan.expiries[0].date, "2026-12-31");
        assert_eq!(plan.expiries[1].date, "2027-01-08");
        assert!(plan.next_listing_at_ms > now);

        // Retiring 261231 must not consume a live weekly slot: the planner
        // schedules the next two weekly Fridays instead.
        let mut retired = spec.clone();
        retired.retired_dates = vec!["261231".to_string()];
        let plan = plan_at(utc_ms(2026, 12, 24, 22, 0), &retired);
        assert_eq!(plan.conflicts, Vec::new());
        assert_eq!(plan.expiries.len(), 2);
        assert_eq!(plan.expiries[0].expiry, "qqq-270108");
        assert_eq!(plan.expiries[1].expiry, "qqq-270115");
    }

    #[test]
    fn holidays_weekends_and_dst_resolve_correctly() {
        let mut spec = listing();
        spec.calendar.holidays = vec!["2026-12-25".to_string()];
        // Thursday 2026-12-24 17:00 ET; Friday is a holiday, so the next
        // trading days are Monday 28 and Tuesday 29.
        let plan = plan_at(utc_ms(2026, 12, 24, 22, 0), &spec);
        assert_eq!(plan.expiries[0].date, "2026-12-28");
        assert_eq!(plan.expiries[1].date, "2026-12-29");
        // Winter: 16:00 ET is 21:00 UTC.
        assert_eq!(plan.expiries[0].expiry_ts % 86_400_000 / 3_600_000, 21);
        // Summer: 2026-07-16 16:00 ET is 20:00 UTC.
        let summer = plan_at(utc_ms(2026, 7, 16, 20, 30), &listing());
        assert_eq!(summer.expiries[0].date, "2026-07-17");
        assert_eq!(summer.expiries[0].expiry_ts % 86_400_000 / 3_600_000, 20);
    }

    #[test]
    fn early_close_shortens_the_session() {
        let mut spec = listing();
        spec.calendar.early_closes = vec![crate::model::OptionEarlyClose {
            date: "2026-11-27".to_string(),
            close_time: "13:00".to_string(),
        }];
        let plan = plan_at(utc_ms(2026, 11, 26, 23, 0), &spec);
        assert_eq!(plan.expiries[0].date, "2026-11-27");
        // 13:00 EST is 18:00 UTC.
        assert_eq!(plan.expiries[0].expiry_ts % 86_400_000 / 3_600_000, 18);
    }

    #[test]
    fn full_precision_decimal_anchors_are_accepted() {
        // The pricer serializes 18-scale decimals; only micro precision is
        // needed to round a strike ladder.
        let mut spec = listing();
        spec.strike.fixed_anchor = "630.350000000000000000".to_string();
        let plan = plan_at(utc_ms(2026, 12, 11, 22, 0), &spec);
        assert_eq!(plan.conflicts, Vec::new());
        assert!(
            plan.expiries[0]
                .contracts
                .iter()
                .any(|contract| contract.series == "qqq-261214-630-c")
        );
    }

    #[test]
    fn ladder_rounds_and_sorts_the_anchor() {
        let mut spec = listing();
        spec.strike.fixed_anchor = "634.99".to_string();
        let plan = plan_at(utc_ms(2026, 12, 11, 22, 0), &spec);
        let strikes: Vec<_> = plan.expiries[0]
            .contracts
            .iter()
            .filter(|contract| contract.right == "call")
            .map(|contract| contract.strike.as_str())
            .collect();
        assert_eq!(
            strikes,
            [
                "590", "600", "610", "620", "630", "640", "650", "660", "670"
            ]
        );
    }

    #[test]
    fn twenty_one_strike_ladder_centers_the_live_anchor() {
        let mut spec = listing();
        spec.strike.anchor = "fixed".to_string();
        spec.strike.fixed_anchor = "653".to_string();
        spec.strike.spacing = "5".to_string();
        spec.strike.each_side = 10;
        spec.strike.min_strikes = 20;
        let plan = plan_at(utc_ms(2026, 12, 11, 22, 0), &spec);
        assert_eq!(plan.conflicts, Vec::new());
        let strikes: Vec<_> = plan.expiries[0]
            .contracts
            .iter()
            .filter(|contract| contract.right == "call")
            .map(|contract| contract.strike.as_str())
            .collect();
        assert_eq!(strikes.len(), 21);
        assert_eq!(strikes[0], "605");
        assert_eq!(strikes[10], "655");
        assert_eq!(strikes[20], "705");
    }

    #[test]
    fn ladder_below_min_strikes_is_rejected() {
        let mut spec = listing();
        spec.strike.each_side = 0;
        spec.strike.min_strikes = 20;
        let plan = plan_at(utc_ms(2026, 12, 11, 22, 0), &spec);
        assert!(conflict_codes(&plan).contains(&"strike_ladder_too_small"));
    }

    #[test]
    fn an_already_bound_date_freezes_its_ladder() {
        let mut series = BTreeSet::new();
        series.insert("qqq-261214-650-c".to_string());
        let bindings = vec![OptionContractBinding {
            contract: 185_200_908,
            target: 185_200_908,
            series: "qqq-261214-650-c".to_string(),
            engine_id: 0,
        }];
        let plan = plan_chain(
            &listing(),
            &context(utc_ms(2026, 12, 11, 22, 0), &bindings, &series, None),
        );
        assert!(plan.conflicts.is_empty());
        assert!(
            plan.expiries[0].contracts.is_empty(),
            "an already-bound date must not be re-centered"
        );
    }

    #[test]
    fn existing_series_is_reported_and_a_conflicting_binding_is_rejected() {
        let mut series = BTreeSet::new();
        series.insert("qqq-261214-650-c".to_string());
        let bindings = vec![OptionContractBinding {
            contract: 185_200_908,
            target: 185_200_909,
            series: "qqq-261214-650-c".to_string(),
            engine_id: 1,
        }];
        let plan = plan_chain(
            &listing(),
            &context(utc_ms(2026, 12, 11, 22, 0), &bindings, &series, None),
        );
        let call = plan.expiries[0]
            .contracts
            .iter()
            .find(|contract| contract.series == "qqq-261214-650-c")
            .unwrap();
        assert!(call.existing);
        assert!(
            plan.conflicts
                .iter()
                .any(|conflict| conflict.code == "contract_conflict")
        );
    }

    #[test]
    fn capacity_and_overflow_are_fail_closed() {
        let plan = plan_at_with_capacity(utc_ms(2026, 12, 11, 22, 0), 10);
        assert!(
            plan.conflicts
                .iter()
                .any(|conflict| conflict.code == "capacity_exceeded")
        );
        assert!(plan.capacity.unwrap().remaining < 0);

        let mut spec = listing();
        spec.placement.first_contract_id = 4_294_967_000;
        let plan = plan_at(utc_ms(2026, 12, 11, 22, 0), &spec);
        assert!(
            plan.conflicts
                .iter()
                .any(|conflict| conflict.code == "contract_id_overflow")
        );
    }

    #[test]
    fn late_dates_are_not_listed_and_next_listing_is_future() {
        // After Monday's close: the plan starts Tuesday, and nextListingAt is
        // the listing time of the date after the live window.
        let now = utc_ms(2026, 12, 14, 22, 30);
        let plan = plan_at(now, &listing());
        assert_eq!(plan.expiries.len(), 2);
        assert_eq!(plan.expiries[0].date, "2026-12-15");
        assert!(plan.next_listing_at_ms > now);
        // Tuesday was listed at Monday 17:00 ET, so it is due now; Wednesday
        // is the next new date.
        assert!(plan.expiries[0].due);
    }

    #[test]
    fn new_york_wall_times_are_exact_across_dst() {
        // Spring forward: 2026-03-08; Monday 09:30 EDT is 13:30 UTC.
        assert_eq!(ny_ms(2026, 3, 9, 9, 30), utc_ms(2026, 3, 9, 13, 30));
        // Fall back: 2026-11-01; Monday 09:30 EST is 14:30 UTC.
        assert_eq!(ny_ms(2026, 11, 2, 9, 30), utc_ms(2026, 11, 2, 14, 30));
        // The close is 20:00 UTC in summer and 21:00 UTC in winter.
        assert_eq!(ny_ms(2026, 7, 17, 16, 0), utc_ms(2026, 7, 17, 20, 0));
        assert_eq!(ny_ms(2026, 12, 14, 16, 0), utc_ms(2026, 12, 14, 21, 0));
    }

    #[test]
    fn zero_lead_lists_at_the_session_open() {
        let mut spec = listing();
        spec.session.listing_lead_trading_days = 0;
        spec.session.listing_delay_ms = 0;
        spec.session.live_expiries = 1;
        let before_open = plan_at(ny_ms(2026, 12, 14, 8, 0), &spec);
        assert_eq!(before_open.expiries[0].date, "2026-12-14");
        assert_eq!(
            before_open.expiries[0].listing_at_ms,
            before_open.expiries[0].open_ts
        );
        assert!(!before_open.expiries[0].due);
        let at_open = plan_at(ny_ms(2026, 12, 14, 9, 30), &spec);
        assert!(at_open.expiries[0].due);
    }

    #[test]
    fn query_anchor_overrides_the_configured_anchor() {
        let mut spec = listing();
        spec.strike.each_side = 0;
        spec.strike.fixed_anchor = "999".to_string();
        let plan = plan_with_anchor(utc_ms(2026, 12, 11, 22, 0), &spec, "630.35");
        assert_eq!(plan.conflicts, Vec::new());
        let series: Vec<_> = plan.expiries[0]
            .contracts
            .iter()
            .map(|contract| (contract.strike.as_str(), contract.right.as_str()))
            .collect();
        assert_eq!(series, [("630", "call"), ("630", "put")]);
    }

    #[test]
    fn missing_anchor_reports_dates_without_contracts() {
        let mut spec = listing();
        spec.strike.anchor = "live_index".to_string();
        spec.strike.fixed_anchor = String::new();
        let plan = plan_at(utc_ms(2026, 12, 11, 22, 0), &spec);
        assert!(conflict_codes(&plan).contains(&"anchor_missing"));
        assert_eq!(plan.expiries.len(), 2);
        assert!(
            plan.expiries
                .iter()
                .all(|expiry| expiry.contracts.is_empty())
        );
    }

    #[test]
    fn invalid_schedule_inputs_are_rejected_with_clear_codes() {
        let mut spec = listing();
        spec.cadence = "monthly".to_string();
        assert_conflict(spec, "unsupported_cadence");

        let mut spec = listing();
        spec.cadence = "weekly".to_string();
        spec.expiry_weekday = "funday".to_string();
        assert_conflict(spec, "invalid_expiry_weekday");

        let mut spec = listing();
        spec.timezone = "Europe/London".to_string();
        assert_conflict(spec, "unsupported_timezone");

        let mut spec = listing();
        spec.session.open_time = "25:00".to_string();
        assert_conflict(spec, "invalid_session_time");

        let mut spec = listing();
        spec.session.expiry_time = "09:00".to_string();
        assert_conflict(spec, "invalid_session_window");

        let mut spec = listing();
        spec.session.live_expiries = 0;
        assert_conflict(spec, "invalid_live_expiries");

        let mut spec = listing();
        spec.session.live_expiries = 33;
        assert_conflict(spec, "invalid_live_expiries");

        let mut spec = listing();
        spec.session.listing_lead_trading_days = 61;
        assert_conflict(spec, "invalid_listing_lead");

        let mut spec = listing();
        spec.placement.first_contract_id = 0;
        assert_conflict(spec, "first_contract_id_required");

        let mut spec = listing();
        spec.placement.contract_id_block = 0;
        assert_conflict(spec, "invalid_contract_id_block");

        let mut spec = listing();
        spec.calendar.weekdays = vec!["Funday".to_string()];
        assert_conflict(spec, "invalid_calendar");

        let mut spec = listing();
        spec.calendar.holidays = vec!["12/25/2026".to_string()];
        assert_conflict(spec, "invalid_calendar");

        let mut spec = listing();
        spec.calendar.holidays = vec!["2026-02-30".to_string()];
        assert_conflict(spec, "invalid_calendar");

        let mut spec = listing();
        spec.strike.spacing = "0".to_string();
        assert_conflict(spec, "invalid_strike_spacing");

        let mut spec = listing();
        spec.strike.fixed_anchor = "abc".to_string();
        assert_conflict(spec, "invalid_anchor");

        let mut spec = listing();
        spec.strike.fixed_anchor = "-10".to_string();
        assert_conflict(spec, "invalid_anchor");

        let mut spec = listing();
        spec.strike.each_side = 2_049;
        assert_conflict(spec, "strike_ladder_too_large");

        let mut spec = listing();
        spec.strike.max_strikes = 5;
        assert_conflict(spec, "strike_ladder_too_large");

        let mut spec = listing();
        spec.placement.contract_id_block = 4;
        assert_conflict(spec, "strike_ladder_overflow");

        let mut spec = listing();
        spec.strike.spacing = "100000000000000000000000000000000".to_string();
        assert_conflict(spec, "strike_ladder_overflow");
    }

    #[test]
    fn invalid_underlying_is_rejected() {
        let bindings = Vec::new();
        let series = empty_series();
        let plan = plan_chain(
            &listing(),
            &PlanContext {
                now_ms: utc_ms(2026, 12, 11, 22, 0),
                underlying: "qqq/usd",
                anchor: None,
                bindings: &bindings,
                existing_series: &series,
                shard_capacity: None,
                http_base_port: None,
                existing_slots: &[],
            },
        );
        assert_eq!(conflict_codes(&plan), ["invalid_underlying"]);
        assert!(plan.expiries.is_empty());
    }

    #[test]
    fn capacity_boundaries_and_existing_series() {
        // Two dates, nine strikes, calls and puts = 36 contracts.
        let exact = plan_at_with_capacity(utc_ms(2026, 12, 11, 22, 0), 36);
        assert!(
            !conflict_codes(&exact).contains(&"capacity_exceeded"),
            "{:?}",
            exact.conflicts
        );
        let capacity = exact.capacity.expect("capacity");
        assert_eq!(capacity.planned_contracts, 36);
        assert_eq!(capacity.remaining, 0);

        let over = plan_at_with_capacity(utc_ms(2026, 12, 11, 22, 0), 35);
        assert!(conflict_codes(&over).contains(&"capacity_exceeded"));

        let base = plan_at(utc_ms(2026, 12, 11, 22, 0), &listing());
        let all_series: BTreeSet<String> = base
            .expiries
            .iter()
            .flat_map(|expiry| expiry.contracts.iter())
            .map(|contract| contract.series.clone())
            .collect();
        let bindings = Vec::new();
        let existing = plan_chain(
            &listing(),
            &context(utc_ms(2026, 12, 11, 22, 0), &bindings, &all_series, Some(0)),
        );
        assert!(
            !conflict_codes(&existing).contains(&"capacity_exceeded"),
            "{:?}",
            existing.conflicts
        );
        assert_eq!(existing.capacity.unwrap().planned_contracts, 0);
        assert!(
            existing.expiries[0]
                .contracts
                .iter()
                .all(|contract| contract.existing)
        );

        // A binding with exactly the planned contract/series is idempotent.
        let planned = &base.expiries[0].contracts[0];
        let bindings = vec![OptionContractBinding {
            contract: planned.contract,
            target: planned.target,
            series: planned.series.clone(),
            engine_id: 1,
        }];
        let idempotent = plan_chain(
            &listing(),
            &context(
                utc_ms(2026, 12, 11, 22, 0),
                &bindings,
                &empty_series(),
                None,
            ),
        );
        assert!(
            !conflict_codes(&idempotent).contains(&"contract_conflict"),
            "{:?}",
            idempotent.conflicts
        );
    }

    #[test]
    fn a_manual_date_is_skipped_instead_of_conflicting() {
        // The quickstart has a hand-authored 2026-12-25 chain. The daily
        // planner must not recreate those series or their bindings.
        let series: BTreeSet<String> = ["qqq-261225-650-c".to_string()].into_iter().collect();
        let bindings = vec![OptionContractBinding {
            contract: 11,
            target: 11,
            series: "qqq-261225-650-c".to_string(),
            engine_id: 11,
        }];
        let mut listing = listing();
        listing.session.live_expiries = 2;
        let plan = plan_chain(
            &listing,
            &PlanContext {
                now_ms: utc_ms(2026, 12, 24, 22, 0),
                underlying: "qqq",
                anchor: Some("650"),
                bindings: &bindings,
                existing_series: &series,
                shard_capacity: Some(64),
                http_base_port: Some(21201),
                existing_slots: &[(19, "qqq-261225-650-c".to_string())],
            },
        );
        assert!(
            !conflict_codes(&plan).contains(&"contract_conflict"),
            "{:?}",
            plan.conflicts
        );
        let manual = plan
            .expiries
            .iter()
            .find(|expiry| expiry.expiry == "qqq-261225")
            .expect("manual date");
        assert!(manual.contracts.is_empty());
    }

    #[test]
    fn slots_and_ports_are_deterministic_and_conflict_checked() {
        let bindings = Vec::new();
        let series = empty_series();
        let plan = plan_chain(
            &listing(),
            &PlanContext {
                now_ms: utc_ms(2026, 12, 11, 22, 0),
                underlying: "qqq",
                anchor: None,
                bindings: &bindings,
                existing_series: &series,
                shard_capacity: Some(36),
                http_base_port: Some(21201),
                existing_slots: &[],
            },
        );
        assert!(
            !conflict_codes(&plan).contains(&"capacity_exceeded"),
            "{:?}",
            plan.conflicts
        );
        let mut slots: Vec<u16> = plan
            .expiries
            .iter()
            .flat_map(|expiry| expiry.contracts.iter())
            .map(|contract| contract.slot)
            .collect();
        slots.sort_unstable();
        assert_eq!(slots, (0..36).collect::<Vec<u16>>());
        let first = &plan.expiries[0].contracts[0];
        assert_eq!(first.http_port, 21201u16.wrapping_add(first.slot));

        let too_small = plan_chain(
            &listing(),
            &PlanContext {
                now_ms: utc_ms(2026, 12, 11, 22, 0),
                underlying: "qqq",
                anchor: None,
                bindings: &bindings,
                existing_series: &series,
                shard_capacity: Some(20),
                http_base_port: Some(21201),
                existing_slots: &[],
            },
        );
        assert!(conflict_codes(&too_small).contains(&"capacity_exceeded"));

        let occupied = plan_chain(
            &listing(),
            &PlanContext {
                now_ms: utc_ms(2026, 12, 11, 22, 0),
                underlying: "qqq",
                anchor: None,
                bindings: &bindings,
                existing_series: &series,
                shard_capacity: Some(40),
                http_base_port: Some(21201),
                existing_slots: &[(0, "qqq-261225-600-c".to_string())],
            },
        );
        assert!(
            conflict_codes(&occupied).is_empty(),
            "{:?}",
            occupied.conflicts
        );
        // The deterministic ring would use slot 0, but a static contract
        // already owns it; the planner probes past it.
        assert!(
            occupied
                .expiries
                .iter()
                .flat_map(|expiry| expiry.contracts.iter())
                .all(|contract| contract.slot != 0)
        );
    }

    #[test]
    fn next_listing_time_and_due_are_exact() {
        // Friday 16:30 ET: Monday is not due yet; the next listing is Friday
        // 17:00 ET (Monday's date).
        let before = plan_at(utc_ms(2026, 12, 11, 21, 30), &listing());
        assert!(!before.expiries[0].due);
        assert_eq!(before.next_listing_at_ms, utc_ms(2026, 12, 11, 22, 0));

        // At Friday 17:00 ET, Monday is due; the next new date is Tuesday,
        // listed after Monday's close.
        let at = plan_at(utc_ms(2026, 12, 11, 22, 0), &listing());
        assert!(at.expiries[0].due);
        assert_eq!(at.next_listing_at_ms, utc_ms(2026, 12, 14, 22, 0));
    }

    #[test]
    fn early_close_and_holiday_shift_the_listing_time() {
        let mut spec = listing();
        spec.calendar.holidays = vec!["2026-11-26".to_string()];
        spec.calendar.early_closes = vec![crate::model::OptionEarlyClose {
            date: "2026-11-25".to_string(),
            close_time: "13:00".to_string(),
        }];
        let plan = plan_at(utc_ms(2026, 11, 26, 23, 0), &spec);
        assert_eq!(plan.expiries[0].date, "2026-11-27");
        // Wednesday's 13:00 EST close + 1 h = 14:00 EST = 19:00 UTC.
        assert_eq!(plan.expiries[0].listing_at_ms, utc_ms(2026, 11, 25, 19, 0));
        assert!(plan.expiries[0].due);
    }

    #[test]
    fn utc_sessions_use_utc_wall_times() {
        let mut spec = listing();
        spec.timezone = "UTC".to_string();
        let plan = plan_at(utc_ms(2026, 12, 11, 17, 0), &spec);
        assert_eq!(plan.expiries[0].date, "2026-12-14");
        assert_eq!(plan.expiries[0].open_ts, utc_ms(2026, 12, 14, 9, 30));
        assert_eq!(plan.expiries[0].expiry_ts, utc_ms(2026, 12, 14, 16, 0));
    }

    #[test]
    fn empty_open_time_omits_the_preopen_gate() {
        let mut spec = listing();
        spec.session.open_time = String::new();
        spec.session.live_expiries = 1;
        let plan = plan_at(utc_ms(2026, 12, 11, 22, 0), &spec);
        assert_eq!(plan.conflicts, Vec::new());
        assert_eq!(plan.expiries[0].open_ts, 0);
        assert_eq!(plan.expiries[0].listing_at_ms, utc_ms(2026, 12, 11, 22, 0));
        assert!(plan.expiries[0].due);
    }

    #[test]
    fn long_listing_lead_lists_the_next_unretired_weekly_date() {
        let mut spec = listing();
        spec.cadence = "weekly".to_string();
        spec.expiry_weekday = "friday".to_string();
        spec.session.open_time = String::new();
        spec.session.live_expiries = 1;
        spec.session.listing_lead_trading_days = 34;
        spec.calendar.holidays = vec!["2026-12-25".to_string(), "2027-01-01".to_string()];
        spec.retired_dates = [
            "261221", "261222", "261223", "261224", "261228", "261231", "270108", "270115",
            "270122", "270129", "270205",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        let now = utc_ms(2026, 12, 25, 21, 20);
        let plan = plan_with_anchor(now, &spec, "680");
        assert_eq!(plan.conflicts, Vec::new());
        assert_eq!(plan.expiries.len(), 1);
        let expiry = &plan.expiries[0];
        assert_eq!(expiry.date, "2027-02-12");
        assert_eq!(expiry.expiry, "qqq-270212");
        assert_eq!(expiry.open_ts, 0);
        // The listing time is the 2026-12-24 close + 1 h, already past now.
        assert!(
            expiry.listing_at_ms < now,
            "listing_at={}",
            expiry.listing_at_ms
        );
        assert!(expiry.due);
        assert_eq!(expiry.contracts.len(), 18);
        assert_eq!(
            expiry
                .contracts
                .iter()
                .filter(|contract| contract.right == "call")
                .count(),
            9
        );
    }
}
