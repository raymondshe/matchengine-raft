// Follow a seller's work after the buyer reports payment. These operations never move assets.
use crate::{auth, core::*};
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

mod audit;
pub use audit::audit;
const TIMING_SOURCE: &str = include_str!("c2c_release_wait/timing_source.sql");
const COOLDOWN: i64 = 300_000;
const DAY: i64 = 86_400_000;
const TABLES: &str = "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN ('c2c_release_epoch','c2c_release_periods','c2c_release_notices','c2c_merchant_timings','c2c_timing_days')";

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let present: i64 = sqlx::query_scalar(TABLES).fetch_one(&mut *c).await?;
    ensure(present == 0 || present == 5, "C2C 核收记录表不完整")?;
    if present == 0 {
        ensure(!has_history(c).await?, "原有核收通知记录缺失")?;
    }
    sqlx::raw_sql(include_str!("../c2c_release_followup.sql"))
        .execute(&mut *c)
        .await?;
    let projection=format!("CREATE TRIGGER IF NOT EXISTS c2c_seller_confirmed_timing AFTER UPDATE OF action ON c2c_order_events
      WHEN NEW.action='release' AND OLD.action IS NOT 'release' BEGIN
      INSERT INTO c2c_merchant_timings {TIMING_SOURCE} AND done.seq=NEW.seq; END");
    sqlx::raw_sql(&projection).execute(&mut *c).await?;
    if present == 0 {
        sqlx::query(
            "INSERT INTO c2c_release_epoch SELECT 1,COALESCE(MAX(seq),0) FROM c2c_order_events",
        )
        .execute(&mut *c)
        .await?;
        // Older paid orders still need a seller. Do not invent a payment time or send retrospective mail.
        sqlx::query("INSERT INTO c2c_release_periods(order_id,buyer,seller,opened,migrated)
            SELECT o.id,o.buyer,o.seller,e.seq,1 FROM p2p_orders o LEFT JOIN c2c_order_events e
            ON e.seq=(SELECT seq FROM c2c_order_events WHERE order_id=o.id AND state='paid' ORDER BY seq DESC LIMIT 1)
            WHERE o.state='paid' ORDER BY e.at_ms,e.seq,o.rowid").execute(&mut *c).await?;
        sqlx::query(&format!("INSERT INTO c2c_merchant_timings {TIMING_SOURCE}"))
            .execute(&mut *c)
            .await?;
    } else {
        let valid: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_release_epoch WHERE singleton=1)")
                .fetch_one(c)
                .await?;
        ensure(valid, "C2C 核收历史边界缺失")?;
    }
    Ok(())
}

async fn has_history(c: &mut SqliteConnection) -> Result<bool> {
    // SQLite retains triggers on the order-event table if the projection tables are lost.
    let (installed,operations):(bool,bool)=sqlx::query_as("SELECT
        EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND name IN ('c2c_release_enter','c2c_release_leave','c2c_seller_confirmed_timing')),
        EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='c2c_operations')").fetch_one(&mut *c).await?;
    if installed || !operations {
        return Ok(installed);
    }
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_operations WHERE action='release_remind' AND status='posted')").fetch_one(c).await?)
}

pub async fn attention(c: &mut SqliteConnection, seller: &str) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM c2c_release_periods INDEXED BY c2c_release_seller_queue WHERE seller=? AND ended IS NULL)",
    )
    .bind(seller)
    .fetch_one(c)
    .await?)
}
const PERIOD: &str="SELECT w.seq,w.buyer,w.seller,w.ended,w.migrated,e.at_ms started,e.previous origin,
  n.seq last_id,n.at_ms last_at FROM c2c_release_periods w LEFT JOIN c2c_order_events e ON e.seq=w.opened
  LEFT JOIN c2c_release_notices n ON n.seq=(SELECT seq FROM c2c_release_notices WHERE period=w.seq AND event='remind' ORDER BY seq DESC LIMIT 1)";
