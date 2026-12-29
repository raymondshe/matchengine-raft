//! Market calendars and regular-session trading hours.
//!
//! Equities and ETFs trade only during exchange sessions, so a spot symbol can
//! carry an optional `marketHours` block. The order system owns this gate (the
//! matching engine never reads a clock): it rejects new orders and amends
//! outside the regular session, reports `closed`/`CLOSED` on every catalog
//! surface, and publishes the next open/close timestamps for clients.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use serde::Deserialize;
use serde::Serialize;

const MS_PER_DAY: i64 = 86_400_000;
const HOUR_MS: i64 = 3_600_000;

/// Optional market-hours metadata on an instrument target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketHoursSpec {
    /// Session timezone. `UTC`/`Etc/UTC` and `America/New_York`/`US/Eastern`
    /// are supported.
    #[serde(default = "default_timezone")]
    pub timezone: String,
    /// Trading weekdays (`Mon`…`Sun`).
    #[serde(default = "default_weekdays")]
    pub weekdays: Vec<String>,
    /// Regular-session open in local time (`HH:MM`).
    #[serde(default = "default_open_time")]
    pub open_time: String,
    /// Regular-session close in local time (`HH:MM`; `24:00` means midnight).
    #[serde(default = "default_close_time")]
    pub close_time: String,
    /// Full-day market holidays as local `YYYY-MM-DD` dates.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holidays: Vec<String>,
    /// Early-close dates as local `YYYY-MM-DD` plus the local close time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub early_closes: Vec<MarketEarlyClose>,
}

impl Default for MarketHoursSpec {
    fn default() -> Self {
        Self {
            timezone: default_timezone(),
            weekdays: default_weekdays(),
            open_time: default_open_time(),
            close_time: default_close_time(),
            holidays: Vec::new(),
            early_closes: Vec::new(),
        }
    }
}

fn default_timezone() -> String {
    "UTC".to_string()
}

fn default_weekdays() -> Vec<String> {
    ["Mon", "Tue", "Wed", "Thu", "Fri"]
        .into_iter()
        .map(str::to_string)
        .collect()
}

fn default_open_time() -> String {
    "09:30".to_string()
}

fn default_close_time() -> String {
    "16:00".to_string()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketEarlyClose {
    pub date: String,
    pub close_time: String,
}

/// Static market-hours metadata plus the computed session state at one instant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketHoursView {
    pub timezone: String,
    pub weekdays: Vec<String>,
    pub open_time: String,
    pub close_time: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holidays: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub early_closes: Vec<MarketEarlyClose>,
    /// `open` or `closed`.
    pub status: String,
    /// `regular`, `before_open`, `after_close`, `weekend` or `holiday`.
    pub session_phase: String,
    /// Next regular-session open (Unix ms). While open this is the following
    /// session's open; while closed it is the upcoming session's open.
    pub next_open_ts: u64,
    /// Close of the current or upcoming regular session (Unix ms).
    pub next_close_ts: u64,
}

