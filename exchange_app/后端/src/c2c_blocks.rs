use crate::{auth, core::*};
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

pub fn unchanged(revision: &i64) -> bool {
    *revision == 0
}

fn conflict(message: &str) -> Error {
    Error(StatusCode::CONFLICT, message.into())
}

async fn peer_name(c: &mut SqliteConnection, owner: &str, peer: &str) -> Result<String> {
    ensure(peer != owner, "请选择其他交易对手")?;
    ensure(
        !peer.is_empty()
            && peer.len() <= 64
            && peer
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
        "请输入完整的交易对手编号",
    )?;
    sqlx::query_scalar("SELECT nick FROM users WHERE id=? AND role='customer'")
        .bind(peer)
        .fetch_optional(c)
        .await?
        .ok_or_else(|| Error(StatusCode::NOT_FOUND, "未找到该交易对手".into()))
}

pub async fn trading_revision(c: &mut SqliteConnection, owner: &str, peer: &str) -> Result<i64> {
    let (blocked, revision): (bool, i64) = sqlx::query_as(
        "SELECT COALESCE(MAX(blocked),0), COALESCE(MAX(revision),0) FROM c2c_block_heads
         WHERE (owner=?1 AND peer=?2) OR (owner=?2 AND peer=?1)",
    )
    .bind(owner)
    .bind(peer)
    .fetch_one(c)
    .await?;
    if blocked {
        return Err(conflict("当前无法与该交易对手建立新的 C2C 订单"));
    }
    Ok(revision)
}

pub async fn check_quote(
    c: &mut SqliteConnection,
    owner: &str,
    peer: &str,
    issued: i64,
) -> Result<()> {
    if trading_revision(c, owner, peer).await? != issued {
        return Err(conflict("交易对手设置已变化，请重新获取报价"));
    }
    Ok(())
}

pub async fn change(
    c: &mut SqliteConnection,
    user: &User,
    v: &Value,
    nonce: &str,
) -> Result<Value> {
    ensure(user.role == "customer", "请使用顾客账户管理交易对手")?;
    ensure(
        v.as_object().is_some_and(|m| {
            m.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "kind" | "peer" | "blocked" | "expectedRevision" | "reason" | "detail"
                )
            })
        }),
        "屏蔽设置包含未知字段",
    )?;
    let peer = text(v, "peer", 64)?;
    peer_name(c, &user.id, peer).await?;
    let blocked = v["blocked"]
        .as_bool()
        .ok_or_else(|| bad("请选择屏蔽或解除屏蔽"))?;
    let reason = v.get("reason").map(|_| text(v, "reason", 32)).transpose()?;
    let detail = if v.get("detail").is_some() {
        text(v, "detail", 160)?
    } else {
        ""
    };
    ensure(!detail.chars().any(char::is_control), "备注包含无效字符")?;
    ensure(
        if blocked {
            matches!(
                reason,
                Some("payment" | "communication" | "terms" | "other")
            ) && (reason != Some("other") || !detail.is_empty())
        } else {
            reason.is_none() && detail.is_empty()
        },
        "请核对本次屏蔽原因",
    )?;
    let current: Option<(i64, bool)> =
        sqlx::query_as("SELECT revision,blocked FROM c2c_block_heads WHERE owner=? AND peer=?")
            .bind(&user.id)
            .bind(peer)
            .fetch_optional(&mut *c)
            .await?;
    let (revision, was_blocked) = current.unwrap_or_default();
    if v["expectedRevision"] != revision.to_string().as_str() || was_blocked == blocked {
        return Err(conflict("交易对手设置已更新，请重新核对"));
    }
    let changed = now_ms();
    let next:i64=sqlx::query_scalar("INSERT INTO c2c_block_changes(owner,peer,blocked,reason,detail,changed_ms,after_event,previous,nonce)
        SELECT ?1,?2,?3,?4,?5,?6,COALESCE(MAX(seq),0),?7,?8 FROM c2c_order_events RETURNING seq")
        .bind(&user.id).bind(peer).bind(blocked).bind(reason).bind(detail).bind(changed)
        .bind(current.map(|r|r.0)).bind(nonce).fetch_one(c).await?;
    Ok(
        json!({"owner":user.id,"peer":peer,"blocked":blocked,"revision":next.to_string(),"changedMs":changed,"previousRevision":revision.to_string(),"reason":reason,"detail":detail}),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    peer: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
}

fn entry(row: &sqlx::sqlite::SqliteRow) -> Value {
    json!({"peer":row.get::<&str,_>("peer"),"nick":row.get::<&str,_>("nick"),"blocked":row.get::<bool,_>("blocked"),
        "revision":row.get::<i64,_>("seq").to_string(),"reason":row.get::<Option<&str>,_>("reason"),
        "detail":row.get::<&str,_>("detail"),"changedMs":row.get::<i64,_>("changed_ms")})
}
const ENTRY: &str =
    "SELECT e.seq,e.peer,e.blocked,e.reason,e.detail,e.changed_ms,u.nick FROM c2c_block_heads h
    JOIN c2c_block_changes e ON e.seq=h.revision JOIN users u ON u.id=h.peer WHERE h.owner=?1";
pub async fn page(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let user = auth::user(&mut tx, &h).await?;
    ensure(user.role == "customer", "请使用顾客账户查看交易对手")?;
    if let Some(peer) = q.peer {
        ensure(
            q.before.is_none() && q.limit.is_none(),
            "查询交易对手时不能指定分页",
        )?;
        let nick = peer_name(&mut tx, &user.id, &peer).await?;
        let row = sqlx::query(&format!("{ENTRY} AND h.peer=?2"))
            .bind(&user.id)
            .bind(&peer)
            .fetch_optional(&mut *tx)
            .await?;
        let status=row.as_ref().map(entry).unwrap_or_else(||json!({"peer":peer,"nick":nick,"revision":"0","blocked":false,"reason":null,"detail":"","changedMs":null}));
        return Ok(Json(json!({"owner":user.id,"item":status})));
    }
    let limit = q.limit.unwrap_or(20);
    ensure((1..=50).contains(&limit), "每页可查询 1 至 50 位交易对手")?;
    if let Some(before) = q.before {
        let own: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM c2c_block_changes WHERE owner=? AND seq=? AND blocked=1)",
        )
        .bind(&user.id)
        .bind(before)
        .fetch_one(&mut *tx)
        .await?;
        ensure(own, "屏蔽名单分页位置无效")?;
    }
    let rows = sqlx::query(&format!(
        "{ENTRY} AND h.blocked=1 AND h.revision<?2 ORDER BY h.revision DESC LIMIT ?3"
    ))
    .bind(&user.id)
    .bind(q.before.unwrap_or(i64::MAX))
    .bind(limit as i64 + 1)
    .fetch_all(&mut *tx)
    .await?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    Ok(Json(
        json!({"owner":user.id,"items":rows.iter().take(limit).map(entry).collect::<Vec<_>>(),"next":next}),
    ))
}

