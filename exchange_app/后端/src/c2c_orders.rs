use crate::{auth, core::*};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

pub const ORDER_ROWS:&str="SELECT o.id,o.ad,o.buyer,o.seller,o.quantity,o.fiat,o.method,
 CASE WHEN receivable.id IS NOT NULL THEN o.payinfo ELSE '' END payinfo,
 CASE WHEN receivable.id IS NOT NULL THEN EXISTS(SELECT 1 FROM c2c_order_payees x JOIN c2c_payee_versions v ON v.method=x.method AND v.revision=x.revision WHERE x.order_id=o.id AND v.qr<>'') ELSE 0 END has_payee_qr,
 CAST(w.seq AS TEXT) release_period,entry.at_ms release_started, o.state,o.deadline,o.created,CAST(cc.seq AS TEXT) cancel_id,cc.reason cancel_reason,cc.due_ms cancel_due,CAST(rv.seq AS TEXT) review_id,rv.phase review_phase,rv.state review_state,(rv.restricted_at IS NOT NULL) review_restricted,b.nick buyer_name,s.nick seller_name,i.channel,r.reference payment_reference,
 r.paid payment_time,r.refund_ref,r.refunded refund_time,
 CASE WHEN mc.state='rejected' AND mc.reviewed_by=mc.proposed_by THEN 'withdrawn' ELSE mc.state END claim_state,mc.amount claim_amount
 FROM p2p_orders o LEFT JOIN c2c_release_periods w ON w.order_id=o.id AND w.ended IS NULL LEFT JOIN c2c_order_events entry ON entry.seq=w.opened LEFT JOIN c2c_cancellations cc ON cc.order_id=o.id AND cc.state='waiting' LEFT JOIN c2c_reviews rv ON rv.seq=(SELECT seq FROM c2c_reviews WHERE order_id=o.id ORDER BY seq DESC LIMIT 1) JOIN users b ON b.id=o.buyer JOIN users s ON s.id=o.seller
 LEFT JOIN c2c_receivable_orders receivable ON receivable.id=o.id
 LEFT JOIN sandbox_intents i ON i.order_id=o.id LEFT JOIN sandbox_receipts r ON r.order_id=o.id
 LEFT JOIN merchant_claims mc ON mc.id=(SELECT id FROM merchant_claims WHERE order_id=o.id ORDER BY created DESC,rowid DESC LIMIT 1)";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    before: Option<String>,
    limit: Option<usize>,
    state: Option<String>,
}
pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<History>,
) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    let server_time = now_ms();
    let size = q.limit.unwrap_or(20);
    ensure((1..=50).contains(&size), "每页 1 至 50 笔")?;
    let filter = match q.state.as_deref().unwrap_or("all") {
        "all" => "",
        "cancel_inbox" | "release_inbox" | "taker_open" => "",
        "open" => " AND o.state IN ('pending','paid','disputed')",
        "closed" => " AND o.state NOT IN ('pending','paid','disputed')",
        _ => return Err(bad("订单状态无效")),
    };
    let inbox = q.state.as_deref() == Some("cancel_inbox");
    let releases = q.state.as_deref() == Some("release_inbox");
    let before = if let Some(id) = q.before {
        ensure(inbox || releases || id.len() == 36, "翻页位置无效")?;
        if releases {
            let seq = id.parse::<i64>().map_err(|_| bad("核收待办分页位置无效"))?;
            let valid: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM c2c_release_periods WHERE seq=? AND seller=?)",
            )
            .bind(seq)
            .bind(&u.id)
            .fetch_one(&mut *c)
            .await?;
            ensure(valid, "核收待办分页位置无效")?;
            seq
        } else if inbox {
            sqlx::query_scalar("SELECT seq FROM c2c_cancellations WHERE seq=? AND seller=?")
                .bind(id.parse::<i64>().map_err(|_| bad("取消待办分页位置无效"))?)
                .bind(&u.id)
                .fetch_one(&mut *c)
                .await?
        } else {
            sqlx::query_scalar::<_, i64>(
                "SELECT rowid FROM p2p_orders WHERE id=? AND (buyer=? OR seller=?)",
            )
            .bind(id)
            .bind(&u.id)
            .bind(&u.id)
            .fetch_one(&mut *c)
            .await?
        }
    } else if releases {
        0
    } else {
        i64::MAX
    };
    let query = if releases {
        format!("WITH page AS MATERIALIZED (SELECT order_id FROM c2c_release_periods INDEXED BY c2c_release_seller_queue WHERE seller=?1 AND ended IS NULL AND seq>?2 ORDER BY seq LIMIT ?3)
          {ORDER_ROWS} WHERE o.id IN(SELECT order_id FROM page) ORDER BY w.seq")
    } else if q.state.as_deref() == Some("taker_open") {
        format!("WITH page AS MATERIALIZED (SELECT t.order_id FROM c2c_open_takers t JOIN p2p_orders p ON p.id=t.order_id WHERE t.uid=?1 AND p.rowid<?2 ORDER BY p.rowid DESC LIMIT ?3)
        {ORDER_ROWS} WHERE o.id IN (SELECT order_id FROM page) ORDER BY o.rowid DESC")
    } else if inbox {
        format!("WITH page AS MATERIALIZED (SELECT order_id FROM c2c_cancellations WHERE seller=?1 AND state='waiting' AND seq<?2 ORDER BY seq DESC LIMIT ?3)
        {ORDER_ROWS} WHERE o.id IN (SELECT order_id FROM page) ORDER BY cc.seq DESC")
    } else {
        format!(
            "{ORDER_ROWS} WHERE (o.buyer=?1 OR o.seller=?1) AND o.rowid<?2 {filter} ORDER BY o.rowid DESC LIMIT ?3"
        )
    };
    let mut items: Vec<_> = sqlx::query(&query)
        .bind(&u.id)
        .bind(before)
        .bind((size + 1) as i64)
        .fetch_all(&mut *c)
        .await?
        .into_iter()
        .map(row)
        .collect();
    let next = if items.len() > size {
        items.truncate(size);
        Some(
            items[size - 1][if releases {
                "release_period"
            } else if inbox {
                "cancel_id"
            } else {
                "id"
            }]
            .clone(),
        )
    } else {
        None
    };
    items
        .iter_mut()
        .for_each(crate::c2c_market::redact_order_method);
    let revision = crate::c2c_activity::revision(&mut c, &u.id).await?;
    c.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"serverTime":server_time,"activityRevision":revision.to_string(),"items":items,"next":next}),
    ))
}