fn next_at(r: &SqliteRow) -> i64 {
    r.get::<Option<i64>, _>("last_at")
        .or_else(|| r.get("started"))
        .map_or(0, |t| t.saturating_add(COOLDOWN))
}
pub async fn remind(c: &mut SqliteConnection, u: &User, v: &Value, nonce: &str) -> Result<Value> {
    u.active()?;
    let order = text(v, "id", 36)?;
    let sql = format!(
        "{PERIOD} JOIN p2p_orders o ON o.id=w.order_id WHERE w.order_id=? AND w.ended IS NULL AND w.buyer=? AND o.state='paid'"
    );
    let r = sqlx::query(&sql)
        .bind(order)
        .bind(&u.id)
        .fetch_optional(&mut *c)
        .await?
        .ok_or_else(|| bad("仅买方可以提醒待核收订单"))?;
    let period = r.get::<i64, _>("seq");
    let last = r.get::<Option<i64>, _>("last_id");
    if text(v, "period", 20)? != period.to_string()
        || text(v, "previousReminder", 20)? != last.unwrap_or(0).to_string()
    {
        return Err(Error(
            StatusCode::CONFLICT,
            "订单核收进度已变化，请刷新回执".into(),
        ));
    }
    let at = now_ms();
    if at < next_at(&r) {
        return Err(Error(
            StatusCode::TOO_MANY_REQUESTS,
            "两次核收通知至少间隔五分钟".into(),
        ));
    }
    let n=sqlx::query("INSERT INTO c2c_release_notices(period,order_id,recipient,event,actor,nonce,previous,at_ms,ready_ms) VALUES(?,?,?,'remind',?,?,?,?,?)")
        .bind(period).bind(order).bind(r.get::<&str,_>("seller")).bind(&u.id).bind(nonce).bind(last).bind(at).bind(at).execute(c).await?.last_insert_rowid();
    Ok(
        json!({"id":order,"owner":u.id,"period":period.to_string(),"previousReminder":last.unwrap_or(0).to_string(),"reminder":n.to_string(),"atMs":at,"nextAtMs":at+COOLDOWN}),
    )
}

pub async fn receipt(
    c: &mut SqliteConnection,
    order: &str,
    inspect: bool,
    before: Option<i64>,
    limit: usize,
) -> Result<Option<Value>> {
    let sql = format!("{PERIOD} WHERE w.order_id=? ORDER BY w.seq DESC LIMIT 1");
    let Some(r) = sqlx::query(&sql)
        .bind(order)
        .fetch_optional(&mut *c)
        .await?
    else {
        ensure(before.is_none(), "核收通知分页无效")?;
        return Ok(None);
    };
    if let Some(anchor) = before {
        let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM c2c_release_notices WHERE order_id=? AND seq=?)",
        )
        .bind(order)
        .bind(anchor)
        .fetch_one(&mut *c)
        .await?;
        ensure(valid, "核收通知分页无效")?;
    }
    let rows=sqlx::query("SELECT seq,period,event,at_ms,state,attempts,delivered_ms,transport FROM c2c_release_notices WHERE order_id=? AND seq<? ORDER BY seq DESC LIMIT ?")
        .bind(order).bind(before.unwrap_or(i64::MAX)).bind((limit+1) as i64).fetch_all(c).await?;
    let items=rows.iter().take(limit).map(|n|{
        let mut item=json!({"seq":n.get::<i64,_>("seq").to_string(),"period":n.get::<i64,_>("period").to_string(),"event":n.get::<&str,_>("event"),"atMs":n.get::<i64,_>("at_ms")});
        if inspect{item["delivery"]=json!({"state":n.get::<&str,_>("state"),"attempts":n.get::<i64,_>("attempts"),"atMs":n.get::<Option<i64>,_>("delivered_ms"),"transport":n.get::<Option<&str>,_>("transport")});}
        item
    }).collect::<Vec<_>>();
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    Ok(Some(
        json!({"period":r.get::<i64,_>("seq").to_string(),"active":r.get::<Option<i64>,_>("ended").is_none(),"startedMs":r.get::<Option<i64>,_>("started"),
        "resumed":r.get::<Option<&str>,_>("origin")==Some("disputed"),"migrated":r.get::<bool,_>("migrated"),"serverTime":now_ms(),
        "previousReminder":r.get::<Option<i64>,_>("last_id").unwrap_or(0).to_string(),"nextAtMs":next_at(&r),"items":items,"next":next}),
    ))
}

