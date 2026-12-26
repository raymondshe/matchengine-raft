pub(super) mod tickers;
use crate::core::*;
use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use futures_util::TryStreamExt;
use moka::{Expiry, future::Cache as SharedCache};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, sqlite::SqliteRow};
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

#[derive(Deserialize, Clone, Hash, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct History {
    pub source: String,
    pub symbol: String,
    pub interval: String,
    pub start_time: Option<i64>,
    pub end_time: Option<i64>,
    #[serde(default = "page_size")]
    pub limit: usize,
    #[serde(default)]
    details: bool,
    #[serde(default)]
    activity: bool,
}
fn page_size() -> usize {
    320
}

#[derive(Default)]
pub struct Page {
    pub rows: Vec<Value>,
    pub as_of: Option<i64>,
    pub as_of_precision: Option<&'static str>,
    pub activity: BTreeMap<i64, TradeActivity>,
}

#[derive(Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TradeActivity {
    trades: String,
    quote_volume: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    taker_buy_volume: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    taker_buy_quote_volume: Option<String>,
}

impl TradeActivity {
    pub fn trade_count(&self) -> Option<u64> {
        self.trades.parse().ok()
    }
}

pub fn period(s: &str) -> Result<i64> {
    Ok(match s {
        "1s" => 1,
        "1m" => 60,
        "3m" => 180,
        "5m" => 300,
        "15m" => 900,
        "30m" => 1800,
        "1h" => 3600,
        "2h" => 7200,
        "4h" => 14400,
        "6h" => 21600,
        "8h" => 28800,
        "12h" => 43200,
        "1d" => 86400,
        "3d" => 259200,
        "1w" => 604800,
        "1M" => 31 * 86400,
        _ => return Err(bad("K 线周期无效")),
    })
}

type Cached = Result<Arc<Page>>;
struct PageExpiry;
impl Expiry<History, Cached> for PageExpiry {
    fn expire_after_create(&self, q: &History, result: &Cached, _: Instant) -> Option<Duration> {
        let interval = period(&q.interval).unwrap_or(1);
        let seconds = match result {
            Err(e) if e.0 == StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS => 60,
            Err(e) if e.0 == StatusCode::TOO_MANY_REQUESTS => 15,
            Err(_) => 2,
            Ok(_) if q.source == "mark-archive" => 120,
            Ok(_) if q.end_time.is_some_and(|end| end / 1000 + interval < now()) => 1800,
            Ok(_) if interval == 1 => 1,
            Ok(_) => 8,
        };
        Some(Duration::from_secs(seconds))
    }
}
pub struct Cache {
    pages: SharedCache<History, Cached>,
    requests: Semaphore,
}
impl Default for Cache {
    fn default() -> Self {
        Self {
            pages: SharedCache::builder()
                .max_capacity(256)
                .expire_after(PageExpiry)
                .build(),
            requests: Semaphore::new(12),
        }
    }
}

#[derive(Default)]
struct Totals {
    trades: i128,
    quote: i128,
    buy_base: i128,
    buy_quote: i128,
    unknown_side: bool,
}
impl Totals {
    fn details(&self) -> TradeActivity {
        TradeActivity {
            trades: self.trades.to_string(),
            quote_volume: fmt_wide(self.quote),
            taker_buy_volume: (!self.unknown_side).then(|| fmt_wide(self.buy_base)),
            taker_buy_quote_volume: (!self.unknown_side).then(|| fmt_wide(self.buy_quote)),
        }
    }
}

