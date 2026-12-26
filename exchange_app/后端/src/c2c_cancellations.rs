use crate::{core::*, p2p};
use serde_json::{Value, json};
use sqlx::{Connection, Row, SqliteConnection, sqlite::SqliteRow};

const RESPONSE_MS: i64 = 10 * 60_000;
const CHAT_WAIT_MS: i64 = 15 * 60_000;
const DAY_MS: i64 = 86_400_000;
const LIMIT: i64 = 3;

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let existed: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='c2c_pending_deadlines' AND type='table')")
        .fetch_one(&mut *c).await?;
    sqlx::raw_sql(include_str!("../c2c_cancellations.sql"))
        .execute(&mut *c)
        .await?;
    if !existed {
        sqlx::query("INSERT INTO c2c_pending_deadlines(order_id,due_ms,taker) SELECT o.id,o.deadline*1000,CASE WHEN a.owner<>o.buyer THEN o.buyer END FROM p2p_orders o JOIN ads a ON a.id=o.ad WHERE o.state='pending'").execute(c).await?;
    }
    Ok(())
}

async fn counts(c: &mut SqliteConnection, uid: &str, time: i64) -> Result<(i64, i64)> {
    let start = time.div_euclid(DAY_MS) * DAY_MS;
    Ok(sqlx::query_as("SELECT count(*) FILTER(WHERE bucket='buyer'),count(*) FILTER(WHERE bucket='seller') FROM (
        SELECT bucket FROM c2c_cancellations WHERE buyer=?1 AND bucket IN ('buyer','seller') AND ended_ms BETWEEN ?2 AND ?3
        UNION ALL SELECT bucket FROM c2c_pending_deadlines WHERE taker=?1 AND bucket IN ('buyer','seller') AND due_ms BETWEEN ?2 AND ?3)")
        .bind(uid).bind(start).bind(time).fetch_one(c).await?)
}
pub async fn restricted_for_taking(c: &mut SqliteConnection, uid: &str) -> Result<bool> {
    let (buyer, seller) = counts(c, uid, now_ms()).await?;
    Ok(buyer >= LIMIT || seller >= LIMIT)
}
pub async fn can_take(c: &mut SqliteConnection, uid: &str) -> Result<()> {
    ensure(
        !restricted_for_taking(c, uid).await?,
        "今日 C2C 主动下单取消次数已达上限，下一个 UTC 零点（北京时间 08:00）恢复，已有订单可继续处理",
    )
}
pub async fn account(c: &mut SqliteConnection, uid: &str) -> Result<Value> {
    let time = now_ms();
    let (buyer, seller) = counts(c, uid, time).await?;
    let inbox: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM c2c_cancellations WHERE seller=? AND state='waiting')",
    )
    .bind(uid)
    .fetch_one(c)
    .await?;
    Ok(
        json!({"owner":uid,"buyer":buyer,"seller":seller,"limit":LIMIT,"nextDayMs":(time.div_euclid(DAY_MS)+1)*DAY_MS,
        "restricted":buyer>=LIMIT||seller>=LIMIT,"waitingForMe":inbox}),
    )
}
async fn waiting(c: &mut SqliteConnection, oid: &str) -> Result<Option<(i64, i64)>> {
    Ok(sqlx::query_as(
        "SELECT seq,due_ms FROM c2c_cancellations WHERE order_id=? AND state='waiting'",
    )
    .bind(oid)
    .fetch_optional(c)
    .await?)
}

pub async fn active_request(c: &mut SqliteConnection, oid: &str) -> Result<bool> {
    let current = waiting(c, oid).await?;
    ensure(
        current.is_none_or(|(_, due)| now_ms() < due),
        "取消确认期限已到，请刷新订单",
    )?;
    Ok(current.is_some())
}

