use crate::core::*;
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

const LIMIT: i64 = 2;
const SCHEMA: &str = "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN ('c2c_taker_epoch','c2c_taker_admissions')";
const GUARD: &str = "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='c2c_taker_reserve')";

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let count: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    ensure(
        count == 2
            || (count == 0
                && !sqlx::query_scalar::<_, bool>(GUARD)
                    .fetch_one(&mut *c)
                    .await?),
        "C2C 接单名额凭证不完整，请核对备份",
    )?;
    if count == 2 {
        ensure(
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM c2c_taker_epoch WHERE singleton=1)",
            )
            .fetch_one(&mut *c)
            .await?,
            "缺少 C2C 接单规则生效记录",
        )?;
    }
    sqlx::raw_sql(include_str!("../c2c_taker_slots.sql"))
        .execute(c)
        .await?;
    Ok(())
}
pub async fn available(c: &mut SqliteConnection, uid: &str) -> Result<()> {
    let full: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM c2c_open_takers WHERE uid=? LIMIT 1 OFFSET ?)",
    )
    .bind(uid)
    .bind(LIMIT - 1)
    .fetch_one(c)
    .await?;
    ensure(!full, "已有两笔主动下单的未结 C2C 订单，请先处理已有订单")
}
pub async fn usage(c: &mut SqliteConnection, uid: &str) -> Result<Value> {
    let used: i64 = sqlx::query_scalar("SELECT count(*) FROM c2c_open_takers WHERE uid=?")
        .bind(uid)
        .fetch_one(c)
        .await?;
    Ok(json!({"limit":LIMIT,"used":used,"remaining":(LIMIT-used).max(0)}))
}
pub async fn receipt(
    c: &mut SqliteConnection,
    order: &str,
    observer: &User,
) -> Result<Option<Value>> {
    let prior:Option<i64>=sqlx::query_scalar("SELECT occupied_before FROM c2c_taker_admissions WHERE order_id=? AND (taker=? OR ?='admin')").bind(order).bind(&observer.id).bind(&observer.role).fetch_optional(c).await?;
    Ok(prior.map(|p| json!({"limit":LIMIT,"usedBefore":p,"usedAfter":p+1})))
}
pub async fn audit(c: &mut SqliteConnection, mut emit: impl FnMut(Value)) -> Result<(i64, i64)> {
    let count: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    if count != 2 {
        let incomplete = count != 0 || sqlx::query_scalar::<_, bool>(GUARD).fetch_one(c).await?;
        if incomplete {
            emit(json!({"checks":["taker_slot_schema"]}));
        }
        return Ok((0, i64::from(incomplete)));
    }
    let intact:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_taker_epoch WHERE singleton=1 AND after_event<=COALESCE((SELECT max(seq) FROM c2c_order_events),0)) AND (SELECT count(*) FROM sqlite_schema WHERE name IN ('c2c_taker_reserve','c2c_taker_reopen','c2c_active_taker_insert','c2c_active_taker_state'))=4").fetch_one(&mut *c).await?;
    let mut issues = i64::from(!intact);
    if !intact {
        emit(json!({"checks":["taker_slot_schema"]}));
    }
    let receipts: i64 = sqlx::query_scalar("SELECT count(*) FROM c2c_taker_admissions")
        .fetch_one(&mut *c)
        .await?;
    // Rewind actual order-state transitions from current open orders. This also covers
    // outstanding orders created before the limit was introduced without changing them.
    let mut rows=sqlx::query("WITH changes AS (
       SELECT e.seq,e.order_id,e.previous,e.state,CASE a.side WHEN 'sell' THEN o.buyer ELSE o.seller END uid,
       (e.state IN ('pending','paid','disputed'))-COALESCE(e.previous IN ('pending','paid','disputed'),0) delta
       FROM c2c_order_events e JOIN p2p_orders o ON o.id=e.order_id JOIN ads a ON a.id=o.ad
       WHERE e.seq>(SELECT after_event FROM c2c_taker_epoch) AND
       (e.state IN ('pending','paid','disputed'))<>COALESCE(e.previous IN ('pending','paid','disputed'),0)),
       open_now AS (SELECT uid,count(*) n FROM c2c_open_takers GROUP BY uid),
       expected AS (SELECT c.*,COALESCE(n,0)-SUM(delta) OVER(PARTITION BY c.uid ORDER BY seq DESC ROWS UNBOUNDED PRECEDING) prior
       FROM changes c LEFT JOIN open_now USING(uid)),
       admissions AS (SELECT * FROM expected WHERE previous IS NULL AND delta=1)
       SELECT x.order_id,x.uid FROM admissions x LEFT JOIN c2c_taker_admissions r USING(order_id)
       WHERE r.taker IS NOT x.uid OR r.occupied_before IS NOT x.prior OR x.prior NOT BETWEEN 0 AND 1
       UNION ALL SELECT r.order_id,r.taker FROM c2c_taker_admissions r WHERE NOT EXISTS(SELECT 1 FROM admissions a WHERE a.order_id=r.order_id)").fetch(c);
    while let Some(r) = rows.try_next().await? {
        issues += 1;
        emit(
            json!({"order":r.get::<&str,_>("order_id"),"user":r.get::<&str,_>("uid"),"checks":["taker_slot_booking"]}),
        );
    }
    Ok((receipts, issues))
}
