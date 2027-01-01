use crate::core::*;
use chrono::{DateTime, Datelike, Days, Duration, LocalResult, NaiveDate, Offset, TimeZone, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hours {
    pub zone: String,
    pub days: [Option<[u16; 2]>; 7],
}

impl Hours {
    pub fn parse(value: &Value) -> Result<Option<Self>> {
        if value.is_null() {
            return Ok(None);
        }
        let terms: Self = serde_json::from_value(value.clone())
            .map_err(|_| bad("请按周一至周日设置七天的营业时段"))?;
        terms.timezone()?;
        ensure(
            terms.days.iter().any(Option::is_some),
            "请选择至少一个营业日",
        )?;
        for (n, span) in terms.days.iter().enumerate() {
            if let Some([start, end]) = span {
                ensure(
                    *start < 1440 && *end <= 1440 && start != end,
                    "营业时间须在有效分钟内，全天请选择 00:00 至 24:00",
                )?;
                if end < start
                    && let Some([next, _]) = terms.days[(n + 1) % 7]
                {
                    ensure(*end <= next, "跨午夜时段与次日营业时间重叠")?;
                }
            }
        }
        Ok(Some(terms))
    }
    fn timezone(&self) -> Result<Tz> {
        self.zone
            .parse::<Tz>()
            .map_err(|_| bad("请选择有效的 IANA 营业时区"))
    }
    pub fn offset_at(schedule: Option<&Self>, milliseconds: i64) -> Result<i32> {
        let zone = schedule
            .map(Self::timezone)
            .transpose()?
            .unwrap_or(chrono_tz::Asia::Shanghai);
        let instant =
            DateTime::from_timestamp_millis(milliseconds).ok_or_else(|| bad("营业日期无效"))?;
        Ok(instant
            .with_timezone(&zone)
            .offset()
            .fix()
            .local_minus_utc()
            / 60)
    }
    fn utc(&self, tz: Tz, date: NaiveDate, minute: u16, opening: bool) -> Result<i64> {
        let mut wall = date
            .and_hms_opt(0, 0, 0)
            .ok_or_else(|| bad("营业日期无效"))?
            + Duration::minutes(minute.into());
        // Move a skipped local minute to the first valid one. Repeated hours open on the first
        // occurrence and close on the last, so a DST rollback cannot briefly reopen the shop.
        for _ in 0..=1440 {
            match tz.from_local_datetime(&wall) {
                LocalResult::Single(t) => return Ok(t.timestamp_millis()),
                LocalResult::Ambiguous(a, b) => {
                    return Ok(if opening { a.min(b) } else { a.max(b) }.timestamp_millis());
                }
                LocalResult::None => wall += Duration::minutes(1),
            }
        }
        Err(bad("无法确定营业时区的日期边界"))
    }
    /// Return the currently authorized close and the next opening, using absolute server times.
    pub fn window(&self, now: i64) -> Result<(Option<i64>, Option<i64>)> {
        let tz = self.timezone()?;
        let date = DateTime::<Utc>::from_timestamp_millis(now)
            .ok_or_else(|| bad("无效的营业时刻"))?
            .with_timezone(&tz)
            .date_naive();
        let yesterday = date
            .checked_sub_days(Days::new(1))
            .ok_or_else(|| bad("营业日期超出范围"))?;
        let mut close = None;
        let mut next = None;
        for offset in 0..=8 {
            let day = yesterday
                .checked_add_days(Days::new(offset))
                .ok_or_else(|| bad("营业日期超出范围"))?;
            let Some([a, b]) = self.days[day.weekday().num_days_from_monday() as usize] else {
                continue;
            };
            let start = self.utc(tz, day, a, true)?;
            let end = self.utc(tz, day, b + if b < a { 1440 } else { 0 }, false)?;
            if end <= start {
                continue;
            }
            if start <= now && now < end {
                close = Some(end);
            }
            if start > now {
                next = Some(start);
                break;
            }
        }
        Ok((close, next))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn time(s: &str) -> i64 {
        DateTime::parse_from_rfc3339(s).unwrap().timestamp_millis()
    }
    #[test]
    fn overnight_and_dst_use_real_instants() {
        let mut h = Hours {
            zone: "America/New_York".into(),
            days: [None; 7],
        };
        h.days[6] = Some([90, 180]);
        let (end, _) = h.window(time("2026-11-01T06:20:00Z")).unwrap();
        assert_eq!(end, Some(time("2026-11-01T08:00:00Z")));
        h.days[6] = Some([135, 240]);
        assert_eq!(
            h.window(time("2026-03-08T07:00:00Z")).unwrap().0,
            Some(time("2026-03-08T08:00:00Z"))
        );
        h.zone = "Asia/Shanghai".into();
        h.days[6] = Some([1380, 90]);
        assert_eq!(
            h.window(time("2026-11-22T16:30:00Z")).unwrap().0,
            Some(time("2026-11-22T17:30:00Z"))
        );
        assert!(h.window(time("2026-11-22T17:30:00Z")).unwrap().0.is_none());
    }
}