async fn add(
    c: &mut SqliteConnection,
    oid: &str,
    reason: &str,
    state: &str,
    time: i64,
    chat: Option<i64>,
) -> Result<i64> {
    let wait = state == "waiting";
    let seq=sqlx::query("INSERT INTO c2c_cancellations(order_id,buyer,seller,taker_buyer,reason,state,opened_ms,due_ms,ended_ms,actor,chat_seq)
        SELECT o.id,o.buyer,o.seller,o.buyer<>a.owner,?2,?3,?4,?5,?6,CASE WHEN ?3<>'expired' THEN o.buyer END,?7
        FROM p2p_orders o JOIN ads a ON a.id=o.ad WHERE o.id=?1 AND o.state='pending' RETURNING seq")
        .bind(oid).bind(reason).bind(state).bind(time).bind(wait.then_some(time+RESPONSE_MS)).bind((!wait).then_some(time)).bind(chat)
        .fetch_one(c).await?.get("seq");
    Ok(seq)
}

// The first buyer message after the seller's most recent reply starts the unanswered period.
async fn unanswered(c: &mut SqliteConnection, r: &SqliteRow, at: i64) -> Result<Option<i64>> {
    let evidence:Option<(i64,i64)>=sqlx::query_as("SELECT seq,at_ms FROM c2c_human_messages WHERE order_id=?1 AND sender=?2 AND seq>COALESCE(
        (SELECT MAX(seq) FROM c2c_human_messages WHERE order_id=?1 AND sender=?3),0) ORDER BY seq LIMIT 1")
        .bind(r.get::<&str,_>("id")).bind(r.get::<&str,_>("buyer")).bind(r.get::<&str,_>("seller")).fetch_optional(c).await?;
    Ok(evidence
        .filter(|(_, sent)| *sent <= at - CHAT_WAIT_MS)
        .map(|e| e.0))
}

pub async fn quote(
    axum::extract::State(app): axum::extract::State<App>,
    h: axum::http::HeaderMap,
    axum::extract::Path(oid): axum::extract::Path<String>,
) -> Result<axum::Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = crate::auth::user(&mut tx, &h).await?;
    let r=sqlx::query("SELECT o.*,a.owner merchant_id FROM p2p_orders o JOIN ads a ON a.id=o.ad WHERE o.id=? AND o.buyer=?")
        .bind(&oid).bind(&u.id).fetch_optional(&mut *tx).await?.ok_or_else(||Error(axum::http::StatusCode::NOT_FOUND,"没有可查询的待付款买单".into()))?;
    let at = now_ms();
    let deadline = r.get::<i64, _>("deadline") * 1000;
    let awaiting = waiting(&mut tx, &oid).await?;
    ensure(
        r.get::<&str, _>("state") == "pending" && deadline > at && awaiting.is_none(),
        "订单状态或期限已变化，请刷新",
    )?;
    let quota = account(&mut tx, &u.id).await?;
    let silent = unanswered(&mut tx, &r, at).await?.is_some();
    Ok(axum::Json(
        json!({"owner":u.id,"order":oid,"deadline":deadline,"serverTime":at,"responseMs":RESPONSE_MS,"silent":silent,
        "quantity":fmt(r.get("quantity")),"fiat":fmt(r.get("fiat")),"taker":r.get::<&str,_>("merchant_id")!=u.id,"quota":quota}),
    ))
}

pub async fn cancel(c: &mut SqliteConnection, u: &User, r: &SqliteRow, v: &Value) -> Result<Value> {
    let oid = r.get::<&str, _>("id");
    ensure(
        r.get::<&str, _>("state") == "pending" && r.get::<&str, _>("buyer") == u.id,
        "只可取消本人待付款买单",
    )?;
    ensure(waiting(c, oid).await?.is_none(), "已有取消申请，请核对进度")?;
    let time = now_ms();
    if r.get::<i64, _>("deadline") * 1000 <= time {
        ensure(
            v.get("expectedOutcome").is_none(),
            "付款期限已到，请刷新订单",
        )?;
        settle_due(c, r, time).await?;
        return Ok(json!({"id":oid,"state":"expired"}));
    }
    let reason = if v.get("cancelReason").is_some() {
        ensure(
            v["unpaid"] == true,
            "请核对本单尚未付款，已转账可联系卖方或申诉",
        )?;
        choice(
            v,
            "cancelReason",
            &[
                "buyer_changed",
                "buyer_payment",
                "seller_requested",
                "seller_details",
                "seller_silent",
            ],
        )?
    } else {
        ensure(
            v.get("unpaid").is_none() && v.get("expectedOutcome").is_none(),
            "请选择取消原因",
        )?;
        "buyer_cancel"
    };
    let chat = if reason == "seller_silent" {
        unanswered(c, r, time).await?
    } else {
        None
    };
    let state = if reason.starts_with("buyer_") {
        "direct"
    } else if chat.is_some() {
        "unanswered"
    } else {
        "waiting"
    };
    if let Some(expected) = v.get("expectedOutcome") {
        ensure(
            expected.as_str() == Some(state),
            "取消方式已变化，请刷新并重新核对",
        )?;
    }
    let seq = add(c, oid, reason, state, time, chat).await?;
    if state != "waiting" {
        p2p::cancel(c, r, "cancelled").await?;
        crate::c2c_receipts::note(c, oid, &u.id, "cancel", None).await?;
    }
    Ok(json!({"id":oid,"owner":u.id,"request":seq.to_string(),"outcome":state}))
}

