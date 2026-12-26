use crate::{c2c_receipts, c2c_reviews, core::*, merchant};
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

const REPLY_MS: i64 = 10 * 60_000;
const REAPPEAL_MS: i64 = 5 * 60_000;

pub async fn audit(c: &mut SqliteConnection, mut emit: impl FnMut(Value)) -> Result<(i64, i64)> {
    let installed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('c2c_reviews') WHERE name='appeal_stage')",
    )
    .fetch_one(&mut *c)
    .await?;
    if !installed {
        return Ok((0, 0));
    }
    let count:i64=sqlx::query_scalar("SELECT COUNT(*) FROM c2c_reviews WHERE phase='escrow' AND (reply_due_ms IS NOT NULL OR withdrawn_ms IS NOT NULL)").fetch_one(&mut *c).await?;
    let mut rows=sqlx::query("SELECT r.order_id,CAST(r.seq AS TEXT) AS ref FROM c2c_reviews r JOIN p2p_orders o ON o.id=r.order_id
        WHERE r.phase='escrow' AND (
           (r.state='open' AND o.state<>'disputed')
           OR (r.reply_due_ms IS NOT NULL AND (
               r.opened_by IS NOT CASE r.respondent WHEN o.buyer THEN o.seller WHEN o.seller THEN o.buyer END
               OR r.respondent IS NULL OR r.opened_by IS NULL
               OR (r.appeal_reply IS NULL)<>(r.replied_ms IS NULL)
               OR (r.appeal_stage='agreement' AND r.appeal_reply IS NOT 'agreed')
               OR (r.handoff IS NULL)<>(r.handoff_ms IS NULL)
               OR (r.handoff='timeout' AND r.handoff_ms IS NOT r.reply_due_ms)
               OR (SELECT count(*) FROM c2c_order_events e WHERE e.appeal_review=r.seq AND e.order_id=r.order_id AND e.action='dispute' AND e.previous=r.origin_state AND e.state='disputed' AND e.actor=r.opened_by)<>1))
           OR (r.withdrawn_ms IS NOT NULL)<>(r.result IS 'appeal_withdrawn')
           OR (r.withdrawn_ms IS NOT NULL AND (r.state<>'closed' OR r.restricted_at IS NOT NULL OR r.appeal_reply='failed'
               OR (SELECT count(*) FROM c2c_order_events e WHERE e.appeal_review=r.seq AND e.order_id=r.order_id AND e.action='appeal_withdrawn' AND e.previous='disputed' AND e.state=r.origin_state AND e.actor=r.opened_by AND e.settled_to IS NULL)<>1)))
        UNION ALL SELECT o.id,NULL FROM p2p_orders o WHERE o.state='disputed' AND NOT EXISTS(
            SELECT 1 FROM c2c_reviews r WHERE r.order_id=o.id AND r.phase='escrow' AND r.state='open')").fetch(&mut *c);
    let mut differences = 0;
    while let Some(r) = rows.try_next().await? {
        differences += 1;
        emit(
            json!({"order":r.get::<&str,_>("order_id"),"reference":r.get::<Option<&str>,_>("ref"),"checks":["appeal_escrow"]}),
        );
    }
    Ok((count, differences))
}

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    // All additions run in the outer schema transaction. Existing cases stay with staff.
    let present: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('c2c_reviews') WHERE name='appeal_stage')",
    )
    .fetch_one(&mut *c)
    .await?;
    if !present {
        sqlx::raw_sql("ALTER TABLE c2c_reviews ADD COLUMN appeal_stage TEXT NOT NULL DEFAULT 'staff' CHECK(appeal_stage IN ('reply','agreement','staff'));
            ALTER TABLE c2c_reviews ADD COLUMN respondent TEXT REFERENCES users(id);
            ALTER TABLE c2c_reviews ADD COLUMN reply_due_ms INTEGER;
            ALTER TABLE c2c_reviews ADD COLUMN appeal_reply TEXT CHECK(appeal_reply IN ('agreed','failed'));
            ALTER TABLE c2c_reviews ADD COLUMN replied_ms INTEGER;
            ALTER TABLE c2c_reviews ADD COLUMN handoff TEXT CHECK(handoff IN ('timeout','failed','party','agent','restriction'));
            ALTER TABLE c2c_reviews ADD COLUMN handoff_ms INTEGER;
            ALTER TABLE c2c_reviews ADD COLUMN withdrawn_ms INTEGER;").execute(&mut *c).await?;
    }
    let linked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pragma_table_info('c2c_order_events') WHERE name='appeal_review')")
        .fetch_one(&mut *c).await?;
    if !linked {
        sqlx::query("ALTER TABLE c2c_order_events ADD COLUMN appeal_review INTEGER REFERENCES c2c_reviews(seq)").execute(&mut *c).await?;
    }
    sqlx::raw_sql(include_str!("../c2c_appeals.sql"))
        .execute(c)
        .await?;
    Ok(())
}

