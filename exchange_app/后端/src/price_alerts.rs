use crate::{
    alert_feed::{self, DAY, Sample, Topic},
    auth, candles,
    core::*,
};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

const CONDITIONS: &[&str] = &[
    "reaches",
    "above",
    "below",
    "change_up",
    "change_down",
    "day_up",
    "day_down",
];
pub fn topic(v: &Value) -> Result<Topic> {
    let condition = choice(v, "condition", CONDITIONS)?;
    Topic::new(
        text(v, "source", 20)?,
        text(v, "symbol", 22)?,
        if condition.starts_with("day_") {
            "day"
        } else {
            "price"
        },
    )
}
pub async fn head(c: &mut SqliteConnection, t: &Topic) -> Result<Option<(i64, Option<i64>)>> {
    Ok(sqlx::query_as(
        "SELECT cursor,value FROM alert_heads WHERE source=? AND symbol=? AND metric=?",
    )
    .bind(&t.source)
    .bind(&t.symbol)
    .bind(&t.metric)
    .fetch_optional(c)
    .await?)
}
pub async fn release(c: &mut SqliteConnection, t: &Topic) -> Result<()> {
    sqlx::query("DELETE FROM alert_heads WHERE source=?1 AND symbol=?2 AND metric=?3 AND NOT EXISTS
        (SELECT 1 FROM price_alerts WHERE source=?1 AND symbol=?2 AND metric=?3 AND state='active')")
        .bind(&t.source).bind(&t.symbol).bind(&t.metric).execute(c).await?;
    Ok(())
}
pub async fn create(
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    external: Option<Sample>,
) -> Result<Value> {
    let t = topic(v)?;
    let condition = choice(v, "condition", CONDITIONS)?;
    let frequency = choice(v, "frequency", &["once", "repeat", "daily"])?;
    let frame = text(v, "interval", 4)?;
    candles::period(frame)?;
    ensure(
        t.source != "mark" || frame != "1s",
        "公开标记价的最小周期为一分钟",
    )?;
    let value = number(v, "value")?;
    if condition.ends_with("down") {
        ensure(
            value < 100 * SCALE || (condition == "day_down" && value == 100 * SCALE),
            "下跌幅度须小于 100%",
        )?;
    }
    let now = now_ms();
    let (total,pair):(i64,i64)=sqlx::query_as("SELECT count(*),count(CASE WHEN symbol=? THEN 1 END) FROM price_alerts WHERE uid=? AND state='active' AND expires_ms>?")
        .bind(&t.symbol).bind(&u.id).bind(now).fetch_one(&mut *c).await?;
    ensure(
        total < 50 && pair < 10,
        "最多可设置 50 条有效提醒，同一交易对最多 10 条",
    )?;
    let mut current = if t.public() {
        external
    } else {
        alert_feed::local(c, &t, None).await?.pop()
    };
    if t.public() {
        let recorded:Option<(i64,i64,i64,i64)>=sqlx::query_as("SELECT cursor,observed_ms,price,value FROM alert_heads WHERE source=? AND symbol=? AND metric=? AND price IS NOT NULL")
            .bind(&t.source).bind(&t.symbol).bind(&t.metric).fetch_optional(&mut *c).await?;
        if let Some((cursor, at, price, value)) = recorded
            && current.is_none_or(|s| s.cursor < cursor)
        {
            current = Some(Sample {
                cursor,
                at,
                price,
                value,
            });
        }
        ensure(current.is_some(), "公开行情尚无有效观察")?;
    }
    let base = current.map(|s| s.price);
    let target = match condition {
        "change_up" | "change_down" => {
            let base = base.ok_or_else(|| bad("该市场尚无参考价，暂不能设置相对涨跌提醒"))?;
            let denominator = 100 * i128::from(SCALE);
            let change = i128::from(base) * i128::from(value);
            let distance = (change + denominator - 1) / denominator;
            let target = i128::from(base)
                + if condition == "change_up" {
                    distance
                } else {
                    -distance
                };
            ensure(
                target > 0 && target <= i128::from(MAX_FIXED),
                "目标价格超出报价范围",
            )?;
            target as i64
        }
        "day_down" => -value,
        _ => value,
    };
    let cursor = current.map_or(-1, |s| s.cursor);
    sqlx::query("INSERT INTO alert_heads(source,symbol,metric,cursor,observed_ms,price,value) VALUES(?,?,?,?,?,?,?) ON CONFLICT DO NOTHING")
        .bind(&t.source).bind(&t.symbol).bind(&t.metric).bind(cursor).bind(current.map(|s|s.at)).bind(base).bind(current.map(|s|s.value)).execute(&mut *c).await?;
    let aid = id();
    sqlx::query("INSERT INTO price_alerts(id,uid,source,symbol,interval,condition,frequency,metric,value,target,base_price,after_cursor,created_ms,expires_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
        .bind(&aid).bind(&u.id).bind(&t.source).bind(&t.symbol).bind(frame).bind(condition).bind(frequency).bind(&t.metric)
        .bind(value).bind(target).bind(base).bind(cursor).bind(now).bind(now+90*DAY).execute(&mut *c).await?;
    Ok(json!({"id":aid,"target":fmt(target),"basePrice":base.map(fmt),"expiresMs":now+90*DAY}))
}
pub async fn cancel(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    let aid = text(v, "id", 64)?;
    let r = sqlx::query("SELECT source,symbol,metric FROM price_alerts WHERE id=? AND uid=?")
        .bind(aid)
        .bind(&u.id)
        .fetch_one(&mut *c)
        .await?;
    sqlx::query(
        "UPDATE price_alerts SET state='cancelled' WHERE id=? AND uid=? AND state='active'",
    )
    .bind(aid)
    .bind(&u.id)
    .execute(&mut *c)
    .await?;
    release(
        c,
        &Topic::new(r.get("source"), r.get("symbol"), r.get("metric"))?,
    )
    .await?;
    Ok(json!({"id":aid}))
}
pub async fn read_through(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    let bound = text(v, "through", 20)?
        .parse::<i64>()
        .map_err(|_| bad("通知序号无效"))?;
    let seq: Option<i64> =
        sqlx::query_scalar("SELECT seq FROM price_alert_events WHERE uid=? AND seq=?")
            .bind(&u.id)
            .bind(bound)
            .fetch_optional(&mut *c)
            .await?;
    ensure(seq.is_some(), "通知不存在")?;
    sqlx::query("INSERT INTO alert_inbox_reads VALUES(?,?) ON CONFLICT(uid) DO UPDATE SET through_seq=MAX(through_seq,excluded.through_seq)")
        .bind(&u.id).bind(bound).execute(c).await?;
    Ok(json!({"through":bound.to_string()}))
}
pub async fn read_one(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    let seq = text(v, "seq", 20)?
        .parse::<i64>()
        .map_err(|_| bad("通知序号无效"))?;
    let hit = sqlx::query("UPDATE price_alert_events SET seen=1 WHERE uid=? AND seq=?")
        .bind(&u.id)
        .bind(seq)
        .execute(c)
        .await?;
    ensure(hit.rows_affected() == 1, "通知不存在")?;
    Ok(json!({"seq":seq.to_string()}))
}
pub async fn has_unread(c: &mut SqliteConnection, uid: &str) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM price_alert_events WHERE uid=?1 AND seen=0 AND seq>COALESCE((SELECT through_seq FROM alert_inbox_reads WHERE uid=?1),0))").bind(uid).fetch_one(c).await?)
}
pub async fn unread(c: &mut SqliteConnection, uid: &str) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT count(*) FROM price_alert_events WHERE uid=?1 AND seen=0 AND seq>COALESCE((SELECT through_seq FROM alert_inbox_reads WHERE uid=?1),0)").bind(uid).fetch_one(c).await?)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuoteQuery {
    source: String,
    symbol: String,
    metric: Option<String>,
}
pub async fn quote(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<QuoteQuery>,
) -> Result<Json<Value>> {
    let t = Topic::new(&q.source, &q.symbol, q.metric.as_deref().unwrap_or("price"))?;
    let mut c = a.db.acquire().await?;
    let u = auth::user(&mut c, &h).await?;
    drop(c);
    let sample = if t.public() {
        alert_feed::public_latest(&a, &t).await?
    } else {
        let mut tx = a.db.begin().await?;
        let r = alert_feed::local(&mut tx, &t, None).await?.pop();
        tx.commit().await?;
        r
    };
    Ok(Json(
        json!({"owner":u.id,"source":t.source,"symbol":t.symbol,"metric":t.metric,"sample":sample.map(|s|s.json(&t))}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    source: Option<String>,
    symbol: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
    state: Option<String>,
}
fn page_args(q: &Page) -> Result<(i64, usize)> {
    let limit = q.limit.unwrap_or(20);
    let before = q.before.unwrap_or(i64::MAX);
    ensure((1..=100).contains(&limit) && before > 0, "提醒分页参数无效")?;
    ensure(
        q.source.is_some() == q.symbol.is_some(),
        "请选择完整的提醒市场",
    )?;
    if let (Some(s), Some(k)) = (&q.source, &q.symbol) {
        Topic::new(s, k, "price")?;
    }
    Ok((before, limit))
}
fn rule_row(r: &SqliteRow) -> Value {
    let state = r.get::<&str, _>("state");
    json!({"id":r.get::<&str,_>("id"),"seq":r.get::<i64,_>("seq").to_string(),"source":r.get::<&str,_>("source"),
        "symbol":r.get::<&str,_>("symbol"),"interval":r.get::<&str,_>("interval"),"condition":r.get::<&str,_>("condition"),
        "frequency":r.get::<&str,_>("frequency"),"value":fmt(r.get("value")),"target":fmt(r.get("target")),"basePrice":r.get::<Option<i64>,_>("base_price").map(fmt),
        "createdMs":r.get::<i64,_>("created_ms"),"expiresMs":r.get::<i64,_>("expires_ms"),
        "state":if state=="active"&&r.get::<i64,_>("expires_ms")<=now_ms(){"expired"}else{state},
        "fireCount":r.get::<i64,_>("fire_count"),"lastFiredMs":r.get::<Option<i64>,_>("last_fired_ms")})
}
fn event_row(r: &SqliteRow) -> Value {
    json!({"seq":r.get::<i64,_>("event_seq").to_string(),"read":r.get::<bool,_>("is_read"),"id":r.get::<&str,_>("id"),
        "source":r.get::<&str,_>("source"),"symbol":r.get::<&str,_>("symbol"),"interval":r.get::<&str,_>("interval"),
        "condition":r.get::<&str,_>("condition"),"target":fmt(r.get("target")),"value":fmt(r.get("rule_value")),
        "price":fmt(r.get("price")),"observed":fmt(r.get("observed")),"atMs":r.get::<i64,_>("at_ms"),"cursor":r.get::<i64,_>("cursor").to_string()})
}
const EVENTS: &str = "SELECT e.seq AS event_seq,(e.seen=1 OR e.seq<=COALESCE((SELECT through_seq FROM alert_inbox_reads WHERE uid=e.uid),0)) AS is_read,e.price,e.value AS observed,e.at_ms,e.cursor,r.id,r.source,r.symbol,r.interval,r.condition,r.target,r.value AS rule_value FROM price_alert_events e JOIN price_alerts r ON r.id=e.rule_id ";
pub async fn list(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let (before, limit) = page_args(&q)?;
    let mode = q.state.as_deref().unwrap_or("active");
    ensure(matches!(mode, "active" | "history" | "all"), "提醒状态无效")?;
    let clause = match mode {
        "active" => " AND state='active' AND expires_ms>?5",
        "history" => " AND (state<>'active' OR expires_ms<=?5)",
        _ => "",
    };
    let mut c = a.db.acquire().await?;
    let u = auth::user(&mut c, &h).await?;
    let sql = format!(
        "SELECT * FROM price_alerts WHERE uid=?1 AND seq<?2 AND (?3 IS NULL OR (source=?3 AND symbol=?4)){clause} ORDER BY seq DESC LIMIT ?6"
    );
    let rows = sqlx::query(&sql)
        .bind(&u.id)
        .bind(before)
        .bind(q.source)
        .bind(q.symbol)
        .bind(now_ms())
        .bind(limit as i64 + 1)
        .fetch_all(&mut *c)
        .await?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    Ok(Json(
        json!({"owner":u.id,"items":rows.iter().take(limit).map(rule_row).collect::<Vec<_>>(),"next":next}),
    ))
}
pub async fn events(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let (before, limit) = page_args(&q)?;
    ensure(q.state.is_none(), "通知分页参数无效")?;
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let sql = format!(
        "{EVENTS}WHERE e.uid=?1 AND e.seq<?2 AND (?3 IS NULL OR (r.source=?3 AND r.symbol=?4)) ORDER BY e.seq DESC LIMIT ?5"
    );
    let rows = sqlx::query(&sql)
        .bind(&u.id)
        .bind(before)
        .bind(q.source)
        .bind(q.symbol)
        .bind(limit as i64 + 1)
        .fetch_all(&mut *tx)
        .await?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("event_seq").to_string());
    let unread = unread(&mut tx, &u.id).await?;
    tx.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"items":rows.iter().take(limit).map(event_row).collect::<Vec<_>>(),"next":next,"unread":unread}),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventId {
    seq: i64,
}
pub async fn event(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<EventId>,
) -> Result<Json<Value>> {
    let mut c = a.db.acquire().await?;
    let u = auth::user(&mut c, &h).await?;
    let sql = format!("{EVENTS}WHERE e.uid=? AND e.seq=?");
    let r = sqlx::query(&sql)
        .bind(&u.id)
        .bind(q.seq)
        .fetch_one(&mut *c)
        .await?;
    Ok(Json(
        json!({"owner":u.id,"item":event_row(&r),"items":[],"next":null}),
    ))
}