struct Candle {
    time: i64,
    open: i64,
    high: i64,
    low: i64,
    close: i64,
    volume: i128,
    first: (i64, i64),
    last: (i64, i64),
    totals: Totals,
}
pub fn amount_words(row: &SqliteRow, high: &str, low: &str) -> Result<i128> {
    Ok(
        i128::from(row.try_get::<i64, _>(high)?) * 1_000_000_000_000_000_000
            + i128::from(row.try_get::<i64, _>(low)?),
    )
}
impl Candle {
    fn from_part(row: &SqliteRow) -> Result<Self> {
        let side: i64 = row.try_get("aggressor")?;
        let volume = amount_words(row, "volume_hi", "volume_lo")?;
        let quote = amount_words(row, "quote_hi", "quote_lo")?;
        Ok(Self {
            time: row.try_get("bucket")?,
            open: row.try_get("open")?,
            high: row.try_get("high")?,
            low: row.try_get("low")?,
            close: row.try_get("close")?,
            volume,
            first: (row.try_get("first_ms")?, row.try_get("first_seq")?),
            last: (row.try_get("last_ms")?, row.try_get("last_seq")?),
            totals: Totals {
                trades: i128::from(row.try_get::<i64, _>("trades")?),
                quote,
                buy_base: if side == 1 { volume } else { 0 },
                buy_quote: if side == 1 { quote } else { 0 },
                unknown_side: side == 0,
            },
        })
    }
    fn merge(&mut self, next: Self) {
        if next.first < self.first {
            self.open = next.open;
            self.first = next.first;
        }
        if next.last > self.last {
            self.close = next.close;
            self.last = next.last;
        }
        self.high = self.high.max(next.high);
        self.low = self.low.min(next.low);
        self.volume += next.volume;
        self.totals.trades += next.totals.trades;
        self.totals.quote += next.totals.quote;
        self.totals.buy_base += next.totals.buy_base;
        self.totals.buy_quote += next.totals.buy_quote;
        self.totals.unknown_side |= next.totals.unknown_side;
    }
    fn into_row(self) -> Value {
        json!([
            self.time * 1000,
            fmt(self.open),
            fmt(self.high),
            fmt(self.low),
            fmt(self.close),
            fmt_wide(self.volume)
        ])
    }
}

pub fn local_base<'a>(source: &str, symbol: &'a str) -> Result<&'a str> {
    let base = symbol
        .strip_suffix("USDT")
        .ok_or_else(|| bad("站内仅支持 USDT 市场"))?;
    ensure(
        match source {
            "venue-mark" | "venue-margin-mark" | "venue-index" | "venue-perp" | "venue-spot" => {
                BASES.contains(&base)
            }
            _ => false,
        },
        "站内暂未开放该市场",
    )?;
    Ok(base)
}

pub(super) fn base_span(seconds: i64) -> i64 {
    if seconds >= 86400 {
        86400
    } else if seconds >= 3600 {
        3600
    } else if seconds >= 60 {
        60
    } else {
        1
    }
}

pub(super) async fn local(app: &App, q: &History, seconds: i64, activity: bool) -> Result<Page> {
    let base = local_base(&q.source, &q.symbol)?;
    let reference =
        crate::trade::references::series_table(&q.source).map(|t| format!("{t} WHERE symbol=?"));
    let marks = reference.is_some();
    let perp = q.source == "venue-perp";
    let timestamp = if marks {
        "(observed_ms/1000)"
    } else {
        "opened"
    };
    let bucket = match q.interval.as_str() {
        "1M" => format!("CAST(strftime('%s',{timestamp},'unixepoch','start of month') AS INTEGER)"),
        "1w" => format!("(({timestamp}+259200)/604800*604800-259200)"),
        _ => format!("{timestamp}/{seconds}*{seconds}"),
    };
    let start = q.start_time.unwrap_or(0);
    let end = q.end_time.unwrap_or_else(now_ms);
    let ascending = q.start_time.is_some();
    let direction = if ascending { "ASC" } else { "DESC" };
    let (fields, table, clock, lower, upper) = if let Some(table) = &reference {
        (
            "price AS open,price AS high,price AS low,price AS close,0 AS volume_hi,0 AS volume_lo,
             0 AS quote_hi,0 AS quote_lo,0 AS trades,0 AS aggressor,observed_ms AS first_ms,
             0 AS first_seq,observed_ms AS last_ms,0 AS last_seq",
            table.as_str(),
            "observed_ms",
            start,
            end + (seconds + 1) * 1000,
        )
    } else {
        (
            "open,high,low,close,volume_hi,volume_lo,quote_hi,quote_lo,trades,aggressor,
             first_time*1000 AS first_ms,first_seq,last_time*1000 AS last_ms,last_seq",
            "fill_bars WHERE symbol=? AND venue=? AND span=?",
            "opened",
            start / 1000,
            end / 1000 + seconds + 1,
        )
    };
    let sql = format!(
        "SELECT {bucket} AS bucket,{fields} FROM {table} AND {clock}>=? AND {clock}<? AND ({bucket})*1000 BETWEEN ? AND ? ORDER BY {clock} {direction}"
    );
    let mut query = sqlx::query(&sql).bind(base);
    if !marks {
        query = query
            .bind(if perp { "perp" } else { "spot" })
            .bind(base_span(seconds));
    }
    let mut reader = app.db.begin().await?;
    let mut parts = query
        .bind(lower)
        .bind(upper)
        .bind(start)
        .bind(end)
        .fetch(&mut *reader);
    let mut candles: Vec<Candle> = Vec::with_capacity(q.limit);
    while let Some(row) = parts.try_next().await? {
        let next = Candle::from_part(&row)?;
        if let Some(current) = candles.last_mut()
            && current.time == next.time
        {
            current.merge(next);
        } else if candles.len() == q.limit {
            break;
        } else {
            candles.push(next);
        }
    }
    drop(parts);
    if !ascending {
        candles.reverse();
    }
    // Read the timestamp of the closing execution in the same SQLite snapshot. One primary-key
    // lookup per page keeps old materialized bars and same-second matching order intact.
    let mut as_of = candles.last().map(|b| b.last.0);
    let mut as_of_precision = None;
    if !marks && let Some(bar) = candles.last() {
        let ms: Option<i64> = sqlx::query_scalar("SELECT subsecond_ms FROM fills WHERE seq=?")
            .bind(bar.last.1)
            .fetch_one(&mut *reader)
            .await?;
        as_of = Some(bar.last.0 + ms.unwrap_or(0));
        as_of_precision = Some(if ms.is_some() { "ms" } else { "s" });
    }
    reader.commit().await?;
    Ok(Page {
        as_of,
        as_of_precision,
        activity: if activity && !marks {
            candles
                .iter()
                .map(|b| (b.time * 1000, b.totals.details()))
                .collect()
        } else {
            BTreeMap::new()
        },
        rows: candles.into_iter().map(Candle::into_row).collect(),
    })
}