pub async fn market_status(
    c: &mut SqliteConnection,
    viewer: &str,
    peer: &str,
) -> Result<Option<&'static str>> {
    let own: Option<bool> = sqlx::query_scalar(
        "SELECT owner=?1 FROM c2c_block_heads WHERE blocked=1
      AND ((owner=?1 AND peer=?2) OR (owner=?2 AND peer=?1)) ORDER BY owner=?1 DESC LIMIT 1",
    )
    .bind(viewer)
    .bind(peer)
    .fetch_optional(c)
    .await?;
    Ok(own.map(|mine| if mine { "mine" } else { "unavailable" }))
}

pub async fn audit(
    c: &mut SqliteConnection,
    emit: &mut impl FnMut(Value),
) -> Result<(i64, i64, i64)> {
    let schema:i64=sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN('c2c_block_changes','c2c_block_heads','c2c_block_bookings')").fetch_one(&mut *c).await?;
    if schema == 0 {
        let changed: bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.previousRevision')='text' AND json_type(result,'$.peer')='text' AND json_type(result,'$.blocked') IN ('true','false'))").fetch_one(&mut *c).await?;
        if !changed {
            return Ok((0, 0, 0));
        }
    }
    let guards:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE (type='trigger' AND name IN('c2c_block_transition','c2c_block_head','c2c_block_keep_changes','c2c_block_keep_history','c2c_block_new_order','c2c_block_booked','c2c_block_keep_booking','c2c_block_keep_booking_event')) OR (type='view' AND name='c2c_unavailable_pairs')").fetch_one(&mut *c).await?;
    let invalid_schema = schema != 3 || guards != 9;
    if invalid_schema {
        emit(json!({"checks":["counterparty_schema"]}));
    }
    if schema != 3 {
        return Ok((0, 0, 1));
    }
    let (active,orders):(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM c2c_block_heads WHERE blocked=1),(SELECT count(*) FROM c2c_block_bookings)").fetch_one(&mut *c).await?;
    use futures_util::TryStreamExt;
    let mut rows = sqlx::query(include_str!("c2c_block_checks.sql")).fetch(c);
    let mut errors = i64::from(invalid_schema);
    while let Some(row) = rows.try_next().await? {
        emit(
            json!({"checks":[row.get::<&str,_>("issue")],"user":row.get::<Option<&str>,_>("uid"),"order":row.get::<Option<&str>,_>("order_id")}),
        );
        errors += 1;
    }
    Ok((active, orders, errors))
}