async fn finish(
    c: &mut SqliteConnection,
    seq: i64,
    state: &str,
    actor: Option<&str>,
    time: i64,
) -> Result<()> {
    let n = sqlx::query(
        "UPDATE c2c_cancellations SET state=?,actor=?,ended_ms=? WHERE seq=? AND state='waiting'",
    )
    .bind(state)
    .bind(actor)
    .bind(time)
    .bind(seq)
    .execute(c)
    .await?
    .rows_affected();
    ensure(n == 1, "取消申请已处理，请刷新订单")
}
pub async fn decide(
    c: &mut SqliteConnection,
    u: &User,
    r: &SqliteRow,
    v: &Value,
    accept: bool,
) -> Result<Value> {
    let oid = r.get::<&str, _>("id");
    let side = if accept { "seller" } else { "buyer" };
    ensure(
        r.get::<&str, _>("state") == "pending" && r.get::<&str, _>(side) == u.id,
        "当前订单无法执行该取消操作",
    )?;
    let seq = text(v, "request", 20)?
        .parse::<i64>()
        .map_err(|_| bad("取消申请编号无效"))?;
    let (live, due) = waiting(c, oid)
        .await?
        .ok_or_else(|| bad("没有待确认的取消申请"))?;
    let time = now_ms();
    ensure(seq == live && time < due, "取消申请已变化或确认期限已到")?;
    if accept {
        u.active()?;
        ensure(v["unpaid"] == true, "请先核实本单未收款")?;
        finish(c, seq, "accepted", Some(&u.id), time).await?;
        p2p::cancel(c, r, "cancelled").await?;
        crate::c2c_receipts::note(c, oid, &u.id, "cancel_accept", None).await?;
    } else {
        ensure(
            r.get::<i64, _>("deadline") * 1000 > time,
            "原付款期限已过，已转账请从本单发起申诉",
        )?;
        finish(c, seq, "withdrawn", Some(&u.id), time).await?;
    }
    Ok(
        json!({"id":oid,"owner":u.id,"request":seq.to_string(),"outcome":if accept{"accepted"}else{"withdrawn"}}),
    )
}

pub async fn settle_due(c: &mut SqliteConnection, r: &SqliteRow, time: i64) -> Result<bool> {
    if r.get::<&str, _>("state") != "pending" {
        return Ok(false);
    }
    let oid = r.get::<&str, _>("id");
    if let Some((seq, due)) = waiting(c, oid).await? {
        if time < due {
            return Ok(false);
        }
        finish(c, seq, "automatic", None, due).await?;
        p2p::cancel(c, r, "cancelled").await?;
        sqlx::query("UPDATE c2c_order_events SET action='cancel_timeout' WHERE seq=(SELECT MAX(seq) FROM c2c_order_events WHERE order_id=?)").bind(oid).execute(c).await?;
    } else {
        let due = r.get::<i64, _>("deadline") * 1000;
        if time < due {
            return Ok(false);
        }
        add(c, oid, "unpaid_expiry", "expired", due, None).await?;
        p2p::cancel(c, r, "expired").await?;
    }
    Ok(true)
}

