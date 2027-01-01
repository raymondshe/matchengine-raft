use crate::{candles, core::*};
use axum::http::StatusCode;
use moka::{Expiry, future::Cache};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

pub const DAY: i64 = 86_400_000;
pub const PAGE: i64 = 512;

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct Topic {
    pub source: String,
    pub symbol: String,
    pub metric: String,
}
impl Topic {
    pub fn new(source: &str, symbol: &str, metric: &str) -> Result<Self> {
        candles::valid_symbol(symbol)?;
        ensure(matches!(metric, "price" | "day"), "不支持的行情指标")?;
        match source {
            "spot" => (),
            "mark" => ensure(symbol.ends_with("USDT"), "公开标记价需选择 USDT 永续合约")?,
            "venue-spot" | "venue-perp" | "venue-mark" | "venue-margin-mark" | "venue-index" => {
                candles::local_base(source, symbol)?;
            }
            _ => return Err(bad("该来源没有实时提醒行情")),
        }
        Ok(Self {
            source: source.into(),
            symbol: symbol.into(),
            metric: metric.into(),
        })
    }
    pub fn public(&self) -> bool {
        matches!(self.source.as_str(), "spot" | "mark")
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub cursor: i64,
    pub at: i64,
    pub price: i64,
    pub value: i64,
}
impl Sample {
    pub fn json(self, topic: &Topic) -> Value {
        json!({"cursor":self.cursor.to_string(),"atMs":self.at,"price":fmt(self.price),
              "change24h":(topic.metric=="day").then(||fmt(self.value))})
    }
}
fn percent(price: i64, base: i64) -> Result<i64> {
    i64::try_from(
        (i128::from(price) - i128::from(base)) * 100 * i128::from(SCALE) / i128::from(base),
    )
    .map_err(|_| unavailable("行情涨跌幅超出显示范围"))
}

type Cached = Result<Option<Sample>>;
struct QuoteExpiry;
impl Expiry<Topic, Cached> for QuoteExpiry {
    fn expire_after_create(&self, _: &Topic, quote: &Cached, _: Instant) -> Option<Duration> {
        Some(Duration::from_secs(match quote {
            Err(e) if matches!(e.0.as_u16(), 418 | 429 | 451) => 60,
            _ => 2,
        }))
    }
}
pub struct Feeds {
    latest: Cache<Topic, Cached>,
    capacity: Semaphore,
}
impl Default for Feeds {
    fn default() -> Self {
        Self {
            latest: Cache::builder()
                .max_capacity(512)
                .expire_after(QuoteExpiry)
                .build(),
            capacity: Semaphore::new(8),
        }
    }
}
async fn public_json(
    app: &App,
    spot: bool,
    path: &str,
    params: &[(&str, String)],
) -> Result<Value> {
    let origin = if spot {
        std::env::var("INDEX_ORIGIN").unwrap_or_else(|_| "https://data-api.binance.vision".into())
    } else {
        std::env::var("FUTURES_MARKET_ORIGIN").unwrap_or_else(|_| "https://fapi.binance.com".into())
    };
    let _permit = tokio::time::timeout(Duration::from_secs(2), app.alert_feeds.capacity.acquire())
        .await
        .map_err(|_| unavailable("提醒行情繁忙"))?
        .map_err(|_| unavailable("行情服务已关闭"))?;
    let res = app
        .upstream(&origin)
        .get(format!("{}{path}", origin.trim_end_matches('/')))
        .query(params)
        .send()
        .await
        .map_err(|_| unavailable("无法连接公开提醒行情"))?;
    match res.status().as_u16() {
        200 => (),
        400 => return Err(bad("公开行情源未接受该交易对或查询")),
        418 | 429 => {
            return Err(Error(
                StatusCode::TOO_MANY_REQUESTS,
                "公开提醒行情已限流".into(),
            ));
        }
        451 => {
            return Err(Error(
                StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS,
                "当前地区无法访问该实时行情接口".into(),
            ));
        }
        _ => return Err(unavailable("公开提醒行情暂不可用")),
    }
    serde_json::from_slice(&limited_body(res, 512 * 1024).await?)
        .map_err(|_| unavailable("公开提醒行情格式错误"))
}
fn quoted(row: &Value, key: &str) -> Result<i64> {
    row[key]
        .as_str()
        .and_then(|s| fixed(s).ok())
        .ok_or_else(|| unavailable("报价不是有效市场价格"))
}
fn timestamp(row: &Value, key: &str) -> Result<i64> {
    row[key]
        .as_i64()
        .filter(|t| (1_230_739_200_000..=now_ms() + 2000).contains(t))
        .ok_or_else(|| unavailable("行情的原始时间无效"))
}
async fn aggregates(app: &App, t: &Topic, after: Option<i64>) -> Result<Vec<Sample>> {
    let limit = if after.is_some() { PAGE } else { 1 };
    let mut params = vec![("symbol", t.symbol.clone()), ("limit", limit.to_string())];
    if let Some(id) = after {
        params.push((
            "fromId",
            id.checked_add(1)
                .ok_or_else(|| bad("成交序号无效"))?
                .to_string(),
        ));
    }
    let body = public_json(app, true, "/api/v3/aggTrades", &params).await?;
    let rows = body
        .as_array()
        .filter(|r| r.len() <= limit as usize)
        .ok_or_else(|| unavailable("公开成交列表无效"))?;
    let mut previous = after;
    let mut batch = Vec::with_capacity(rows.len());
    for row in rows {
        let cursor = row["a"]
            .as_i64()
            .filter(|id| *id >= 0 && *id < i64::MAX)
            .ok_or_else(|| unavailable("公开成交序号无效"))?;
        if previous.is_some_and(|id| id + 1 != cursor) {
            return Err(unavailable("公开成交存在序号缺口，正在等待连续数据"));
        }
        let price = quoted(row, "p")?;
        let at = timestamp(row, "T")?;
        batch.push(Sample {
            cursor,
            at,
            price,
            value: price,
        });
        previous = Some(cursor);
    }
    Ok(batch)
}
async fn remote_latest(app: &App, t: &Topic) -> Cached {
    if t.source == "spot" && t.metric == "price" {
        return Ok(aggregates(app, t, None).await?.pop());
    }
    let spot = t.source == "spot";
    let path = if spot {
        "/api/v3/ticker/24hr"
    } else {
        "/fapi/v1/premiumIndex"
    };
    let row = public_json(app, spot, path, &[("symbol", t.symbol.clone())]).await?;
    if row["symbol"].as_str() != Some(&t.symbol) {
        return Err(unavailable("公开提醒行情的交易对不符"));
    }
    let at = timestamp(&row, if spot { "closeTime" } else { "time" })?;
    if !crate::trade::fresh_mark(at) {
        return Err(unavailable("最新行情采样已过期"));
    }
    let price = quoted(&row, if spot { "lastPrice" } else { "markPrice" })?;
    let value = if t.metric == "price" {
        price
    } else if spot {
        // Compare the official published rolling percentage, including its original rounding.
        let raw = row["priceChangePercent"]
            .as_str()
            .ok_or_else(|| unavailable("行情源没有发布 24 小时涨跌幅"))?;
        let magnitude = raw
            .strip_prefix('-')
            .or_else(|| raw.strip_prefix('+'))
            .unwrap_or(raw);
        let p = if !magnitude.is_empty()
            && magnitude.bytes().all(|c| c == b'0' || c == b'.')
            && magnitude.bytes().filter(|c| *c == b'.').count() <= 1
            && magnitude.contains('0')
        {
            0
        } else {
            fixed(magnitude).map_err(|_| unavailable("24 小时涨跌幅无效"))?
        };
        if raw.starts_with('-') { -p } else { p }
    } else {
        // Mark-price streams do not publish a 24h ticker. Use the official mark candle at
        // the same UTC minute on the previous day, and expose this convention to the client.
        let open = (at - DAY) / 60_000 * 60_000;
        let mut q = candles::History::latest("mark".into(), t.symbol.clone(), "1m".into());
        q.start_time = Some(open);
        q.end_time = Some(open);
        q.limit = 1;
        let page = candles::read_page(app, &q, false).await?;
        let previous = page
            .rows
            .first()
            .filter(|r| r[0].as_i64() == Some(open))
            .and_then(|r| r[1].as_str())
            .and_then(|s| fixed(s).ok())
            .ok_or_else(|| unavailable("缺少前一日同分钟的公开标记价"))?;
        percent(price, previous)?
    };
    Ok(Some(Sample {
        cursor: at,
        at,
        price,
        value,
    }))
}
pub async fn public_latest(app: &App, t: &Topic) -> Cached {
    app.alert_feeds
        .latest
        .get_with(t.clone(), remote_latest(app, t))
        .await
}

pub async fn local(c: &mut SqliteConnection, t: &Topic, after: Option<i64>) -> Result<Vec<Sample>> {
    let base = candles::local_base(&t.source, &t.symbol)?;
    let reference = crate::trade::references::series_table(&t.source);
    let forward = after.is_some();
    let suffix = if forward { "ASC" } else { "DESC" };
    let sql = if let Some(table) = reference {
        format!(
            "SELECT observed_ms AS cursor, observed_ms AS at_ms,price FROM {table} WHERE symbol=? AND observed_ms>? ORDER BY observed_ms {suffix} LIMIT ?"
        )
    } else {
        format!(
            "SELECT seq AS cursor,created*1000+COALESCE(subsecond_ms,0) AS at_ms,price FROM fills WHERE symbol=? AND venue=? AND seq>? ORDER BY seq {suffix} LIMIT ?"
        )
    };
    let mut q = sqlx::query(&sql).bind(base);
    if reference.is_none() {
        q = q.bind(t.source.trim_start_matches("venue-"));
    }
    let rows = q
        .bind(after.unwrap_or(-1))
        .bind(if forward { PAGE } else { 1 })
        .fetch_all(&mut *c)
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let cursor = row.get("cursor");
        let at = row.get("at_ms");
        let price = row.get("price");
        let value = if t.metric == "price" {
            price
        } else {
            let start = at - DAY;
            let first: Option<i64> = if let Some(table) = reference {
                sqlx::query_scalar(&format!("SELECT price FROM {table} WHERE symbol=? AND observed_ms BETWEEN ? AND ? ORDER BY observed_ms LIMIT 1"))
                    .bind(base).bind(start).bind(at).fetch_optional(&mut *c).await?
            } else {
                sqlx::query_scalar("SELECT price FROM fills WHERE venue=? AND symbol=? AND created BETWEEN ? AND ? AND created*1000+COALESCE(subsecond_ms,0)>=? AND seq<=? ORDER BY created,seq LIMIT 1")
                    .bind(t.source.trim_start_matches("venue-")).bind(base).bind(start/1000).bind(at/1000).bind(start).bind(cursor).fetch_optional(&mut *c).await?
            };
            percent(price, first.unwrap_or(price))?
        };
        out.push(Sample {
            cursor,
            at,
            price,
            value,
        });
    }
    Ok(out)
}
pub async fn batch(app: &App, t: &Topic, after: i64) -> Result<Vec<Sample>> {
    if !t.public() {
        let mut tx = app.db.begin().await?;
        let rows = local(&mut tx, t, Some(after)).await?;
        tx.commit().await?;
        return Ok(rows);
    }
    if t.source == "spot" && t.metric == "price" {
        return aggregates(app, t, Some(after)).await;
    }
    Ok(public_latest(app, t)
        .await?
        .filter(|r| r.cursor > after)
        .into_iter()
        .collect())
}