pub fn issue(body: &Value, buyer: bool, state: &str) -> Result<&'static str> {
    match body.get("issue") {
        None => Ok("order_dispute"),
        Some(v) => match v.as_str() {
            Some("release_delay") if buyer && state == "paid" => Ok("release_delay"),
            Some("payment_missing") if !buyer && state == "paid" => Ok("payment_missing"),
            Some("payment_details") if state == "pending" => Ok("payment_details"),
            Some("amount_difference") if state == "paid" => Ok("amount_difference"),
            Some("order_dispute") => Ok("order_dispute"),
            _ => Err(bad("请按当前订单状态和交易方向选择申诉事由")),
        },
    }
}

pub async fn open(
    c: &mut SqliteConnection,
    u: &User,
    order: &str,
    state: &str,
    peer: &str,
    issue: &str,
    reason: &str,
) -> Result<(i64, String)> {
    let time = now_ms();
    let last:Option<i64>=sqlx::query_scalar("SELECT withdrawn_ms FROM c2c_reviews WHERE order_id=? AND opened_by=? AND withdrawn_ms IS NOT NULL ORDER BY withdrawn_ms DESC LIMIT 1")
        .bind(order).bind(&u.id).fetch_optional(&mut *c).await?;
    ensure(
        last.is_none_or(|t| time >= t + REAPPEAL_MS),
        "本人撤回申诉后须等满 5 分钟再发起",
    )?;
    let seq=sqlx::query("INSERT INTO c2c_reviews(order_id,phase,origin_state,issue,opened_by,created,respondent,appeal_stage,reply_due_ms)
        VALUES(?,'escrow',?,?,?,?,?,'reply',?)")
        .bind(order).bind(state).bind(issue).bind(&u.id).bind(time/1000).bind(peer).bind(time+REPLY_MS).execute(&mut *c).await?.last_insert_rowid();
    let ticket = c2c_reviews::room(c, seq, order, &u.id, &u.id, Some(reason)).await?;
    Ok((seq, ticket))
}

pub async fn expire(app: &App) -> Result<bool> {
    const BATCH: i64 = 128;
    let due:Option<i64>=sqlx::query_scalar("SELECT reply_due_ms FROM c2c_reviews INDEXED BY c2c_appeal_deadline WHERE phase='escrow' AND state='open' AND appeal_stage='reply' ORDER BY reply_due_ms LIMIT 1")
        .fetch_optional(&app.db).await?;
    if due.is_none_or(|t| t > now_ms()) {
        return Ok(false);
    }
    let n=sqlx::query("UPDATE c2c_reviews SET appeal_stage='staff',handoff='timeout',handoff_ms=reply_due_ms WHERE seq IN
       (SELECT seq FROM c2c_reviews INDEXED BY c2c_appeal_deadline WHERE phase='escrow' AND state='open' AND appeal_stage='reply' AND reply_due_ms<=? ORDER BY reply_due_ms,seq LIMIT ?)")
        .bind(now_ms()).bind(BATCH).execute(&app.writer).await?.rows_affected();
    Ok(n == BATCH as u64)
}

pub fn describe(r: &SqliteRow, time: i64) -> Value {
    if r.get::<&str, _>("phase") != "escrow" {
        return Value::Null;
    }
    let stage = r.get::<&str, _>("appeal_stage");
    let due = r.get::<Option<i64>, _>("reply_due_ms");
    let closed = r.get::<&str, _>("state") == "closed";
    let elapsed = !closed && stage == "reply" && due.is_some_and(|t| t <= time);
    let withdrawn = r.get::<Option<i64>, _>("withdrawn_ms");
    json!({"stage":if closed{"closed"}else if elapsed{"staff"}else{stage},
        "replyDueMs":due,"response":r.get::<Option<&str>,_>("appeal_reply"),"repliedMs":r.get::<Option<i64>,_>("replied_ms"),
        "handoff":if elapsed{Some("timeout")}else{r.get::<Option<&str>,_>("handoff")},
        "handoffMs":if elapsed{due}else{r.get::<Option<i64>,_>("handoff_ms")},
        "withdrawnMs":withdrawn,"reopenAtMs":withdrawn.map(|t|t+REAPPEAL_MS)})
}

pub async fn attention(c: &mut SqliteConnection, uid: &str) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_reviews INDEXED BY c2c_appeal_respondent WHERE phase='escrow' AND state='open' AND appeal_stage='reply' AND respondent=?1 AND reply_due_ms>?2)
        OR EXISTS(SELECT 1 FROM c2c_reviews INDEXED BY c2c_appeal_confirmation WHERE phase='escrow' AND state='open' AND appeal_stage='agreement' AND opened_by=?1)
        OR EXISTS(SELECT 1 FROM c2c_fiat_refunds WHERE buyer=?1 AND state='reported')
        OR EXISTS(SELECT 1 FROM c2c_fiat_refunds WHERE seller=?1 AND state='contested')
        OR EXISTS(SELECT 1 FROM c2c_overpayment_attention WHERE seller=?1)
        OR EXISTS(SELECT 1 FROM c2c_excess_bond_attention WHERE buyer=?1)")
        .bind(uid).bind(now_ms()).fetch_one(c).await?)
}