// Fold only newly accepted samples into the live risk candle, including late reconnects.
pub(super) async fn mark_tail(
    app: &App,
    q: &History,
    seconds: i64,
    after: i64,
    through: i64,
    last: &Value,
) -> Result<Option<Page>> {
    let base = local_base(&q.source, &q.symbol)?;
    let table =
        crate::trade::references::series_table(&q.source).ok_or_else(|| bad("参考价来源无效"))?;
    let samples:Vec<(i64,i64)> = sqlx::query_as(&format!("SELECT observed_ms,price FROM {table} WHERE symbol=? AND observed_ms>? AND observed_ms<=? ORDER BY observed_ms LIMIT 513"))
        .bind(base).bind(after).bind(through).fetch_all(&app.db).await?;
    if samples.len() > 512 {
        return Ok(None);
    }
    let price = |i: usize| {
        last[i]
            .as_str()
            .ok_or_else(|| unavailable("标记价字段错误"))
            .and_then(fixed)
    };
    let mut time = last[0]
        .as_i64()
        .ok_or_else(|| unavailable("标记价时间无效"))?;
    let mut ohlc = [price(1)?, price(2)?, price(3)?, price(4)?];
    let mut page = Page::default();
    let mut dirty = false;
    let row =
        |time: i64, v: [i64; 4]| json!([time, fmt(v[0]), fmt(v[1]), fmt(v[2]), fmt(v[3]), "0"]);
    for (stamp, px) in samples {
        let bucket = match q.interval.as_str() {
            "1M" => {
                use chrono::Datelike;
                let date = chrono::DateTime::from_timestamp_millis(stamp)
                    .ok_or_else(|| bad("标记价日期无效"))?
                    .date_naive();
                date.with_day(1)
                    .and_then(|d| d.and_hms_opt(0, 0, 0))
                    .ok_or_else(|| bad("标记价日期无效"))?
                    .and_utc()
                    .timestamp_millis()
            }
            "1w" => ((stamp / 1000 + 259200) / 604800 * 604800 - 259200) * 1000,
            _ => stamp / (seconds * 1000) * (seconds * 1000),
        };
        if bucket != time {
            if dirty {
                page.rows.push(row(time, ohlc));
            }
            time = bucket;
            ohlc = [px; 4];
        } else {
            ohlc[1] = ohlc[1].max(px);
            ohlc[2] = ohlc[2].min(px);
            ohlc[3] = px;
        }
        dirty = true;
        page.as_of = Some(stamp);
    }
    if dirty {
        page.rows.push(row(time, ohlc));
    }
    Ok(Some(page))
}

