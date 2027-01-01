// A private order inbox for the two trading parties. Only order identifiers and
// revisions enter the socket. Payment instructions and chat text use scoped REST reads.
use crate::{auth, core::*};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let existed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='c2c_party_activity' AND type='table')").fetch_one(&mut *c).await?;
    sqlx::raw_sql(include_str!("../c2c_activity.sql"))
        .execute(&mut *c)
        .await?;
    if !existed {
        sqlx::raw_sql(include_str!("c2c_activity/backfill.sql"))
            .execute(c)
            .await?;
    }
    Ok(())
}
pub async fn revision(c: &mut SqliteConnection, uid: &str) -> Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT revision FROM c2c_activity_heads WHERE uid=?")
            .bind(uid)
            .fetch_optional(c)
            .await?
            .unwrap_or(0),
    )
}
pub async fn summary(c: &mut SqliteConnection, uid: &str, after: Option<i64>) -> Result<Value> {
    let (rev, unread) = sqlx::query_as::<_, (i64, i64)>(
        "SELECT revision,unread FROM c2c_activity_heads WHERE uid=?",
    )
    .bind(uid)
    .fetch_optional(&mut *c)
    .await?
    .unwrap_or_default();
    let mut result = json!({"revision":rev.to_string(),"unreadChats":unread,"takerSlots":crate::c2c_taker_slots::usage(c,uid).await?});
    if let Some(from) = after {
        // Coalesce repeated changes to one order. A very large gap invalidates the
        // visible page; per-order timelines and complete conversations are retained.
        let rows=sqlx::query("SELECT a.order_id,a.activity FROM c2c_party_activity a CROSS JOIN p2p_orders o WHERE a.uid=? AND a.activity>? AND o.id=a.order_id AND a.uid IN(o.buyer,o.seller) ORDER BY a.activity DESC LIMIT 65")
            .bind(uid).bind(from).fetch_all(&mut *c).await?;
        result["changed"] = if rows.len() > 64 {
            Value::Null
        } else {
            json!(rows.iter().map(|r|json!({"id":r.get::<&str,_>("order_id"),"revision":r.get::<i64,_>("activity").to_string()})).collect::<Vec<_>>())
        };
        result["releaseAttention"] = json!(crate::c2c_release_wait::attention(c, uid).await?);
        result["appealAttention"] = json!(crate::c2c_appeals::attention(c, uid).await?);
        result["cancellation"] = crate::c2c_cancellations::account(c, uid).await?;
    }
    Ok(result)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    scope: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
}
pub async fn inbox(
    State(app): State<App>,
    h: HeaderMap,
    Query(p): Query<Page>,
) -> Result<Json<Value>> {
    let limit = p.limit.unwrap_or(20);
    ensure(
        (1..=50).contains(&limit) && p.before.is_none_or(|n| n > 0),
        "订单消息分页无效",
    )?;
    let scope = p.scope.as_deref().unwrap_or("all");
    let filter = match scope {
        "all" => "",
        "unread" => "AND incoming>seen",
        _ => return Err(bad("订单消息筛选无效")),
    };
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let sql=format!("WITH page AS MATERIALIZED (SELECT * FROM c2c_party_activity WHERE uid=?1 AND activity<?2 {filter} ORDER BY activity DESC LIMIT ?3)
        SELECT a.order_id,o.state,o.quantity,o.fiat,o.buyer=?1 buying,u.nick peer,a.activity,a.kind,a.at_ms,a.incoming,a.seen,
        g.message IS NOT NULL automatic,m.seq message_seq,m.sender=?1 mine,substr(m.body,1,80) preview FROM page a CROSS JOIN p2p_orders o CROSS JOIN users u
        LEFT JOIN c2c_messages m ON m.seq=a.last_chat AND m.order_id=o.id LEFT JOIN c2c_opening_messages g ON g.message=m.seq
        WHERE o.id=a.order_id AND a.uid IN(o.buyer,o.seller) AND u.id=CASE WHEN o.buyer=?1 THEN o.seller ELSE o.buyer END ORDER BY a.activity DESC");
    let rows = sqlx::query(&sql)
        .bind(&u.id)
        .bind(p.before.unwrap_or(i64::MAX))
        .bind((limit + 1) as i64)
        .fetch_all(&mut *tx)
        .await?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("activity").to_string());
    let items:Vec<_>=rows.iter().take(limit).map(|r|{
        let incoming:i64=r.get("incoming");
        json!({"id":r.get::<&str,_>("order_id"),"revision":r.get::<i64,_>("activity").to_string(),
            "state":r.get::<&str,_>("state"),"role":if r.get::<bool,_>("buying"){"buyer"}else{"seller"},
            "quantity":fmt(r.get("quantity")),"fiat":fmt(r.get("fiat")),"peer":r.get::<&str,_>("peer"),
            "atMs":r.get::<i64,_>("at_ms"),"kind":r.get::<&str,_>("kind"),"unread":incoming>r.get::<i64,_>("seen"),
            "lastMessage":r.get::<Option<i64>,_>("message_seq").map(|seq|{let mut msg=json!({"seq":seq.to_string(),"mine":r.get::<bool,_>("mine"),"preview":r.get::<&str,_>("preview")});if r.get::<bool,_>("automatic"){msg["automatic"]=json!(true);}msg})})
    }).collect();
    let index = summary(&mut tx, &u.id, None).await?;
    tx.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"scope":scope,"summary":index,"items":items,"next":next}),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Read {
    through: String,
}
async fn read_state(
    c: &mut SqliteConnection,
    uid: &str,
    order: &str,
    through: i64,
) -> Result<(i64, i64)> {
    let (incoming,seen,valid):(i64,i64,bool)=sqlx::query_as(
        "SELECT a.incoming,a.seen,EXISTS(SELECT 1 FROM c2c_messages m WHERE m.seq=?3 AND m.order_id=a.order_id AND m.sender=CASE WHEN o.buyer=a.uid THEN o.seller ELSE o.buyer END)
         FROM c2c_party_activity a JOIN p2p_orders o ON o.id=a.order_id WHERE a.uid=?1 AND a.order_id=?2 AND a.uid IN(o.buyer,o.seller)")
        .bind(uid).bind(order).bind(through).fetch_optional(c).await?
        .ok_or_else(||Error(StatusCode::NOT_FOUND,"订单会话不存在".into()))?;
    ensure(valid && through <= incoming, "已读位置不属于本单收到的消息")?;
    Ok((incoming, seen))
}
pub async fn seen(
    State(app): State<App>,
    h: HeaderMap,
    Path(order): Path<String>,
    Json(p): Json<Read>,
) -> Result<Json<Value>> {
    let through = p
        .through
        .parse::<i64>()
        .ok()
        .filter(|n| *n > 0 && n.to_string() == p.through)
        .ok_or_else(|| bad("已读位置无效"))?;
    ensure(uuid::Uuid::parse_str(&order).is_ok(), "订单编号无效")?;
    let ack = |uid: &str, seen: i64, incoming: i64| {
        Json(json!({"owner":uid,"order":order,"seen":seen.to_string(),"unread":incoming>seen}))
    };
    {
        let mut read = app.db.begin().await?;
        let u = auth::user(&mut read, &h).await?;
        let (incoming, seen) = read_state(&mut read, &u.id, &order, through).await?;
        read.commit().await?;
        if through <= seen {
            return Ok(ack(&u.id, seen, incoming));
        }
    }
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    let (incoming, seen) = read_state(&mut tx, &u.id, &order, through).await?;
    if through > seen {
        let rev: i64 = sqlx::query_scalar(
            "UPDATE c2c_activity_heads SET revision=revision+1 WHERE uid=? RETURNING revision",
        )
        .bind(&u.id)
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query("UPDATE c2c_party_activity SET seen=?,revision=? WHERE uid=? AND order_id=?")
            .bind(through)
            .bind(rev)
            .bind(&u.id)
            .bind(&order)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(ack(&u.id, seen.max(through), incoming))
}
pub async fn audit(c: &mut SqliteConnection) -> Result<(bool, i64)> {
    let (tables,objects,newer):(i64,i64,bool)=sqlx::query_as(
        "SELECT count(*) FILTER(WHERE type='table' AND name IN('c2c_activity_heads','c2c_party_activity')),
          count(*) FILTER(WHERE name IN('c2c_activity_input','c2c_activity_add','c2c_activity_first_unread',
            'c2c_activity_unread_change','c2c_activity_order_created','c2c_activity_order_changed','c2c_activity_message',
            'c2c_activity_cancel_requested','c2c_activity_cancel_answer','c2c_activity_review_open','c2c_activity_review_closed')),
          EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='convert_plans') FROM sqlite_schema")
        .fetch_one(&mut *c).await?;
    // An archive signed before the private inbox existed still has its C2C escrow,
    // payment records and merchant bond. The reconciliation checks those independently.
    if tables == 0 && objects == 0 && !newer {
        return Ok((false, 0));
    }
    if tables != 2 || objects != 11 {
        return Ok((false, 1));
    }
    let differences = sqlx::query_scalar(include_str!("c2c_activity/audit.sql"))
        .fetch_one(c)
        .await?;
    Ok((true, differences))
}