// An older client only has an order ID. It can settle the original case, but a
// later appeal requires its own case number so a delayed decision cannot affect it.
pub async fn check_case(c: &mut SqliteConnection, order: &str, seq: i64, v: &Value) -> Result<()> {
    if let Some(seen) = v.get("review") {
        return ensure(
            seen.as_str().and_then(|s| s.parse::<i64>().ok()) == Some(seq),
            "复核案件已更新，请核对当前案件",
        );
    }
    let prior: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM c2c_reviews WHERE order_id=? AND phase='escrow' AND seq<?)",
    )
    .bind(order)
    .bind(seq)
    .fetch_one(c)
    .await?;
    ensure(!prior, "此订单已重新申诉，请确认当前复核编号")
}

pub fn withdrawal<'a>(r: &'a SqliteRow, u: &User, time: i64) -> Result<&'a str> {
    u.active()?;
    ensure(
        r.get::<&str, _>("phase") == "escrow"
            && r.get::<&str, _>("state") == "open"
            && r.get::<&str, _>("order_state") == "disputed",
        "本轮托管申诉已结束",
    )?;
    ensure(
        r.get::<Option<&str>, _>("opened_by") == Some(u.id.as_str())
            && (r.get::<&str, _>("buyer") == u.id || r.get::<&str, _>("seller") == u.id),
        "仅本轮申诉发起人可以撤回",
    )?;
    ensure(
        r.get::<Option<i64>, _>("restricted_at").is_none(),
        "账户安全复核须由工作人员处理",
    )?;
    ensure(
        r.get::<Option<&str>, _>("appeal_reply") != Some("failed")
            && r.get::<Option<&str>, _>("claim_state") != Some("pending"),
        "交易对方有异议或已有待复核方案，请由客服继续处理",
    )?;
    let origin = r.get::<&str, _>("origin_state");
    ensure(
        matches!(origin, "paid" | "pending"),
        "原付款状态有待客服核验",
    )?;
    ensure(
        origin != "pending" || r.get::<i64, _>("deadline") > time / 1000,
        "原付款期限已过，请由客服继续核对托管款",
    )?;
    Ok(origin)
}