// Compare upstream decimal strings without converting quantities to binary floating point.
fn magnitude(s: &str) -> Option<(usize, &str, &str)> {
    let (whole, fraction) = s.split_once('.').unwrap_or((s, ""));
    if s.len() > 64
        || whole.is_empty()
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let integer = whole.trim_start_matches('0');
    Some((integer.len(), integer, fraction.trim_end_matches('0')))
}
fn public_activity(row: &[Value]) -> Option<TradeActivity> {
    let amount = |index: usize| row.get(index)?.as_str().filter(|s| magnitude(s).is_some());
    let base = amount(5)?;
    let quote = amount(7)?;
    let trades = row.get(8)?.as_u64()?;
    let zero = magnitude("0");
    if (trades == 0) != (magnitude(base) == zero) || (trades == 0 && magnitude(quote) != zero) {
        return None;
    }
    let side = amount(9)
        .zip(amount(10))
        .filter(|(b, q)| magnitude(b) <= magnitude(base) && magnitude(q) <= magnitude(quote));
    Some(TradeActivity {
        trades: trades.to_string(),
        quote_volume: quote.to_owned(),
        taker_buy_volume: side.map(|(b, _)| b.to_owned()),
        taker_buy_quote_volume: side.map(|(_, q)| q.to_owned()),
    })
}

pub(super) async fn public(app: &App, q: &History) -> Result<Page> {
    let (origin, path) = if q.source == "spot" {
        (
            std::env::var("INDEX_ORIGIN")
                .unwrap_or_else(|_| "https://data-api.binance.vision".into()),
            "/api/v3/klines",
        )
    } else {
        (
            std::env::var("FUTURES_MARKET_ORIGIN")
                .unwrap_or_else(|_| "https://fapi.binance.com".into()),
            "/fapi/v1/markPriceKlines",
        )
    };
    let _permit = tokio::time::timeout(Duration::from_secs(2), app.candle_cache.requests.acquire())
        .await
        .map_err(|_| unavailable("公开行情请求繁忙，请稍后重试"))?
        .map_err(|_| unavailable("行情服务已关闭"))?;
    let mut request = app
        .upstream(&origin)
        .get(format!("{}{path}", origin.trim_end_matches('/')))
        .query(&[("symbol", &q.symbol), ("interval", &q.interval)])
        .query(&[("limit", q.limit)]);
    if let Some(t) = q.start_time {
        request = request.query(&[("startTime", t)]);
    }
    if let Some(t) = q.end_time {
        request = request.query(&[("endTime", t)]);
    }
    let response = request
        .send()
        .await
        .map_err(|_| unavailable("公开 K 线服务暂时无法连接"))?;
    match response.status().as_u16() {
        451 => {
            return Err(Error(
                StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS,
                "当前地区无法访问该实时行情接口".into(),
            ));
        }
        418 | 429 => {
            return Err(Error(
                StatusCode::TOO_MANY_REQUESTS,
                "行情服务达到请求限额，请稍后重试".into(),
            ));
        }
        200 => {}
        _ => return Err(unavailable("公开 K 线服务当前无法提供此段数据")),
    }
    let raw: Vec<Vec<Value>> = serde_json::from_slice(&limited_body(response, 1024 * 1024).await?)
        .map_err(|_| unavailable("公开 K 线数据格式错误"))?;
    if raw.len() > q.limit {
        return Err(unavailable("行情页超出范围"));
    }
    public_rows(q, raw, now_ms())
}

pub(super) fn public_rows(q: &History, raw: Vec<Vec<Value>>, fetched: i64) -> Result<Page> {
    let mut page = Page::default();
    let mut previous = -1;
    let interval_ms = period(&q.interval)? * 1000;
    for mut row in raw {
        let invalid = || unavailable("行情来源返回了不完整或异常的 K 线");
        let open = row.first().and_then(Value::as_i64).ok_or_else(invalid)?;
        let close = row.get(6).and_then(Value::as_i64).ok_or_else(invalid)?;
        if open <= previous
            || open > fetched
            || q.start_time.is_some_and(|s| open < s)
            || q.end_time.is_some_and(|e| open > e)
        {
            return Err(invalid());
        }
        let next = if q.interval == "1M" {
            use chrono::Datelike;
            let start = chrono::DateTime::from_timestamp_millis(open).ok_or_else(invalid)?;
            if start.day() != 1 || open % 86_400_000 != 0 {
                return Err(invalid());
            }
            start
                .checked_add_months(chrono::Months::new(1))
                .ok_or_else(invalid)?
                .timestamp_millis()
        } else {
            open + interval_ms
        };
        // Some published historical candles end early. Preserve their reported close time.
        if close < open || close >= next {
            return Err(invalid());
        }
        let n = |i: usize| {
            row[i]
                .as_f64()
                .or_else(|| row[i].as_str()?.parse::<f64>().ok())
                .filter(|n| n.is_finite())
                .ok_or_else(invalid)
        };
        let (o, h, l, c) = (n(1)?, n(2)?, n(3)?, n(4)?);
        if l <= 0.0 || l > o.min(c) || h < o.max(c) || (q.source == "spot" && n(5)? < 0.0) {
            return Err(invalid());
        }
        if q.source == "spot"
            && let Some(activity) = public_activity(&row)
        {
            page.activity.insert(open, activity);
        }
        previous = open;
        row.truncate(6);
        if q.source == "mark" {
            row[5] = json!("0");
        }
        page.rows.push(Value::Array(row));
        page.as_of = Some(close.min(fetched));
    }
    Ok(page)
}