async fn order_state(c: &mut SqliteConnection, uid: &str, order: &str) -> Result<(String, bool)> {
    ensure(order.len() == 36, "订单编号无效")?;
    Ok(
        sqlx::query_as("SELECT state,EXISTS(SELECT 1 FROM c2c_reviews WHERE order_id=o.id AND state='open') FROM p2p_orders o WHERE id=? AND (buyer=? OR seller=?)")
            .bind(order)
            .bind(uid)
            .bind(uid)
            .fetch_one(c)
            .await?,
    )
}
fn open((state, review): &(String, bool)) -> bool {
    *review || matches!(state.as_str(), "pending" | "paid" | "disputed")
}
pub async fn send(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    let oid = text(v, "order", 64)?;
    let body = text(v, "body", 1200)?;
    ensure(
        open(&order_state(c, &u.id, oid).await?),
        "订单已结束，聊天记录只读",
    )?;
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM c2c_human_messages WHERE order_id=? AND sender=? AND at_ms>?",
    )
    .bind(oid)
    .bind(&u.id)
    .bind(now_ms() - 60_000)
    .fetch_one(&mut *c)
    .await?;
    ensure(count < 30, "发送过于频繁，请稍候")?;
    let seq = sqlx::query("INSERT INTO c2c_messages(order_id,sender,body,at_ms) VALUES(?,?,?,?)")
        .bind(oid)
        .bind(&u.id)
        .bind(body)
        .bind(now_ms())
        .execute(c)
        .await?
        .last_insert_rowid();
    Ok(json!({"seq":seq.to_string()}))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Messages {
    order: String,
    before: Option<i64>,
    limit: Option<usize>,
}
pub async fn messages(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<Messages>,
) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    let state = order_state(&mut c, &u.id, &q.order).await?;
    let size = q.limit.unwrap_or(20);
    let before = q.before.unwrap_or(i64::MAX);
    ensure((1..=60).contains(&size) && before > 0, "聊天翻页位置无效")?;
    let rows=sqlx::query("SELECT m.seq,m.sender,m.body,m.at_ms,u.nick,g.message IS NOT NULL AS automatic FROM c2c_messages m LEFT JOIN c2c_opening_messages g ON g.message=m.seq JOIN users u ON u.id=m.sender WHERE m.order_id=? AND m.seq<? ORDER BY m.seq DESC LIMIT ?")
        .bind(&q.order).bind(before).bind((size+1) as i64).fetch_all(&mut *c).await?;
    let next = (rows.len() > size).then(|| rows[size - 1].get::<i64, _>("seq").to_string());
    let items:Vec<_>=rows.iter().take(size).rev().map(|r|{let mut m=json!({"seq":r.get::<i64,_>("seq").to_string(),"nick":r.get::<&str,_>("nick"),"mine":r.get::<&str,_>("sender")==u.id,"body":r.get::<&str,_>("body"),"atMs":r.get::<i64,_>("at_ms")});if r.get::<bool,_>("automatic"){m["automatic"]=json!(true);}m}).collect();
    c.commit().await?;
    Ok(Json(
        json!({"order":q.order,"owner":u.id,"state":state.0,"writable":open(&state),"items":items,"next":next}),
    ))
}