pub async fn expire(app: &App) -> Result<bool> {
    const BATCH: usize = 32;
    let time = now_ms();
    let due: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM c2c_pending_deadlines WHERE MAX(due_ms,retry_ms)<=?)",
    )
    .bind(time)
    .fetch_one(&app.db)
    .await?;
    if !due {
        return Ok(false);
    }
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let rows = sqlx::query(
        "SELECT o.* FROM c2c_pending_deadlines d CROSS JOIN p2p_orders o ON o.id=d.order_id
        WHERE MAX(d.due_ms,d.retry_ms)<=? ORDER BY MAX(d.due_ms,d.retry_ms),d.order_id LIMIT ?",
    )
    .bind(time)
    .bind(BATCH as i64)
    .fetch_all(&mut *tx)
    .await?;
    for row in &rows {
        let mut one = tx.begin().await?;
        match settle_due(&mut one, row, time).await {
            Ok(true) => one.commit().await?,
            other => {
                one.rollback().await?;
                let oid = row.get::<&str, _>("id");
                sqlx::query("UPDATE c2c_pending_deadlines SET retry_ms=? WHERE order_id=?")
                    .bind(time + 5_000)
                    .bind(oid)
                    .execute(&mut *tx)
                    .await?;
                eprintln!(
                    "C2C 订单 {oid} 到期处理将重试 {:?}",
                    other.err().map(|e| e.1)
                );
            }
        }
    }
    tx.commit().await?;
    Ok(rows.len() == BATCH)
}

pub async fn history(
    c: &mut SqliteConnection,
    oid: &str,
    before: Option<i64>,
    limit: usize,
    viewer: &str,
    staff: bool,
) -> Result<(Vec<Value>, Option<String>)> {
    if let Some(seq) = before {
        let owned: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM c2c_cancellations WHERE seq=? AND order_id=?)",
        )
        .bind(seq)
        .bind(oid)
        .fetch_one(&mut *c)
        .await?;
        ensure(owned, "取消记录分页位置无效")?;
    }
    let rows=sqlx::query("SELECT r.*,(SELECT json_group_array(json_object('party',CASE n.recipient WHEN r.buyer THEN 'buyer' ELSE 'seller' END,
        'event',n.event,'state',n.state,'transport',n.transport,'attempts',n.attempts,'deliveredMs',n.delivered_ms) ORDER BY n.seq)
        FROM c2c_cancel_notices n WHERE n.request=r.seq AND (n.recipient=?4 OR ?5)) notices FROM c2c_cancellations r
        WHERE order_id=?1 AND seq<?2 ORDER BY seq DESC LIMIT ?3").bind(oid).bind(before.unwrap_or(i64::MAX)).bind((limit+1) as i64).bind(viewer).bind(staff).fetch_all(c).await?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    let items=rows.iter().take(limit).map(|r| -> Result<Value>{
        let actor=r.get::<Option<&str>,_>("actor").map(|a|if a==r.get::<&str,_>("buyer"){"buyer"}else{"seller"});
        let notices:Vec<Value>=serde_json::from_str(r.get("notices")).map_err(|_|bad("取消通知回执读取失败"))?;
        Ok(json!({"id":r.get::<i64,_>("seq").to_string(),"reason":r.get::<&str,_>("reason"),"state":r.get::<&str,_>("state"),
            "openedMs":r.get::<i64,_>("opened_ms"),"dueMs":r.get::<Option<i64>,_>("due_ms"),"endedMs":r.get::<Option<i64>,_>("ended_ms"),
            "notices":notices,"bucket":r.get::<Option<&str>,_>("bucket"),"actor":actor,"chat":r.get::<Option<i64>,_>("chat_seq").map(|s|s.to_string())}))
    }).collect::<Result<Vec<_>>>()?;
    Ok((items, next))
}

