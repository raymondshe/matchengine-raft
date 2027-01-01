//! Rolling market statistics. Each local response reads the same committed SQLite snapshot.
use super::{Candle, Totals};
use crate::core::*;
use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use futures_util::TryStreamExt;
use moka::future::Cache;
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqliteConnection};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::sync::Semaphore;

const DAY: i64 = 86_400_000;
const FOUR_HOURS: i64 = 14_400_000;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Trade {
    seq: String,
    at_ms: i64,
    precision: &'static str,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Ticker {
    symbol: String,
    open_time: i64,
    close_time: i64,
    last_price: Option<String>,
    open_price: Option<String>,
    high_price: Option<String>,
    low_price: Option<String>,
    price_change_percent: Option<String>,
    volume: String,
    quote_volume: String,
    count: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_trade: Option<Trade>,
    #[serde(skip_serializing_if = "Option::is_none")]
    spark: Option<Vec<Option<String>>>,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Batch {
    source: String,
    checked_at: i64,
    rows: Vec<Ticker>,
    missing: Vec<String>,
}

type Response = Result<Arc<Batch>>;
pub struct Hub {
    local: Cache<String, Response>,
    public: Cache<Vec<String>, Response>,
    // If Binance removes a pair it rejects a multi-symbol request. Recover the other pairs
    // from one shared market-wide response, never one upstream request per unknown symbol.
    market: Cache<(), Result<Arc<BTreeMap<String, Ticker>>>>,
    prints: Cache<String, Result<Arc<serde_json::Value>>>,
    permits: Semaphore,
}
impl Default for Hub {
    fn default() -> Self {
        Self {
            local: Cache::builder()
                .max_capacity(2)
                .time_to_live(Duration::from_secs(1))
                .build(),
            public: Cache::builder()
                .max_capacity(96)
                .time_to_live(Duration::from_secs(8))
                .build(),
            market: Cache::builder()
                .max_capacity(1)
                .time_to_live(Duration::from_secs(30))
                .build(),
            prints: Cache::builder()
                .max_capacity(96)
                .time_to_live(Duration::from_secs(5))
                .build(),
            permits: Semaphore::new(4),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    source: String,
    symbols: Option<String>,
}

pub async fn list(
    State(app): State<App>,
    Query(q): Query<Request>,
) -> Result<Json<serde_json::Value>> {
    let mut symbols = Vec::new();
    if let Some(raw) = &q.symbols {
        ensure(raw.len() <= 1400, "请求的交易对过多")?;
        for symbol in raw.split(',') {
            super::valid_symbol(symbol)?;
            symbols.push(symbol.to_owned());
        }
        ensure(symbols.len() <= 64, "每次最多查询 64 个交易对")?;
        symbols.sort_unstable();
        symbols.dedup();
    }
    let batch = match q.source.as_str() {
        "venue-spot" | "venue-perp" => {
            for symbol in &symbols {
                super::local_base(&q.source, symbol)?;
            }
            app.tickers
                .local
                .get_with(q.source.clone(), async {
                    local_batch(&app, &q.source).await.map(Arc::new)
                })
                .await?
        }
        "spot" => {
            ensure(!symbols.is_empty(), "请选择公开现货交易对")?;
            app.tickers
                .public
                .get_with(symbols.clone(), async {
                    public_batch(&app, &symbols).await.map(Arc::new)
                })
                .await?
        }
        _ => return Err(bad("不支持的 24 小时行情来源")),
    };
    let rows: Vec<_> = batch
        .rows
        .iter()
        .filter(|row| symbols.is_empty() || symbols.binary_search(&row.symbol).is_ok())
        .collect();
    Ok(Json(
        serde_json::json!({"source":batch.source,"checkedAt":batch.checked_at,"serverTime":now_ms(),"rows":rows,"missing":batch.missing}),
    ))
}

fn merge(total: &mut Option<Candle>, part: Candle) {
    if let Some(c) = total {
        c.merge(part);
    } else {
        *total = Some(part);
    }
}

// Disjoint, aligned ranges use at most two partial hours and two partial minutes. No scan
// over a day of raw fills even at a high trading rate. End is exclusive, in whole seconds.
fn tiles(from: i64, until: i64, sizes: &[i64], out: &mut Vec<(i64, i64, i64)>) {
    if from >= until {
        return;
    }
    let span = sizes[0];
    let lo = (from + span - 1) / span * span;
    let hi = until / span * span;
    if lo >= hi {
        tiles(from, until, &sizes[1..], out);
    } else {
        tiles(from, lo, &sizes[1..], out);
        out.push((span, lo, hi));
        tiles(hi, until, &sizes[1..], out);
    }
}

async fn boundary_fills(
    c: &mut SqliteConnection,
    venue: &str,
    symbol: &str,
    second: i64,
    lo: i64,
    hi: i64,
    total: &mut Option<Candle>,
) -> Result<()> {
    let mut stream=sqlx::query("SELECT seq,price,quantity FROM fills
        WHERE venue=? AND symbol=? AND created=? AND COALESCE(subsecond_ms,0) BETWEEN ? AND ? ORDER BY seq")
        .bind(venue).bind(symbol).bind(second).bind(lo).bind(hi).fetch(&mut *c);
    while let Some(r) = stream.try_next().await? {
        let p: i64 = r.get("price");
        let q = i128::from(r.get::<i64, _>("quantity"));
        let key = (second * 1000, r.get("seq"));
        merge(
            total,
            Candle {
                time: 0,
                open: p,
                close: p,
                high: p,
                low: p,
                first: key,
                last: key,
                volume: q,
                totals: Totals {
                    trades: 1,
                    quote: q * i128::from(p) / i128::from(SCALE),
                    ..Default::default()
                },
            },
        );
    }
    Ok(())
}

async fn local_row(c: &mut SqliteConnection, venue: &str, symbol: &str, at: i64) -> Result<Ticker> {
    let start = at - DAY;
    let mut total = None;
    let mut spans = Vec::with_capacity(5);
    tiles(
        (start + 999) / 1000,
        (at + 1) / 1000,
        &[3600, 60, 1],
        &mut spans,
    );
    for (span, lo, hi) in spans {
        let mut parts=sqlx::query("SELECT 0 bucket,open,high,low,close,volume_hi,volume_lo,quote_hi,quote_lo,trades,aggressor,
            first_time*1000 first_ms,first_seq,last_time*1000 last_ms,last_seq FROM fill_bars
            WHERE venue=? AND symbol=? AND span=? AND opened>=? AND opened<?")
            .bind(venue).bind(symbol).bind(span).bind(lo).bind(hi).fetch(&mut *c);
        while let Some(r) = parts.try_next().await? {
            merge(&mut total, Candle::from_part(&r)?);
        }
    }
    if start % 1000 != 0 {
        boundary_fills(
            c,
            venue,
            symbol,
            start / 1000,
            start % 1000,
            999,
            &mut total,
        )
        .await?;
    }
    if at % 1000 != 999 {
        boundary_fills(c, venue, symbol, at / 1000, 0, at % 1000, &mut total).await?;
    }
    // Sequence defines the close within one exchange second. Reuse the interval's last
    // included fill when clock correction put a higher sequence just outside the window.
    let latest = if let Some(bar_last) = total.as_ref() {
        sqlx::query("SELECT seq,price,created,subsecond_ms FROM fills WHERE seq=?")
            .bind(bar_last.last.1)
            .fetch_optional(&mut *c)
            .await?
    } else {
        sqlx::query("SELECT seq,price,created,subsecond_ms FROM fills WHERE venue=? AND symbol=? AND created<=?
            AND created*1000+COALESCE(subsecond_ms,0)<=? ORDER BY created DESC,seq DESC LIMIT 1")
            .bind(venue).bind(symbol).bind(at / 1000).bind(at).fetch_optional(&mut *c).await?
    };
    let last_trade = latest.as_ref().map(|r| {
        let millis = r.get::<Option<i64>, _>("subsecond_ms");
        Trade {
            seq: r.get::<i64, _>("seq").to_string(),
            at_ms: r.get::<i64, _>("created") * 1000 + millis.unwrap_or(0),
            precision: if millis.is_some() { "ms" } else { "s" },
        }
    });
    let last_price = latest.as_ref().map(|r| fmt(r.get("price")));
    let first_slot = (at - 7 * DAY) / FOUR_HOURS;
    let mut spark = vec![None; (at / FOUR_HOURS - first_slot + 1) as usize];
    let mut hours=sqlx::query("SELECT b.close,b.last_time*1000+COALESCE(f.subsecond_ms,0) at_ms
          FROM fill_bars b JOIN fills f ON f.seq=b.last_seq WHERE b.venue=? AND b.symbol=? AND b.span=3600
          AND b.opened>=? AND b.opened<? ORDER BY b.opened,b.last_time,b.last_seq")
        .bind(venue).bind(symbol).bind((at-7*DAY)/3_600_000*3600).bind(at/3_600_000*3600).fetch(&mut *c);
    while let Some(r) = hours.try_next().await? {
        let ms: i64 = r.get("at_ms");
        if ms >= at - 7 * DAY {
            spark[(ms / FOUR_HOURS - first_slot) as usize] = Some(fmt(r.get("close")));
        }
    }
    if let Some(trade) = &last_trade
        && trade.at_ms >= at - 7 * DAY
    {
        spark[(trade.at_ms / FOUR_HOURS - first_slot) as usize] = last_price.clone();
    }
    let t = total.as_ref();
    Ok(Ticker {
        symbol: format!("{symbol}USDT"),
        open_time: start,
        close_time: at,
        last_price,
        last_trade,
        spark: Some(spark),
        open_price: t.map(|b| fmt(b.open)),
        high_price: t.map(|b| fmt(b.high)),
        low_price: t.map(|b| fmt(b.low)),
        price_change_percent: t.map(|b| {
            fmt_wide(
                (i128::from(b.close) - i128::from(b.open)) * 100 * i128::from(SCALE)
                    / i128::from(b.open),
            )
        }),
        count: t.map_or(0, |b| b.totals.trades).to_string(),
        volume: fmt_wide(t.map_or(0, |b| b.volume)),
        quote_volume: fmt_wide(t.map_or(0, |b| b.totals.quote)),
    })
}
async fn local_batch(app: &App, source: &str) -> Result<Batch> {
    let venue = source.trim_start_matches("venue-");
    let mut tx = app.db.begin().await?;
    let at = now_ms();
    let mut rows = Vec::new();
    for symbol in BASES {
        rows.push(local_row(&mut tx, venue, symbol, at).await?);
    }
    tx.commit().await?;
    Ok(Batch {
        source: source.to_owned(),
        checked_at: at,
        rows,
        missing: Vec::new(),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Wire {
    symbol: String,
    open_time: i64,
    close_time: i64,
    open_price: String,
    last_price: String,
    high_price: String,
    low_price: String,
    price_change_percent: String,
    volume: String,
    quote_volume: String,
    count: u64,
}
fn decimal(value: &str, signed: bool) -> Option<f64> {
    let digits = if signed {
        value.strip_prefix('-').unwrap_or(value)
    } else {
        value
    };
    let (whole, frac) = digits.split_once('.').unwrap_or((digits, ""));
    if whole.is_empty()
        || value.len() > 48
        || whole.len() > 40
        || frac.len() > 16
        || !whole
            .bytes()
            .chain(frac.bytes())
            .all(|c| c.is_ascii_digit())
        || digits.ends_with('.')
    {
        return None;
    }
    value.parse::<f64>().ok().filter(|n| n.is_finite())
}
impl Wire {
    fn ticker(self, at: i64) -> Option<Ticker> {
        let p = decimal(&self.last_price, false)?;
        let o = decimal(&self.open_price, false)?;
        let h = decimal(&self.high_price, false)?;
        let l = decimal(&self.low_price, false)?;
        let vol = decimal(&self.volume, false)?;
        let quote = decimal(&self.quote_volume, false)?;
        decimal(&self.price_change_percent, true)?;
        if self.open_time <= 0
            || self.close_time < self.open_time
            || self.close_time > at + 5_000
            || (self.count > 0 && (l <= 0.0 || h < l || p < l || p > h || o < l || o > h))
            || (self.count == 0 && (vol != 0.0 || quote != 0.0))
        {
            return None;
        }
        let traded = self.count > 0;
        Some(Ticker {
            symbol: self.symbol,
            open_time: self.open_time,
            close_time: self.close_time,
            last_price: (p > 0.).then_some(self.last_price),
            open_price: traded.then_some(self.open_price),
            high_price: traded.then_some(self.high_price),
            low_price: traded.then_some(self.low_price),
            price_change_percent: traded.then_some(self.price_change_percent),
            volume: self.volume,
            quote_volume: self.quote_volume,
            count: self.count.to_string(),
            last_trade: None,
            spark: None,
        })
    }
}
async fn public_rows(
    app: &App,
    path: &str,
    params: &[(&str, String)],
    max_bytes: usize,
) -> Result<Option<Vec<serde_json::Value>>> {
    let _permit = tokio::time::timeout(Duration::from_secs(2), app.tickers.permits.acquire())
        .await
        .map_err(|_| unavailable("公开行情繁忙"))?
        .map_err(|_| unavailable("行情服务已关闭"))?;
    let origin =
        std::env::var("INDEX_ORIGIN").unwrap_or_else(|_| "https://data-api.binance.vision".into());
    let res = app
        .upstream(&origin)
        .get(format!("{}{path}", origin.trim_end_matches('/')))
        .query(params)
        .send()
        .await
        .map_err(|_| unavailable("暂时无法连接币安现货行情"))?;
    if res.status() == StatusCode::BAD_REQUEST && !params.is_empty() {
        let msg: serde_json::Value =
            serde_json::from_slice(&limited_body(res, 8192).await?).unwrap_or_default();
        if msg["code"].as_i64() == Some(-1121) {
            return Ok(None);
        }
        return Err(unavailable("公开行情参数被上游拒绝"));
    }
    if !res.status().is_success() {
        let status = match res.status().as_u16() {
            418 | 429 => StatusCode::TOO_MANY_REQUESTS,
            451 => StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS,
            _ => StatusCode::BAD_GATEWAY,
        };
        return Err(Error(status, "公开现货行情暂不可用".into()));
    }
    let bytes = limited_body(res, max_bytes).await?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| unavailable("公开行情格式无效"))
}
async fn fetch_public(
    app: &App,
    symbols: Option<&[String]>,
) -> Result<Option<BTreeMap<String, Ticker>>> {
    let params = symbols.map(|s| ("symbols", serde_json::json!(s).to_string()));
    let max_bytes = if symbols.is_some() {
        128 * 1024
    } else {
        8 * 1024 * 1024
    };
    let Some(values) =
        public_rows(app, "/api/v3/ticker/24hr", params.as_slice(), max_bytes).await?
    else {
        return Ok(None);
    };
    let mut rows = BTreeMap::new();
    let at = now_ms();
    for value in values {
        if let Ok(raw) = serde_json::from_value::<Wire>(value)
            && let Some(t) = raw.ticker(at)
            && symbols.is_none_or(|s| s.binary_search(&t.symbol).is_ok())
        {
            rows.insert(t.symbol.clone(), t);
        }
    }
    Ok(Some(rows))
}
async fn public_batch(app: &App, symbols: &[String]) -> Result<Batch> {
    let mut found = BTreeMap::new();
    let mut first_error = None;
    let mut received = false;
    for part in symbols.chunks(20) {
        match fetch_public(app, Some(part)).await {
            Ok(Some(rows)) => {
                received = true;
                found.extend(rows);
            }
            Ok(None) => {
                // A delisted symbol invalidates the whole targeted request. The shared
                // catalogue covers the entire original query, including subsequent chunks.
                let all = app
                    .tickers
                    .market
                    .get_with((), async {
                        fetch_public(app, None)
                            .await?
                            .map(Arc::new)
                            .ok_or_else(|| unavailable("公开行情清单不可用"))
                    })
                    .await;
                match all {
                    Ok(rows) => {
                        received = true;
                        for s in symbols {
                            if let Some(row) = rows.get(s) {
                                found.entry(s.clone()).or_insert_with(|| row.clone());
                            }
                        }
                    }
                    Err(error) => {
                        first_error = Some(error);
                    }
                }
                break;
            }
            Err(error) => {
                let stop = matches!(
                    error.0,
                    StatusCode::TOO_MANY_REQUESTS | StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS
                );
                if first_error.is_none() || stop {
                    first_error = Some(error);
                }
                if stop {
                    break;
                }
            }
        }
    }
    if !received && let Some(error) = first_error {
        return Err(error);
    }
    let missing = symbols
        .iter()
        .filter(|s| !found.contains_key(*s))
        .cloned()
        .collect();
    Ok(Batch {
        source: "spot".into(),
        checked_at: now_ms(),
        rows: found.into_values().collect(),
        missing,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TradesRequest {
    source: String,
    symbol: String,
}

pub async fn trades(
    State(app): State<App>,
    Query(q): Query<TradesRequest>,
) -> Result<Json<serde_json::Value>> {
    ensure(q.source == "spot", "请选择公开现货市场")?;
    super::valid_symbol(&q.symbol)?;
    let tape = app.tickers.prints.get_with(q.symbol.clone(), async {
        let params = [("symbol", q.symbol.clone()), ("limit", "22".to_owned())];
        let rows = public_rows(&app, "/api/v3/aggTrades", &params, 64*1024).await?
            .ok_or_else(|| bad("公开现货交易对不存在"))?;
        let checked = now_ms();
        let mut previous = None;
        let mut tape = Vec::with_capacity(rows.len().min(22));
        let invalid = || unavailable("公开逐笔成交格式无效");
        if rows.len() > 22 { return Err(invalid()); }
        for row in rows {
            let id = row["a"].as_u64().ok_or_else(invalid)?;
            let time = row["T"].as_i64().ok_or_else(invalid)?;
            let price = row["p"].as_str().ok_or_else(invalid)?;
            let qty = row["q"].as_str().ok_or_else(invalid)?;
            let maker = row["m"].as_bool().ok_or_else(invalid)?;
            if time <= 0 || time > checked + 5000 || previous.is_some_and(|(seq,at)| id <= seq || time < at)
                || decimal(price,false).is_none_or(|v| v<=0.) || decimal(qty,false).is_none_or(|v| v<=0.) {
                return Err(invalid());
            }
            previous=Some((id,time));
            tape.push(serde_json::json!([time,price,qty,maker,id.to_string()]));
        }
        tape.reverse();
        Ok(Arc::new(serde_json::json!({"source":"spot","symbol":q.symbol,"checkedAt":checked,"rows":tape})))
    }).await?;
    Ok(Json(tape.as_ref().clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Connection;

    #[test]
    fn tiling_covers_every_second_once() {
        for lo in [0, 1, 59, 60, 3599, 3600, 3601] {
            for len in [0, 1, 2, 59, 60, 61, 3599, 3600, 3601, 86398, 86400] {
                let mut spans = Vec::new();
                tiles(lo, lo + len, &[3600, 60, 1], &mut spans);
                let mut cursor = lo;
                for (span, start, end) in spans {
                    assert_eq!(cursor, start);
                    assert!(end > start && start % span == 0 && end % span == 0);
                    cursor = end;
                }
                assert_eq!(cursor, lo + len);
            }
        }
    }

    #[tokio::test]
    async fn rolling_window_edges_and_history_use_exchange_fills() {
        let mut db = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql("CREATE TABLE orders(id TEXT,seq INTEGER,venue TEXT,symbol TEXT,side TEXT);
            CREATE TABLE fills(seq INTEGER PRIMARY KEY,buy TEXT,sell TEXT,venue TEXT,symbol TEXT,price INTEGER,
            quantity INTEGER,created INTEGER,taker_side TEXT,subsecond_ms INTEGER);
            CREATE INDEX fills_chart_time ON fills(venue,symbol,created,seq);").execute(&mut db).await.unwrap();
        sqlx::raw_sql(include_str!("../../candle_schema.sql"))
            .execute(&mut db)
            .await
            .unwrap();
        let at = 1_790_000_123_499;
        let start = at - DAY;
        for (ms, price, precise) in [
            (at - 8 * DAY, 10, true),
            (at - 3 * DAY, 70, true),
            (start - 1, 40, true),
            (start, 100, true),
            ((start / 1000 + 3691) * 1000, 120, false),
            (at - 1200, 90, true),
            (at, 110, true),
            (at + 1, 180, true),
        ] {
            sqlx::query(
                "INSERT INTO fills(venue,symbol,price,quantity,created,taker_side,subsecond_ms)
                VALUES('spot','ETH',?,25000000,?,'buy',?)",
            )
            .bind(price * SCALE)
            .bind(ms / 1000)
            .bind(precise.then_some(ms % 1000))
            .execute(&mut db)
            .await
            .unwrap();
        }
        let r = local_row(&mut db, "spot", "ETH", at).await.unwrap();
        assert_eq!(
            (
                r.open_price.as_deref(),
                r.high_price.as_deref(),
                r.low_price.as_deref(),
                r.last_price.as_deref()
            ),
            (Some("100"), Some("120"), Some("90"), Some("110"))
        );
        assert_eq!(
            (
                r.count.as_str(),
                r.volume.as_str(),
                r.quote_volume.as_str(),
                r.price_change_percent.as_deref()
            ),
            ("4", "1", "105", Some("10"))
        );
        let last = r.last_trade.unwrap();
        assert_eq!(
            (last.seq.as_str(), last.at_ms, last.precision),
            ("7", at, "ms")
        );
        let spark = r.spark.unwrap();
        assert_eq!(spark.len(), 43);
        assert!(
            spark.iter().any(|v| v.as_deref() == Some("70")) && spark.iter().any(Option::is_none)
        );
        assert_eq!(spark.last().unwrap().as_deref(), Some("110"));
        let old = local_row(&mut db, "spot", "ETH", at + 2 * DAY)
            .await
            .unwrap();
        assert_eq!(
            (
                old.last_price.as_deref(),
                old.open_price,
                old.count.as_str(),
                old.quote_volume.as_str()
            ),
            (Some("180"), None, "0", "0")
        );
        let other = local_row(&mut db, "perp", "ETH", at).await.unwrap();
        assert!(
            other.last_price.is_none()
                && other.last_trade.is_none()
                && other.spark.unwrap().iter().all(Option::is_none)
        );
        let legacy = local_row(&mut db, "spot", "ETH", (start / 1000 + 3692) * 1000)
            .await
            .unwrap()
            .last_trade
            .unwrap();
        assert_eq!(
            (legacy.seq.as_str(), legacy.precision, legacy.at_ms % 1000),
            ("5", "s", 0)
        );
        for (fraction, price) in [(499, 77), (498, 66)] {
            sqlx::query(
                "INSERT INTO fills(venue,symbol,price,quantity,created,taker_side,subsecond_ms)
                VALUES('spot','SOL',?,100000000,?,'buy',?)",
            )
            .bind(price * SCALE)
            .bind(start / 1000)
            .bind(fraction)
            .execute(&mut db)
            .await
            .unwrap();
        }
        let edge = local_row(&mut db, "spot", "SOL", at).await.unwrap();
        assert_eq!(
            (
                edge.count.as_str(),
                edge.open_price.as_deref(),
                edge.last_price.as_deref(),
                edge.last_trade.unwrap().at_ms
            ),
            ("1", Some("77"), Some("77"), start)
        );
    }
}