pub async fn act(c: &mut SqliteConnection, u: &User, v: &Value, kind: &str) -> Result<Value> {
    let seq = c2c_reviews::sequence(v)?;
    let order = text(v, "id", 64)?;
    let r = c2c_reviews::accessible(c, u, seq).await?;
    let buyer = r.get::<&str, _>("buyer");
    let seller = r.get::<&str, _>("seller");
    ensure(
        (u.id == buyer || u.id == seller) && r.get::<&str, _>("order_id") == order,
        "请选择本人的订单申诉",
    )?;
    u.active()?;
    ensure(
        r.get::<&str, _>("phase") == "escrow"
            && r.get::<&str, _>("state") == "open"
            && r.get::<&str, _>("order_state") == "disputed",
        "本轮托管申诉已结束",
    )?;
    ensure(
        r.get::<Option<i64>, _>("restricted_at").is_none(),
        "账户安全复核须由工作人员处理",
    )?;
    let time = now_ms();
    let stage = r.get::<&str, _>("appeal_stage");
    let next = match kind {
        "c2c_appeal_reply" => {
            ensure(
                r.get::<Option<&str>, _>("respondent") == Some(&u.id),
                "仅本轮申诉的交易对方可以回复",
            )?;
            ensure(
                stage == "reply"
                    && r.get::<Option<i64>, _>("reply_due_ms")
                        .is_some_and(|t| time < t),
                "回复窗口已结束，请查看客服进度",
            )?;
            let reply = choice(v, "response", &["agreed", "failed"])?;
            let next = if reply == "agreed" {
                "agreement"
            } else {
                "staff"
            };
            sqlx::query("UPDATE c2c_reviews SET appeal_stage=?,appeal_reply=?,replied_ms=?,handoff=?,handoff_ms=? WHERE seq=?")
                .bind(next).bind(reply).bind(time).bind((reply=="failed").then_some("failed")).bind((reply=="failed").then_some(time)).bind(seq).execute(&mut *c).await?;
            let message = if reply == "agreed" {
                "交易对方回复已达成一致，等待发起人核对。"
            } else {
                "双方尚未达成一致，订单已转客服核验。"
            };
            c2c_reviews::announce(c, seq, &u.id, message).await?;
            next
        }
        "c2c_appeal_escalate" => {
            ensure(stage == "agreement" || stage == "reply", "案件已由客服核验")?;
            let expired = stage == "reply"
                && r.get::<Option<i64>, _>("reply_due_ms")
                    .is_some_and(|t| time >= t);
            sqlx::query(
                "UPDATE c2c_reviews SET appeal_stage='staff',handoff=?,handoff_ms=? WHERE seq=?",
            )
            .bind(if expired { "timeout" } else { "party" })
            .bind(if expired { r.get("reply_due_ms") } else { time })
            .bind(seq)
            .execute(&mut *c)
            .await?;
            c2c_reviews::announce(c, seq, &u.id, "订单已转客服核验，USDT 继续托管。").await?;
            "staff"
        }
        "c2c_appeal_withdraw" => {
            let origin = withdrawal(&r, u, time)?;
            crate::c2c_shortfalls::authorize_close(
                c,
                seq,
                &u.id,
                "appeal_withdrawn",
                &v["shortfallCheck"],
            )
            .await?;
            ensure(
                v["restore"].as_str() == Some(origin),
                "请核对撤回后恢复的订单状态",
            )?;
            ensure(
                !merchant::has_pending(c, order).await?,
                "已有待复核的结算方案",
            )?;
            // Also revoke authorizations from a legacy appeal opened before this schema existed.
            sqlx::query("UPDATE c2c_release_challenges SET status='superseded' WHERE seller=? AND order_id=? AND status IN ('ready','sending')")
                .bind(seller).bind(order).execute(&mut *c).await?;
            sqlx::query("UPDATE c2c_reviews SET withdrawn_ms=? WHERE seq=?")
                .bind(time)
                .bind(seq)
                .execute(&mut *c)
                .await?;
            let note = if origin == "paid" {
                "发起人撤回申诉，USDT 继续托管，等待卖方核实收款并重新验证放币。"
            } else {
                "发起人撤回申诉，USDT 继续托管，沿用原付款期限。"
            };
            c2c_reviews::finish(c, seq, &u.id, "appeal_withdrawn", note).await?;
            sqlx::query("UPDATE p2p_orders SET state=? WHERE id=? AND state='disputed'")
                .bind(origin)
                .bind(order)
                .execute(&mut *c)
                .await?;
            c2c_receipts::note(c, order, &u.id, "appeal_withdrawn", None).await?;
            "closed"
        }
        _ => return Err(bad("申诉操作无效")),
    };
    Ok(json!({"id":order,"review":seq.to_string(),"owner":u.id,"stage":next,"atMs":time}))
}