impl MarketHoursView {
    pub fn is_open(&self) -> bool {
        self.status == "open"
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Zone {
    Utc,
    NewYork,
}

impl Zone {
    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "utc" | "etc/utc" => Some(Self::Utc),
            "america/new_york" | "us/eastern" => Some(Self::NewYork),
            _ => None,
        }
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

fn wall_ms(year: i32, month: u32, day: u32, seconds: u32, zone: Zone) -> u64 {
    let naive = days_from_civil(year, month, day) * MS_PER_DAY + i64::from(seconds) * 1_000;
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

fn parse_hhmm(value: &str) -> Result<u32, String> {
    let value = value.trim();
    let mut parts = value.split(':');
    let hour: u32 = parts
        .next()
        .ok_or_else(|| format!("time {value:?} must be HH:MM"))?
        .parse()
        .map_err(|_| format!("time {value:?} must be HH:MM"))?;
    let minute: u32 = parts
        .next()
        .ok_or_else(|| format!("time {value:?} must be HH:MM"))?
        .parse()
        .map_err(|_| format!("time {value:?} must be HH:MM"))?;
    if parts.next().is_some() || minute > 59 || hour > 24 || (hour == 24 && minute != 0) {
        return Err(format!("time {value:?} must be between 00:00 and 24:00"));
    }
    Ok(hour * 3_600 + minute * 60)
}

fn parse_weekday(value: &str) -> Option<usize> {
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

/// A parsed, validated market-hours schedule.
#[derive(Clone, Debug)]
pub struct MarketCalendar {
    spec: MarketHoursSpec,
    zone: Zone,
    weekdays: [bool; 7],
    open_seconds: u32,
    close_seconds: u32,
    holidays: BTreeSet<i64>,
    early_closes: BTreeMap<i64, u32>,
}

impl MarketCalendar {
    pub fn parse(spec: MarketHoursSpec) -> Result<Self, String> {
        let zone = Zone::parse(&spec.timezone).ok_or_else(|| {
            format!(
                "unsupported timezone {:?}; use UTC or America/New_York",
                spec.timezone
            )
        })?;
        let mut weekdays = [false; 7];
        for day in &spec.weekdays {
            let index = parse_weekday(day)
                .ok_or_else(|| format!("unknown weekday {day:?}; use Mon..Sun"))?;
            weekdays[index] = true;
        }
        if !weekdays.iter().any(|open| *open) {
            return Err("weekdays must contain at least one trading day".to_string());
        }
        let open_seconds =
            parse_hhmm(&spec.open_time).map_err(|error| format!("openTime: {error}"))?;
        let close_seconds =
            parse_hhmm(&spec.close_time).map_err(|error| format!("closeTime: {error}"))?;
        if open_seconds >= close_seconds {
            return Err("openTime must be before closeTime".to_string());
        }
        let mut holidays = BTreeSet::new();
        for holiday in &spec.holidays {
            let days = parse_date(holiday)
                .ok_or_else(|| format!("holiday {holiday:?} must be YYYY-MM-DD"))?;
            if !holidays.insert(days) {
                return Err(format!("duplicate holiday {holiday:?}"));
            }
        }
        let mut early_closes = BTreeMap::new();
        for early in &spec.early_closes {
            let days = parse_date(&early.date)
                .ok_or_else(|| format!("early close date {:?} must be YYYY-MM-DD", early.date))?;
            let close = parse_hhmm(&early.close_time)
                .map_err(|error| format!("early close {:?} closeTime: {error}", early.date))?;
            if close > close_seconds {
                return Err(format!(
                    "early close {:?} cannot be after closeTime {}",
                    early.date, spec.close_time
                ));
            }
            if early_closes.insert(days, close).is_some() {
                return Err(format!("duplicate early close date {:?}", early.date));
            }
        }
        Ok(Self {
            spec,
            zone,
            weekdays,
            open_seconds,
            close_seconds,
            holidays,
            early_closes,
        })
    }

    pub fn from_option(spec: Option<MarketHoursSpec>) -> Result<Option<Self>, String> {
        spec.map(Self::parse).transpose()
    }

    fn is_trading_day(&self, days: i64) -> bool {
        self.weekdays[civil_weekday(days) as usize] && !self.holidays.contains(&days)
    }

    fn close_seconds_for(&self, days: i64) -> u32 {
        self.early_closes
            .get(&days)
            .copied()
            .unwrap_or(self.close_seconds)
    }

    fn next_trading_day(&self, mut days: i64) -> i64 {
        for _ in 0..3_660 {
            days += 1;
            if self.is_trading_day(days) {
                return days;
            }
        }
        days
    }

    /// Session state and next open/close at `now_ms`.
    pub fn view(&self, now_ms: u64) -> MarketHoursView {
        let local_ms = (now_ms as i64).saturating_add(self.zone.offset_ms_i64(now_ms as i64));
        let days = local_ms.div_euclid(MS_PER_DAY);
        let day_ms = local_ms.rem_euclid(MS_PER_DAY);
        let open_ms = i64::from(self.open_seconds) * 1_000;
        let close_ms = i64::from(self.close_seconds_for(days)) * 1_000;
        let (status, session_phase, next_open_days, next_close_days) = if !self.is_trading_day(days)
        {
            let next = self.next_trading_day(days);
            (
                "closed",
                if self.holidays.contains(&days) {
                    "holiday"
                } else {
                    "weekend"
                },
                next,
                next,
            )
        } else if day_ms < open_ms {
            ("closed", "before_open", days, days)
        } else if day_ms < close_ms {
            ("open", "regular", self.next_trading_day(days), days)
        } else {
            let next = self.next_trading_day(days);
            ("closed", "after_close", next, next)
        };
        MarketHoursView {
            timezone: self.spec.timezone.clone(),
            weekdays: self.spec.weekdays.clone(),
            open_time: self.spec.open_time.clone(),
            close_time: self.spec.close_time.clone(),
            holidays: self.spec.holidays.clone(),
            early_closes: self.spec.early_closes.clone(),
            status: status.to_string(),
            session_phase: session_phase.to_string(),
            next_open_ts: wall_ms_for_days(next_open_days, self.open_seconds, self.zone),
            next_close_ts: wall_ms_for_days(
                next_close_days,
                self.close_seconds_for(next_close_days),
                self.zone,
            ),
        }
    }

    pub fn is_open(&self, now_ms: u64) -> bool {
        self.view(now_ms).status == "open"
    }
}

/// True when a BFF phase permits new risk. Empty phases come from older
/// target configs and keep the historical trading default.
pub(crate) fn phase_allows_trading(phase: &str) -> bool {
    let normalized = phase.trim().to_ascii_lowercase();
    normalized.is_empty()
        || matches!(
            normalized.as_str(),
            "trading" | "listed" | "ready" | "feed_pending" | "active" | "open"
        )
}

/// UTC calendar date (`YYYY-MM-DD`) for a Unix-ms instant.
#[cfg(test)]
pub(crate) fn utc_date_string(now_ms: u64) -> String {
    let (year, month, day) = civil_from_days((now_ms as i64).div_euclid(MS_PER_DAY));
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nyse() -> MarketHoursSpec {
        MarketHoursSpec {
            timezone: "America/New_York".to_string(),
            weekdays: default_weekdays(),
            open_time: "09:30".to_string(),
            close_time: "16:00".to_string(),
            holidays: vec!["2026-01-01".to_string()],
            early_closes: vec![MarketEarlyClose {
                date: "2026-11-27".to_string(),
                close_time: "13:00".to_string(),
            }],
        }
    }

    fn utc_ms(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> u64 {
        wall_ms(year, month, day, hour * 3_600 + minute * 60, Zone::Utc)
    }

    #[test]
    fn parses_and_validates_the_calendar() {
        let calendar = MarketCalendar::parse(nyse()).unwrap();
        assert_eq!(
            calendar.view(utc_ms(2026, 1, 2, 14, 30)).session_phase,
            "regular"
        );
        for (spec, needle) in [
            (
                MarketHoursSpec {
                    timezone: "Europe/London".to_string(),
                    ..nyse()
                },
                "unsupported timezone",
            ),
            (
                MarketHoursSpec {
                    weekdays: vec!["Funday".to_string()],
                    ..nyse()
                },
                "unknown weekday",
            ),
            (
                MarketHoursSpec {
                    weekdays: Vec::new(),
                    ..nyse()
                },
                "at least one trading day",
            ),
            (
                MarketHoursSpec {
                    open_time: "25:00".to_string(),
                    ..nyse()
                },
                "openTime",
            ),
            (
                MarketHoursSpec {
                    open_time: "16:00".to_string(),
                    close_time: "09:30".to_string(),
                    ..nyse()
                },
                "before closeTime",
            ),
            (
                MarketHoursSpec {
                    holidays: vec!["01/01/2026".to_string()],
                    ..nyse()
                },
                "YYYY-MM-DD",
            ),
            (
                MarketHoursSpec {
                    early_closes: vec![MarketEarlyClose {
                        date: "2026-11-27".to_string(),
                        close_time: "17:00".to_string(),
                    }],
                    ..nyse()
                },
                "cannot be after closeTime",
            ),
        ] {
            let error = MarketCalendar::parse(spec).unwrap_err();
            assert!(error.contains(needle), "{error}");
        }
    }

    #[test]
    fn reports_regular_before_open_after_close_weekend_and_holiday() {
        let calendar = MarketCalendar::parse(nyse()).unwrap();
        // Friday 2026-01-02: EST is UTC-5, so 09:30 ET = 14:30 UTC.
        let open = utc_ms(2026, 1, 2, 14, 30);
        let view = calendar.view(open);
        assert_eq!(view.status, "open");
        assert_eq!(view.session_phase, "regular");
        assert_eq!(view.next_close_ts, utc_ms(2026, 1, 2, 21, 0));
        assert_eq!(view.next_open_ts, utc_ms(2026, 1, 5, 14, 30));

        let before = calendar.view(open - 60_000);
        assert_eq!(before.status, "closed");
        assert_eq!(before.session_phase, "before_open");
        assert_eq!(before.next_open_ts, open);
        assert_eq!(before.next_close_ts, utc_ms(2026, 1, 2, 21, 0));

        let after = calendar.view(utc_ms(2026, 1, 2, 21, 0));
        assert_eq!(after.status, "closed");
        assert_eq!(after.session_phase, "after_close");
        assert_eq!(after.next_open_ts, utc_ms(2026, 1, 5, 14, 30));
        assert_eq!(after.next_close_ts, utc_ms(2026, 1, 5, 21, 0));

        // Saturday 2026-01-03 -> Monday open.
        let weekend = calendar.view(utc_ms(2026, 1, 3, 15, 0));
        assert_eq!(weekend.status, "closed");
        assert_eq!(weekend.session_phase, "weekend");
        assert_eq!(weekend.next_open_ts, utc_ms(2026, 1, 5, 14, 30));

        // Thursday 2026-01-01 holiday -> Friday open.
        let holiday = calendar.view(utc_ms(2026, 1, 1, 15, 0));
        assert_eq!(holiday.status, "closed");
        assert_eq!(holiday.session_phase, "holiday");
        assert_eq!(holiday.next_open_ts, open);
        assert_eq!(holiday.next_close_ts, utc_ms(2026, 1, 2, 21, 0));
    }

    #[test]
    fn honors_early_closes_and_daylight_saving_time() {
        let calendar = MarketCalendar::parse(nyse()).unwrap();
        // 2026-11-27 is an early close at 13:00 EST = 18:00 UTC.
        assert_eq!(calendar.view(utc_ms(2026, 11, 27, 17, 59)).status, "open");
        let closed = calendar.view(utc_ms(2026, 11, 27, 18, 0));
        assert_eq!(closed.status, "closed");
        assert_eq!(closed.session_phase, "after_close");
        // Monday 2026-11-30 opens at 09:30 EST.
        assert_eq!(closed.next_open_ts, utc_ms(2026, 11, 30, 14, 30));

        // Monday 2026-07-06: EDT is UTC-4, so 09:30 ET = 13:30 UTC.
        let summer = calendar.view(utc_ms(2026, 7, 6, 13, 30));
        assert_eq!(summer.status, "open");
        assert_eq!(summer.next_close_ts, utc_ms(2026, 7, 6, 20, 0));
    }

    #[test]
    fn twenty_four_hour_close_is_supported() {
        let all_day = MarketHoursSpec {
            timezone: "UTC".to_string(),
            weekdays: ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
                .into_iter()
                .map(str::to_string)
                .collect(),
            open_time: "00:00".to_string(),
            close_time: "24:00".to_string(),
            holidays: Vec::new(),
            early_closes: Vec::new(),
        };
        let calendar = MarketCalendar::parse(all_day).unwrap();
        assert!(calendar.is_open(utc_ms(2026, 12, 29, 12, 0)));
        assert_eq!(
            calendar.view(utc_ms(2026, 12, 29, 12, 0)).next_close_ts,
            utc_ms(2026, 12, 30, 0, 0)
        );
    }

    #[test]
    fn utc_date_string_formats_calendar_dates() {
        assert_eq!(utc_date_string(utc_ms(2026, 12, 29, 23, 59)), "2026-12-29");
        assert_eq!(utc_date_string(0), "1970-01-01");
    }
}
