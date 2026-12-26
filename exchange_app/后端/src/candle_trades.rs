use crate::{account_candles, auth, candles, core::*};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use chrono::{DateTime, Datelike, Months};
use ring::hmac;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
mod profile;
pub use profile::profile;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    source: String,
    symbol: String,
    interval: String,
    open_time: i64,
    cursor: Option<String>,
    account: Option<String>,
    side: Option<String>,
    #[serde(default = "page_size")]
    limit: usize,
}
fn page_size() -> usize {
    30
}

pub(super) fn window(open_ms: i64, frame: &str) -> Result<(i64, i64)> {
    let seconds = candles::period(frame)?;
    ensure(
        (0..=4_102_444_800_000).contains(&open_ms) && open_ms % 1000 == 0,
        "K 线开盘时间无效",
    )?;
    let open = open_ms / 1000;
    let misaligned = || bad("时间与当前站内 K 线周期开盘不一致");
    if frame == "1M" {
        let date = DateTime::from_timestamp(open, 0).ok_or_else(misaligned)?;
        ensure(date.day() == 1 && open % 86400 == 0, "请选择自然月开盘时间")?;
        return Ok((
            open,
            date.checked_add_months(Months::new(1))
                .ok_or_else(misaligned)?
                .timestamp(),
        ));
    }
    let offset = if frame == "1w" { 345600 } else { 0 };
    if (open - offset).rem_euclid(seconds) != 0 {
        return Err(misaligned());
    }
    Ok((open, open + seconds))
}

struct Cursor {
    watermark: i64,
    time: i64,
    seq: i64,
}
impl Cursor {
    fn encode(&self, prefix: &str, key: &hmac::Key) -> String {
        let payload = format!("{prefix}{}.{}.{}", self.watermark, self.time, self.seq);
        format!(
            "{}~{}",
            payload,
            hex::encode(hmac::sign(key, payload.as_bytes()).as_ref())
        )
    }
    fn parse(text: &str, prefix: &str, start: i64, end: i64, key: &hmac::Key) -> Result<Self> {
        let invalid = || bad("逐笔成交分页位置无效");
        ensure(text.len() <= 224, "逐笔成交分页位置过长")?;
        let (payload, signature) = text.split_once('~').ok_or_else(invalid)?;
        let mut tag = [0u8; 32];
        hex::decode_to_slice(signature, &mut tag).map_err(|_| invalid())?;
        hmac::verify(key, payload.as_bytes(), &tag).map_err(|_| invalid())?;
        let mut fields = payload.strip_prefix(prefix).ok_or_else(invalid)?.split('.');
        let mut next = || {
            fields
                .next()
                .and_then(|f| f.parse::<i64>().ok())
                .ok_or_else(invalid)
        };
        let cursor = Self {
            watermark: next()?,
            time: next()?,
            seq: next()?,
        };
        ensure(
            fields.next().is_none()
                && cursor.watermark >= 0
                && ((cursor.time == start && cursor.seq == 0)
                    || ((start..end).contains(&cursor.time)
                        && cursor.seq > 0
                        && cursor.seq <= cursor.watermark)),
            "逐笔成交分页位置无效",
        )?;
        Ok(cursor)
    }
}

pub async fn history(State(app): State<App>, Query(q): Query<Request>) -> Result<Json<Value>> {
    ensure(
        q.account.is_none() && q.side.is_none(),
        "个人明细请使用账户行情入口",
    )?;
    let mut tx = app.db.begin().await?;
    let body = page(&app, &mut tx, &q, None).await?;
    tx.commit().await?;
    Ok(Json(body))
}

pub async fn mine(
    State(app): State<App>,
    headers: HeaderMap,
    Query(q): Query<Request>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let user = auth::user(&mut tx, &headers).await?;
    let wallet = account_candles::wallet(q.account.as_deref().unwrap_or(""), &q.symbol, &q.source)?;
    let side = q
        .side
        .as_deref()
        .filter(|s| matches!(*s, "buy" | "sell"))
        .ok_or_else(|| bad("请选择本人的成交方向"))?;
    let body = page(&app, &mut tx, &q, Some((&user.id, &wallet, side))).await?;
    tx.commit().await?;
    Ok(Json(body))
}