pub async fn audit(c: &mut SqliteConnection, mut emit: impl FnMut(Value)) -> Result<(i64, i64)> {
    use futures_util::TryStreamExt;
    let installed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='c2c_cancellations')").fetch_one(&mut *c).await?;
    if !installed {
        return Ok((0, 0));
    }
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM c2c_cancellations")
        .fetch_one(&mut *c)
        .await?;
    let mut errors = 0;
    let mut rows=sqlx::query("WITH expected(request,recipient,event) AS (
        SELECT seq,seller,'confirm' FROM c2c_cancellations WHERE due_ms IS NOT NULL UNION ALL
        SELECT seq,buyer,state FROM c2c_cancellations WHERE state IN ('accepted','automatic') UNION ALL
        SELECT seq,seller,state FROM c2c_cancellations WHERE state IN ('withdrawn','automatic'))
        SELECT r.order_id,r.buyer,'cancellation' check_name FROM c2c_cancellations r
        JOIN p2p_orders o ON o.id=r.order_id JOIN ads a ON a.id=o.ad
        WHERE r.buyer<>o.buyer OR r.seller<>o.seller OR r.taker_buyer<>(o.buyer<>a.owner)
        OR (r.state IN ('direct','accepted','automatic','unanswered') AND o.state<>'cancelled') OR (r.state='expired' AND o.state<>'expired')
        OR (r.state='waiting' AND (o.state<>'pending' OR r.actor IS NOT r.buyer))
        OR (r.state IN ('direct','withdrawn','paid','unanswered') AND r.actor IS NOT r.buyer)
        OR (r.state='accepted' AND r.actor IS NOT r.seller) OR (r.state IN ('automatic','expired','review') AND r.actor IS NOT NULL)
        OR (r.state='automatic' AND r.ended_ms IS NOT r.due_ms) OR (r.ended_ms<r.opened_ms)
        OR ((r.state IN ('waiting','accepted','automatic','withdrawn','paid','review')) IS NOT (r.due_ms IS NOT NULL))
        OR (r.due_ms IS NOT NULL AND (r.due_ms<>r.opened_ms+600000 OR substr(r.reason,1,7)<>'seller_'))
        OR (r.state='direct' AND substr(r.reason,1,6)<>'buyer_') OR (r.state='expired' AND r.reason<>'unpaid_expiry')
        OR (r.state='unanswered' AND (r.reason<>'seller_silent' OR NOT EXISTS(SELECT 1 FROM c2c_messages m WHERE m.seq=r.chat_seq
            AND m.order_id=o.id AND m.sender=o.buyer AND m.at_ms<=r.opened_ms-900000)))
        UNION ALL SELECT o.id,o.buyer,'payment_deadline' FROM p2p_orders o JOIN ads a ON a.id=o.ad LEFT JOIN c2c_pending_deadlines d ON d.order_id=o.id
        LEFT JOIN c2c_cancellations r ON r.order_id=o.id AND r.state='waiting' WHERE o.state='pending' AND (d.due_ms IS NOT COALESCE(r.due_ms,o.deadline*1000) OR d.taker IS NOT CASE WHEN a.owner<>o.buyer THEN o.buyer END OR d.bucket IS NOT CASE WHEN r.seq IS NULL THEN 'buyer' ELSE 'seller' END)
        UNION ALL SELECT d.order_id,o.buyer,'stale_payment_deadline' FROM c2c_pending_deadlines d LEFT JOIN p2p_orders o ON o.id=d.order_id WHERE o.state IS NOT 'pending'
        UNION ALL SELECT r.order_id,r.buyer,'missing_cancel_notice' FROM expected e JOIN c2c_cancellations r ON r.seq=e.request
        LEFT JOIN c2c_cancel_notices n ON (n.request,n.recipient,n.event)=(e.request,e.recipient,e.event) WHERE n.seq IS NULL
        UNION ALL SELECT r.order_id,r.buyer,'invalid_cancel_notice' FROM c2c_cancel_notices n JOIN c2c_cancellations r ON r.seq=n.request
        LEFT JOIN expected e ON (n.request,n.recipient,n.event)=(e.request,e.recipient,e.event)
        WHERE e.request IS NULL OR ((n.state='sent')<>(n.delivered_ms IS NOT NULL)) OR ((n.state='sent')<>(n.transport IS NOT NULL))
        OR (n.event='confirm' AND n.state IN ('queued','sending') AND r.state<>'waiting')").fetch(c);
    while let Some(r) = rows.try_next().await? {
        errors += 1;
        emit(
            json!({"order":r.get::<&str,_>("order_id"),"user":r.get::<Option<&str>,_>("buyer"),"checks":[r.get::<&str,_>("check_name")]}),
        );
    }
    Ok((count, errors))
}