impl History {
    pub fn latest(source: String, symbol: String, interval: String) -> Self {
        Self {
            source,
            symbol,
            interval,
            start_time: None,
            end_time: None,
            limit: page_size(),
            details: false,
            activity: false,
        }
    }
}

pub(super) fn valid_symbol(symbol: &str) -> Result<()> {
    ensure(
        (5..=22).contains(&symbol.len())
            && symbol
                .bytes()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()),
        "交易对格式错误",
    )
}

pub(super) async fn read_page(app: &App, q: &History, activity: bool) -> Result<Arc<Page>> {
    let seconds = period(&q.interval)?;
    ensure((1..=500).contains(&q.limit), "每页最多 500 根 K 线")?;
    valid_symbol(&q.symbol)?;
    ensure(
        q.start_time
            .iter()
            .chain(q.end_time.iter())
            .all(|t| (0..=4102444800000).contains(t))
            && q.start_time.zip(q.end_time).is_none_or(|(s, e)| s <= e),
        "日期范围无效",
    )?;
    Ok(match q.source.as_str() {
        "venue-spot" | "venue-perp" | "venue-mark" | "venue-margin-mark" | "venue-index" => {
            Arc::new(local(app, q, seconds, activity).await?)
        }
        "spot" | "mark" | "mark-archive" if q.source == "spot" || seconds >= 60 => {
            app.candle_cache
                .pages
                .get_with(q.clone(), async {
                    if q.source == "mark-archive" {
                        app.archive.history(app, q, seconds).await
                    } else {
                        public(app, q).await
                    }
                    .map(Arc::new)
                })
                .await?
        }
        _ => return Err(bad("行情来源或周期不支持")),
    })
}

pub(super) fn status(q: &History, empty: bool, as_of: Option<i64>) -> &'static str {
    if empty {
        "empty"
    } else if q.source == "mark-archive" {
        "published"
    } else if q.end_time.is_some() {
        "history"
    } else if matches!(q.source.as_str(), "venue-spot" | "venue-perp") {
        "trades"
    } else if as_of.is_some_and(crate::trade::fresh_mark) {
        "live"
    } else {
        "delayed"
    }
}

pub(super) async fn reference_info(app: &App, q: &History) -> Result<Option<Value>> {
    if crate::trade::references::series_table(&q.source).is_none() {
        return Ok(None);
    }
    let symbol = local_base(&q.source, &q.symbol)?;
    let (legacy, switched): (i64, i64) =
        sqlx::query_as("SELECT legacy_ms,switched_ms FROM reference_cutovers WHERE symbol=?")
            .bind(symbol)
            .fetch_one(&app.db)
            .await?;
    let source = if q.source == "venue-margin-mark" {
        "spot-ticker"
    } else {
        crate::trade::references::Feed::perpetual(app).source()
    };
    Ok(Some(
        json!({"source":source,"legacyThroughMs":if q.source=="venue-index"{0}else{legacy},"switchedAtMs":switched}),
    ))
}

pub async fn history(State(app): State<App>, Query(mut q): Query<History>) -> Result<Json<Value>> {
    let details = std::mem::take(&mut q.details);
    let activity = std::mem::take(&mut q.activity) && details;
    let page = read_page(&app, &q, activity).await?;
    if !details {
        return Ok(Json(Value::Array(page.rows.clone())));
    }
    let status = status(&q, page.rows.is_empty(), page.as_of);
    let mut body = json!({"rows":page.rows,"source":q.source,"asOf":page.as_of,"status":status});
    if let Some(reference) = reference_info(&app, &q).await? {
        body["reference"] = reference;
    }
    if let Some(precision) = page.as_of_precision {
        body["asOfPrecision"] = json!(precision);
    }
    if activity {
        body["activity"] = json!(page.activity);
    }
    Ok(Json(body))
}