async fn page(
    app: &App,
    reader: &mut sqlx::SqliteConnection,
    q: &Request,
    owner: Option<(&str, &str, &str)>,
) -> Result<Value> {
    let venue = match q.source.as_str() {
        "venue-spot" => "spot",
        "venue-perp" => "perp",
        _ => return Err(bad("逐笔成交仅支持站内成交图")),
    };
    let base = candles::local_base(&q.source, &q.symbol)?;
    ensure(
        (1..=100).contains(&q.limit),
        "每页逐笔成交数量须在 1 至 100 之间",
    )?;
    let (start, end) = window(q.open_time, &q.interval)?;
    let prefix = if let Some((uid, wallet, side)) = owner {
        format!("mine.{uid}.{wallet}.{side}.{base}.{}.{start}.", q.interval)
    } else {
        format!("{venue}.{base}.{}.{start}.", q.interval)
    };
    let key = &app.market_cursor_key;
    let cursor = q
        .cursor
        .as_deref()
        .map(|text| Cursor::parse(text, &prefix, start, end, key))
        .transpose()?;
    let watermark: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(seq),0) FROM fills")
        .fetch_one(&mut *reader)
        .await?;
    let page = cursor.unwrap_or(Cursor {
        time: end - 1,
        seq: watermark,
        watermark,
    });
    ensure(page.watermark <= watermark, "逐笔成交快照已失效，请刷新")?;
    let query = if let Some((uid, wallet, side)) = owner {
        sqlx::query("SELECT t.seq,t.created,f.price,t.quantity,t.quote_hi,t.quote_lo,k.aggressor,f.subsecond_ms,o.id order_id,o.intent
          FROM account_ticks t JOIN fills f ON f.seq=t.seq JOIN fill_bar_ticks k ON k.seq=t.seq
          JOIN orders o ON o.id=CASE t.side WHEN 'buy' THEN f.buy ELSE f.sell END AND o.uid=t.uid AND o.wallet=t.wallet
          WHERE t.uid=? AND t.wallet=? AND t.symbol=? AND t.side=? AND t.created>=? AND t.seq<=? AND (t.created,t.seq)<=(?,?)
          ORDER BY t.created DESC,t.seq DESC LIMIT ?").bind(uid).bind(wallet).bind(base).bind(side)
    } else {
        sqlx::query(
            "SELECT seq,created,price,quantity,quote_hi,quote_lo,aggressor,
             (SELECT subsecond_ms FROM fills WHERE seq=t.seq) AS subsecond_ms FROM fill_bar_ticks t
             WHERE venue=? AND symbol=? AND created>=? AND seq<=? AND (created,seq)<=(?,?)
             ORDER BY created DESC,seq DESC LIMIT ?",
        )
        .bind(venue)
        .bind(base)
    };
    let parts = query
        .bind(start)
        .bind(page.watermark)
        .bind(page.time)
        .bind(page.seq)
        .bind((q.limit + 1) as i64)
        .fetch_all(&mut *reader)
        .await?;
    let at = |row: &sqlx::sqlite::SqliteRow| -> Result<Cursor> {
        Ok(Cursor {
            watermark: page.watermark,
            time: row.try_get("created")?,
            seq: row.try_get("seq")?,
        })
    };
    // Pin the actual top execution, including on the first page. Revisiting it
    // can then seek straight to that row as later trades accrue in the candle.
    let current = parts.first().map(at).transpose()?.unwrap_or(Cursor {
        watermark: page.watermark,
        time: start,
        seq: 0,
    });
    let next = parts
        .get(q.limit)
        .map(at)
        .transpose()?
        .map(|c| c.encode(&prefix, key));
    let mut rows = Vec::with_capacity(q.limit.min(parts.len()));
    for row in parts.iter().take(q.limit) {
        let seq = row.try_get::<i64, _>("seq")?;
        let time = row.try_get::<i64, _>("created")?;
        let millis: Option<i64> = row.try_get("subsecond_ms")?;
        let amount = candles::amount_words(row, "quote_hi", "quote_lo")?;
        let side = match row.try_get::<i64, _>("aggressor")? {
            1 => Some("buy"),
            -1 => Some("sell"),
            _ => None,
        };
        let mut entry = json!({"seq":seq.to_string(),"time":time*1000+millis.unwrap_or(0),
            "price":fmt(row.try_get("price")?), "quantity":fmt(row.try_get("quantity")?),
            "quoteVolume":fmt_wide(amount),"takerSide":side});
        if millis.is_some() {
            entry["timePrecision"] = json!("ms");
        }
        if let Some((_, _, personal_side)) = owner {
            entry["side"] = json!(personal_side);
            entry["orderId"] = json!(row.try_get::<String, _>("order_id")?);
            entry["intent"] = json!(row.try_get::<String, _>("intent")?);
            entry["liquidity"] = json!(side.map(|taking| if taking == personal_side {
                "taker"
            } else {
                "maker"
            }));
        }
        rows.push(entry);
    }
    let mut body = json!({"source":q.source,"symbol":q.symbol,"interval":q.interval,"openTime":q.open_time,
        "rows":rows,"cursor":current.encode(&prefix,key),"nextCursor":next});
    if let Some((uid, wallet, side)) = owner {
        body["account"] = json!(q.account);
        body["side"] = json!(q.side);
        if q.cursor.is_none() {
            let span = candles::base_span(candles::period(&q.interval)?);
            let ranges = json!([[start, end]]).to_string();
            let summary =
                account_candles::summaries(reader, uid, wallet, base, span, &ranges).await?;
            body["summary"] = summary
                .first()
                .and_then(|m| m.get(side))
                .cloned()
                .unwrap_or(Value::Null);
        }
    }
    Ok(body)
}