pub async fn timings(c: &mut SqliteConnection, merchant: &str, at: i64) -> Result<Option<Value>> {
    let since = at - 30 * DAY;
    let first_full = (since + DAY - 1) / DAY;
    // Only the two partial UTC days touch individual trades. Whole days use the rollup.
    let sql="SELECT kind,COUNT(*) n,SUM(elapsed_ms) ms FROM c2c_merchant_timings WHERE merchant=?1 AND finished_ms>=?2 AND finished_ms<?3 GROUP BY kind
      UNION ALL SELECT kind,samples,total_ms FROM c2c_timing_days WHERE merchant=?1 AND day>=?4 AND day<?5
      UNION ALL SELECT kind,COUNT(*),SUM(elapsed_ms) FROM c2c_merchant_timings WHERE merchant=?1 AND finished_ms>=?6 AND finished_ms<=?7 GROUP BY kind";
    let rows = sqlx::query(sql)
        .bind(merchant)
        .bind(since)
        .bind(first_full * DAY)
        .bind(first_full)
        .bind(at / DAY)
        .bind(at / DAY * DAY)
        .bind(at)
        .fetch_all(c)
        .await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let mut result = json!({});
    for kind in ["pay", "release"] {
        let mut samples = 0i64;
        let mut total = 0i128;
        for r in rows.iter().filter(|r| r.get::<&str, _>("kind") == kind) {
            samples += r.get::<i64, _>("n");
            total += i128::from(r.get::<i64, _>("ms"));
        }
        if samples > 0 {
            result[kind] = json!({"samples":samples,"averageMs":((total+i128::from(samples)/2)/i128::from(samples)) as i64});
        }
    }
    Ok(Some(result))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueuePage {
    after: Option<i64>,
    limit: Option<usize>,
}
pub async fn platform(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<QueuePage>,
) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    u.admin()?;
    let limit = q.limit.unwrap_or(30);
    ensure(
        (1..=100).contains(&limit) && q.after.is_none_or(|i| i > 0),
        "核收队列分页无效",
    )?;
    let rows=sqlx::query("SELECT w.seq,w.order_id,w.seller,w.buyer,e.at_ms started,o.fiat,o.quantity,o.method,
        (SELECT at_ms FROM c2c_release_notices n WHERE n.period=w.seq AND n.event='remind' ORDER BY n.seq DESC LIMIT 1) reminded
        FROM c2c_release_periods w INDEXED BY c2c_release_platform_queue JOIN p2p_orders o ON o.id=w.order_id LEFT JOIN c2c_order_events e ON e.seq=w.opened
        WHERE w.ended IS NULL AND w.seq>? ORDER BY w.seq LIMIT ?")
        .bind(q.after.unwrap_or(0)).bind((limit+1) as i64).fetch_all(&mut *c).await?;
    let items=rows.iter().take(limit).map(|r|json!({"period":r.get::<i64,_>("seq").to_string(),"order":r.get::<&str,_>("order_id"),"buyer":r.get::<&str,_>("buyer"),
        "seller":r.get::<&str,_>("seller"),"startedMs":r.get::<Option<i64>,_>("started"),"remindedMs":r.get::<Option<i64>,_>("reminded"),
        "method":crate::c2c_market::order_method(r.get("method")),"fiat":fmt(r.get("fiat")),"quantity":fmt(r.get("quantity"))})).collect::<Vec<_>>();
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    Ok(Json(
        json!({"items":items,"next":next,"serverTime":now_ms()}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Connection;

    #[tokio::test]
    async fn thirty_days_include_exact_endpoints_and_keep_merchant_roles_separate() {
        let mut db = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql("CREATE TABLE c2c_merchant_timings(merchant TEXT,kind TEXT,finished_ms INTEGER,elapsed_ms INTEGER);
            CREATE TABLE c2c_timing_days(merchant TEXT,kind TEXT,day INTEGER,samples INTEGER,total_ms INTEGER);").execute(&mut db).await.unwrap();
        let start = 10 * DAY + 1400;
        let end = start + 30 * DAY;
        for (merchant, kind, at, duration) in [
            ("m", "release", start - 1, 1000),
            ("m", "release", start, 3),
            ("m", "release", 11 * DAY, 7),
            ("m", "release", 40 * DAY, 11),
            ("m", "release", end, 17),
            ("m", "release", end + 1, 1000),
            ("m", "pay", 15 * DAY, 18),
            ("other", "pay", end, 4000),
        ] {
            sqlx::query("INSERT INTO c2c_merchant_timings VALUES(?,?,?,?)")
                .bind(merchant)
                .bind(kind)
                .bind(at)
                .bind(duration)
                .execute(&mut db)
                .await
                .unwrap();
        }
        sqlx::query("INSERT INTO c2c_timing_days SELECT merchant,kind,finished_ms/86400000,count(*),sum(elapsed_ms) FROM c2c_merchant_timings GROUP BY merchant,kind,finished_ms/86400000")
            .execute(&mut db).await.unwrap();
        assert_eq!(
            timings(&mut db, "m", end).await.unwrap(),
            Some(
                json!({"release":{"samples":4,"averageMs":10},"pay":{"samples":1,"averageMs":18}})
            )
        );
        assert_eq!(timings(&mut db, "missing", end).await.unwrap(), None);
        // At midnight the lower endpoint belongs to the first complete UTC day.
        let result = timings(&mut db, "m", 40 * DAY).await.unwrap().unwrap();
        assert_eq!(result["release"], json!({"samples":4,"averageMs":255}));
    }
}
