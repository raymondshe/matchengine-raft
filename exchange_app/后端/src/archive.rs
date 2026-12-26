// Published USDⓈ-M mark-price history. No execution or risk path consumes archive files.
use crate::{
    candles::{History, Page},
    core::*,
};
use chrono::{DateTime, Datelike, Days, Months, NaiveDate};
use futures_util::{StreamExt, stream};
use moka::{Expiry, future::Cache};
use serde_json::json;
use std::{
    collections::BTreeMap,
    io::{Cursor, Read},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

const DAY: i64 = 86_400_000;
const CSV_LIMIT: u64 = 2 * 1024 * 1024;
const SYMBOLS: [&str; 6] = [
    "BTCUSDT", "ETHUSDT", "BNBUSDT", "SOLUSDT", "XRPUSDT", "DOGEUSDT",
];

fn date(t: i64) -> NaiveDate {
    DateTime::from_timestamp_millis(t).unwrap().date_naive()
}
fn millis(day: NaiveDate) -> i64 {
    day.and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc()
        .timestamp_millis()
}
fn month(day: NaiveDate) -> NaiveDate {
    day.with_day(1).unwrap()
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct File {
    symbol: String,
    interval: &'static str,
    date: NaiveDate,
    monthly: bool,
}
impl File {
    fn name(&self) -> String {
        let pattern = if self.monthly { "%Y-%m" } else { "%Y-%m-%d" };
        format!(
            "{}-{}-{}",
            self.symbol,
            self.interval,
            self.date.format(pattern)
        )
    }
    fn end(&self) -> NaiveDate {
        if self.monthly {
            self.date.checked_add_months(Months::new(1)).unwrap()
        } else {
            self.date.succ_opt().unwrap()
        }
    }
}
#[derive(Clone, Copy)]
struct Bar {
    t: i64,
    through: i64,
    open: i64,
    high: i64,
    low: i64,
    close: i64,
}
type Part = Result<Option<Arc<Vec<Bar>>>>;
struct FileExpiry;
impl Expiry<File, Part> for FileExpiry {
    fn expire_after_create(&self, _: &File, value: &Part, _: Instant) -> Option<Duration> {
        Some(Duration::from_secs(match value {
            Ok(Some(_)) => 21600,
            Ok(None) => 180,
            Err(_) => 3,
        }))
    }
}
pub struct Archive {
    files: Cache<File, Part>,
    downloads: Arc<Semaphore>,
    origin: String,
}
impl Default for Archive {
    fn default() -> Self {
        Self {
            files: Cache::<File, Part>::builder()
                .max_capacity(24 * 1024 * 1024)
                .weigher(|_, part| {
                    192 + part
                        .as_ref()
                        .ok()
                        .and_then(Option::as_ref)
                        .map_or(0, |bars| (bars.len() * std::mem::size_of::<Bar>()) as u32)
                })
                .expire_after(FileExpiry)
                .build(),
            downloads: Arc::new(Semaphore::new(6)),
            origin: std::env::var("FUTURES_ARCHIVE_ORIGIN")
                .unwrap_or_else(|_| "https://data.binance.vision".into()),
        }
    }
}
fn base_interval(seconds: i64) -> (&'static str, i64) {
    if seconds >= 86400 {
        ("1d", DAY)
    } else if seconds >= 3600 {
        ("1h", 3600000)
    } else if seconds >= 900 {
        ("15m", 900000)
    } else {
        ("1m", 60000)
    }
}
fn group(t: i64, frame: &str, span: i64) -> (i64, i64) {
    if frame == "1M" {
        let first = month(date(t));
        return (
            millis(first),
            millis(first.checked_add_months(Months::new(1)).unwrap()),
        );
    }
    let origin = if frame == "1w" { 4 * DAY } else { 0 };
    let start = (t - origin).div_euclid(span) * span + origin;
    (start, start + span)
}
fn files(
    symbol: &str,
    interval: &'static str,
    first: NaiveDate,
    last: NaiveDate,
    today: NaiveDate,
) -> Vec<File> {
    let mut out = Vec::new();
    let mut cursor = first;
    while cursor <= last {
        let first_month = month(cursor);
        let next = first_month.checked_add_months(Months::new(1)).unwrap();
        let end = last.min(next.pred_opt().unwrap());
        // Around month rollover the daily releases can precede the monthly file.
        let published_month = next.checked_add_days(Days::new(3)).unwrap() <= today;
        let monthly = published_month
            && interval != "1m"
            && (interval == "1d" || (end - cursor).num_days() >= 3);
        out.push(File {
            symbol: symbol.to_owned(),
            interval,
            date: if monthly { first_month } else { cursor },
            monthly,
        });
        cursor = if monthly {
            next
        } else {
            cursor.succ_opt().unwrap()
        };
    }
    out
}
fn parse(data: Vec<u8>, file: &File, step: i64) -> Result<Vec<Bar>> {
    let invalid = || unavailable("公开归档文件的格式或价格不正确");
    let mut archive = zip::ZipArchive::new(Cursor::new(data)).map_err(|_| invalid())?;
    if archive.len() != 1 {
        return Err(invalid());
    }
    let csv = archive.by_index(0).map_err(|_| invalid())?;
    if csv.name().map_err(|_| invalid())? != format!("{}.csv", file.name())
        || csv.size() > CSV_LIMIT
    {
        return Err(invalid());
    }
    let (start, end) = (millis(file.date), millis(file.end()));
    let mut contents = String::new();
    csv.take(CSV_LIMIT + 1)
        .read_to_string(&mut contents)
        .map_err(|_| invalid())?;
    if contents.len() as u64 > CSV_LIMIT {
        return Err(invalid());
    }
    let mut bars = Vec::new();
    let mut previous = start - 1;
    for (line_no, line) in contents.lines().enumerate() {
        if line_no == 0 && line.starts_with("open_time,") {
            continue;
        }
        let mut fields = line.split(',');
        let mut next = || fields.next().ok_or_else(invalid);
        let t = next()?.parse::<i64>().map_err(|_| invalid())?;
        let read_price =
            |s: &str| fixed(s.trim_end_matches('0').trim_end_matches('.')).map_err(|_| invalid());
        let price = |s: &str| {
            if s.contains('.') {
                read_price(s)
            } else {
                fixed(s).map_err(|_| invalid())
            }
        };
        let (open, high, low, close) = (
            price(next()?)?,
            price(next()?)?,
            price(next()?)?,
            price(next()?)?,
        );
        next()?; // Published mark prices have no traded volume.
        let close_time = next()?.parse::<i64>().map_err(|_| invalid())?;
        if t < start
            || t >= end
            || t <= previous
            || t % step != 0
            || close_time < t
            || close_time >= t + step
            || low > open.min(close)
            || high < open.max(close)
        {
            return Err(invalid());
        }
        previous = t;
        bars.push(Bar {
            t,
            through: close_time,
            open,
            high,
            low,
            close,
        });
    }
    if bars.is_empty() {
        return Err(invalid());
    }
    Ok(bars)
}

struct Group {
    bar: Bar,
    expected: i64,
    end: i64,
    complete: bool,
}
impl Archive {
    async fn file(&self, app: &App, file: File, step: i64) -> Part {
        self.files
            .get_with(file.clone(), self.download(app, file, step))
            .await
    }
    async fn download(&self, app: &App, file: File, step: i64) -> Part {
        let permit = tokio::time::timeout(
            Duration::from_secs(5),
            self.downloads.clone().acquire_owned(),
        )
        .await
        .map_err(|_| unavailable("公开归档读取繁忙，请稍后重试"))?
        .map_err(|_| unavailable("归档服务已关闭"))?;
        let period = if file.monthly { "monthly" } else { "daily" };
        let name = file.name() + ".zip";
        let url = format!(
            "{}/data/futures/um/{period}/markPriceKlines/{}/{}/{name}",
            self.origin.trim_end_matches('/'),
            file.symbol,
            file.interval
        );
        let http = app.upstream(&self.origin);
        let unavailable_file = || unavailable("暂时无法读取公开归档文件");
        let checksum = http
            .get(format!("{url}.CHECKSUM"))
            .send()
            .await
            .map_err(|_| unavailable_file())?;
        if checksum.status().as_u16() == 404 {
            return Ok(None);
        }
        if !checksum.status().is_success() {
            return Err(unavailable_file());
        }
        let proof = limited_body(checksum, 1024).await?;
        let fields = std::str::from_utf8(&proof)
            .unwrap_or_default()
            .split_whitespace()
            .collect::<Vec<_>>();
        if fields.len() != 2
            || fields[0].len() != 64
            || !fields[0].bytes().all(|b| b.is_ascii_hexdigit())
            || fields[1].trim_start_matches('*') != name
        {
            return Err(unavailable("公开归档校验清单不正确"));
        }
        let zip = http
            .get(&url)
            .send()
            .await
            .map_err(|_| unavailable_file())?;
        if !zip.status().is_success() {
            return Err(unavailable_file());
        }
        let bytes = limited_body(zip, 1024 * 1024).await?;
        if !digest(&bytes).eq_ignore_ascii_case(fields[0]) {
            return Err(unavailable("公开归档未通过 SHA-256 校验"));
        }
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            parse(bytes, &file, step).map(|rows| Some(Arc::new(rows)))
        })
        .await
        .map_err(|_| unavailable("公开归档读取中断"))?
    }
    pub async fn history(&self, app: &App, q: &History, seconds: i64) -> Result<Page> {
        ensure(
            SYMBOLS.contains(&q.symbol.as_str()),
            "该合约尚未开放公开标记价归档",
        )?;
        let span = seconds * 1000;
        let today = date(now_ms());
        let published_before = millis(today);
        let oldest = millis(NaiveDate::from_ymd_opt(2019, 1, 1).unwrap());
        let start = q.start_time.unwrap_or(oldest).max(oldest);
        let end = q
            .end_time
            .unwrap_or(published_before - 1)
            .min(published_before - 1);
        if start > end {
            return Ok(Page::default());
        }
        let window = (q.limit as i64 + 2) * span;
        let (lo, hi) = if q.start_time.is_some() {
            (start, end.min(start + window))
        } else {
            (start.max(end - window - 3 * DAY), end)
        };
        let (base, step) = base_interval(seconds);
        let first = date(lo);
        let last = date((group(hi, &q.interval, span).1 - 1).min(published_before - 1));
        let plan = files(&q.symbol, base, first, last, today);
        // Results are consumed in calendar order even when downloads finish out of order.
        let mut parts = stream::iter(plan)
            .map(|f| self.file(app, f, step))
            .buffered(4);
        let mut groups: BTreeMap<i64, Group> = BTreeMap::new();
        while let Some(part) = parts.next().await {
            let Some(rows) = part? else { continue };
            for &bar in rows.iter() {
                let (open, close) = group(bar.t, &q.interval, span);
                if open < lo || open > hi || close > published_before {
                    continue;
                }
                let group = groups.entry(open).or_insert(Group {
                    bar,
                    expected: open,
                    end: close,
                    complete: true,
                });
                group.complete &=
                    group.expected == bar.t && (span == step || bar.through == bar.t + step - 1);
                group.bar.high = group.bar.high.max(bar.high);
                group.bar.low = group.bar.low.min(bar.low);
                group.bar.close = bar.close;
                group.bar.through = bar.through;
                group.expected = bar.t + step;
            }
        }
        let mut complete = groups
            .into_iter()
            .filter(|(_, g)| g.complete && g.expected == g.end)
            .collect::<Vec<_>>();
        if q.start_time.is_some() {
            complete.truncate(q.limit)
        } else if complete.len() > q.limit {
            complete.drain(..complete.len() - q.limit);
        }
        let as_of = complete.last().map(|(_, g)| g.bar.through);
        let rows = complete
            .into_iter()
            .map(|(t, g)| {
                json!([
                    t,
                    fmt(g.bar.open),
                    fmt(g.bar.high),
                    fmt(g.bar.low),
                    fmt(g.bar.close),
                    "0"
                ])
            })
            .collect();
        Ok(Page {
            rows,
            as_of,
            ..Page::default()
        })
    }
}
