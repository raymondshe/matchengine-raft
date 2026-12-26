use crate::{auth, candle_trades, candles, core::*};
use axum::{Json, extract::State, http::HeaderMap};
use futures_util::TryStreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::BTreeMap;

pub(super) fn wallet(account: &str, symbol: &str, source: &str) -> Result<String> {
    let base = candles::local_base(source, symbol)?;
    match (account, source) {
        ("spot", "venue-spot") => Ok("spot".into()),
        ("margin", "venue-spot") => Ok(crate::margin::Market::get(base)?.wallet.into()),
        ("futures", "venue-perp") => Ok("futures".into()),
        _ => Err(bad("交易账户与站内市场不匹配")),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Markers {
    source: String,
    account: String,
    symbol: String,
    interval: String,
    times: Vec<i64>,
    known: Option<String>,
}
// At minimum horizontal spacing each CSS pixel can contain one candle. Read a full
// 8K display and an independently pinned offscreen candle in one database snapshot.
const VIEWPORT_CANDLES: usize = 8193;
#[derive(Default)]
struct Totals {
    trades: i128,
    base: i128,
    quote: i128,
}
impl Totals {
    fn json(&self) -> Value {
        json!({"trades":self.trades.to_string(),"baseVolume":fmt_wide(self.base),"quoteVolume":fmt_wide(self.quote)})
    }
}
pub async fn markers(
    State(app): State<App>,
    headers: HeaderMap,
    Json(q): Json<Markers>,
) -> Result<Json<Value>> {
    let mut reader = app.db.begin().await?;
    let user = auth::user(&mut reader, &headers).await?;
    let wallet = wallet(&q.account, &q.symbol, &q.source)?;
    let base = candles::local_base(&q.source, &q.symbol)?;
    let span = candles::base_span(candles::period(&q.interval)?);
    ensure(
        q.times.len() <= VIEWPORT_CANDLES && q.times.windows(2).all(|t| t[0] < t[1]),
        "开盘时间须递增，每次最多 8193 根",
    )?;
    let windows: Vec<_> = q
        .times
        .iter()
        .map(|&t| candle_trades::window(t, &q.interval))
        .collect::<Result<_>>()?;
    let revision = sqlx::query_scalar::<_, i64>(
        "SELECT revision FROM account_chart_versions WHERE uid=? AND wallet=? AND symbol=?",
    )
    .bind(&user.id)
    .bind(&wallet)
    .bind(base)
    .fetch_optional(&mut *reader)
    .await?
    .unwrap_or(0)
    .to_string();
    // A validator only applies to the same account, wallet, symbol, interval and exact set of candles.
    let ranges = json!(windows).to_string();
    let signed = format!(
        "chart/{}/{}/{}/{}/{}/{}",
        user.id, wallet, base, q.interval, revision, ranges
    );
    let tag = hex::encode(ring::hmac::sign(&app.market_cursor_key, signed.as_bytes()).as_ref());
    let mut body = json!({"source":q.source,"account":q.account,"symbol":q.symbol,"interval":q.interval,"revision":revision,"tag":tag});
    if q.known.as_deref() == Some(&tag) {
        body["unchanged"] = json!(true);
    } else {
        body["markers"] =
            json!(summaries(&mut reader, &user.id, &wallet, base, span, &ranges).await?);
    }
    reader.commit().await?;
    Ok(Json(body))
}

pub(super) async fn summaries(
    reader: &mut sqlx::SqliteConnection,
    uid: &str,
    wallet: &str,
    base: &str,
    span: i64,
    ranges: &str,
) -> Result<Vec<Value>> {
    // Each requested candle seeks directly to this account's preaggregated components, even for
    // two adjacent visible candles separated by a long period without any executions.
    let mut parts=sqlx::query("SELECT CAST(json_extract(w.value,'$[0]') AS INTEGER) opened,b.side,b.trades,b.volume_hi,b.volume_lo,b.quote_hi,b.quote_lo
            FROM json_each(?) w CROSS JOIN account_candle_parts b
            WHERE b.uid=? AND b.wallet=? AND b.symbol=? AND b.span=?
              AND b.opened>=json_extract(w.value,'$[0]') AND b.opened<json_extract(w.value,'$[1]')")
            .bind(ranges).bind(uid).bind(wallet).bind(base).bind(span).fetch(reader);
    let mut groups: BTreeMap<i64, BTreeMap<String, Totals>> = BTreeMap::new();
    while let Some(row) = parts.try_next().await? {
        let t = row.try_get::<i64, _>("opened")? * 1000;
        let item = groups
            .entry(t)
            .or_default()
            .entry(row.try_get("side")?)
            .or_default();
        item.trades += i128::from(row.try_get::<i64, _>("trades")?);
        item.base = item
            .base
            .checked_add(candles::amount_words(&row, "volume_hi", "volume_lo")?)
            .ok_or_else(|| bad("成交数量超出范围"))?;
        item.quote = item
            .quote
            .checked_add(candles::amount_words(&row, "quote_hi", "quote_lo")?)
            .ok_or_else(|| bad("成交额超出范围"))?;
    }
    Ok(groups
        .into_iter()
        .map(|(time, sides)| {
            let mut marker = json!({"time":time});
            for (side, amount) in sides {
                marker[side] = amount.json();
            }
            marker
        })
        .collect::<Vec<_>>())
}
