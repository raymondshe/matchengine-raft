use crate::{auth, core::*, merchant, support};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

pub async fn migrate(c: &mut SqliteConnection) -> Result<()> {
    sqlx::raw_sql(include_str!("../c2c_reviews.sql"))
        .execute(&mut *c)
        .await?;
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('c2c_evidence') WHERE name='original_hash')",
    )
    .fetch_one(&mut *c)
    .await?
    {
        sqlx::query("ALTER TABLE c2c_evidence ADD COLUMN original_hash TEXT")
            .execute(&mut *c)
            .await?;
    }
    sqlx::query("CREATE INDEX IF NOT EXISTS c2c_evidence_source ON c2c_evidence(review_seq,sender,original_hash)").execute(&mut *c).await?;
    // The old constraint allowed only positive bond claims paired with an escrow decision.
    let old:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='merchant_claims') AND NOT EXISTS(SELECT 1 FROM pragma_table_info('merchant_claims') WHERE name='review_seq')").fetch_one(&mut *c).await?;
    if old {
        sqlx::raw_sql("DROP VIEW IF EXISTS c2c_available_merchants; DROP VIEW IF EXISTS bonded_merchants; DROP INDEX IF EXISTS merchant_claim_active; DROP INDEX IF EXISTS merchant_claim_order; DROP INDEX IF EXISTS merchant_claim_budget; ALTER TABLE merchant_claims RENAME TO old_c2c_claims_v1;").execute(&mut *c).await?;
    }
    sqlx::raw_sql(include_str!("../merchant_claims.sql"))
        .execute(&mut *c)
        .await?;
    if old {
        sqlx::query("INSERT INTO merchant_claims(id,order_id,merchant,beneficiary,amount,disposition,proposed_by,reason,created,state,reviewed_by,review_reason,reviewed)
          SELECT id,order_id,merchant,beneficiary,amount,disposition,proposed_by,reason,created,state,reviewed_by,review_reason,reviewed FROM old_c2c_claims_v1").execute(&mut *c).await?;
        sqlx::query("DROP TABLE old_c2c_claims_v1")
            .execute(&mut *c)
            .await?;
    }
    if sqlx::query("INSERT OR IGNORE INTO c2c_review_migration VALUES(1)")
        .execute(&mut *c)
        .await?
        .rows_affected()
        == 0
    {
        return Ok(());
    }
    sqlx::raw_sql("INSERT INTO c2c_reviews(order_id,phase,origin_state,issue,opened_by,created,state,result)
      SELECT o.id,'escrow','unknown','legacy',
        (SELECT uid FROM tickets WHERE linked=o.id ORDER BY created,rowid LIMIT 1),
        COALESCE((SELECT MIN(created) FROM tickets WHERE linked=o.id),unixepoch()),
        CASE WHEN o.state='disputed' THEN 'open' ELSE 'closed' END,
        CASE o.state WHEN 'filled' THEN 'resolve_release' WHEN 'refunded' THEN 'resolve_refund' END
      FROM p2p_orders o WHERE o.state='disputed' OR EXISTS(SELECT 1 FROM tickets t WHERE t.linked=o.id);
      INSERT INTO c2c_review_rooms(ticket,review_seq,party)
        SELECT id,review_seq,uid FROM (SELECT t.id,r.seq review_seq,t.uid,
          row_number() OVER(PARTITION BY r.seq,t.uid ORDER BY (t.state='open') DESC,t.updated DESC,t.rowid DESC) AS n
          FROM c2c_reviews r JOIN tickets t ON t.linked=r.order_id JOIN p2p_orders o ON o.id=r.order_id WHERE t.uid IN (o.buyer,o.seller)) WHERE n=1;
      UPDATE merchant_claims SET review_seq=(SELECT seq FROM c2c_reviews WHERE order_id=merchant_claims.order_id AND phase='escrow');").execute(&mut *c).await?;
    let restricted: Vec<String> = sqlx::query_scalar(
        "SELECT u.id FROM users u JOIN (SELECT buyer uid FROM p2p_orders WHERE state IN ('pending','paid','disputed') UNION SELECT seller uid FROM p2p_orders WHERE state IN ('pending','paid','disputed')) x ON u.id=x.uid WHERE u.frozen<>0 OR u.banned<>0",
    )
    .fetch_all(&mut *c)
    .await?;
    for uid in restricted {
        restrict(c, &uid, None).await?;
    }
    Ok(())
}

// All affected funds enter review in the same transaction as the account restriction.
// Staff conversations are created on demand, so a large merchant does not flood the chat queue.
pub async fn restrict(c: &mut SqliteConnection, target: &str, actor: Option<&str>) -> Result<()> {
    let t = now();
    sqlx::query("INSERT INTO c2c_reviews(order_id,phase,origin_state,issue,opened_by,created,restricted_uid,restricted_at)
      SELECT id,'escrow',state,'account_review',?2,?3,?1,?3 FROM p2p_orders
      WHERE (buyer=?1 OR seller=?1) AND state IN ('pending','paid','disputed') ON CONFLICT DO NOTHING")
      .bind(target).bind(actor).bind(t).execute(&mut *c).await?;
    sqlx::query("UPDATE c2c_reviews SET restricted_uid=?1,restricted_at=?2 WHERE state='open' AND phase='escrow' AND restricted_at IS NULL AND order_id IN
      (SELECT id FROM p2p_orders WHERE (buyer=?1 OR seller=?1) AND state='disputed')")
      .bind(target).bind(t).execute(&mut *c).await?;
    sqlx::query("UPDATE p2p_orders SET state='disputed' WHERE (buyer=?1 OR seller=?1) AND state IN ('pending','paid')").bind(target).execute(c).await?;
    Ok(())
}
pub fn sequence(v: &Value) -> Result<i64> {
    text(v, "review", 20)?
        .parse::<i64>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| bad("复核编号无效"))
}
const CASE:&str="SELECT r.*,o.buyer,o.seller,o.state AS order_state,o.created AS order_created, CASE WHEN r.phase='escrow' AND r.origin_state<>'paid' THEN EXISTS(SELECT 1 FROM c2c_order_events e WHERE e.order_id=o.id AND (e.state='paid' OR e.previous='paid')) ELSE 0 END AS previous_payment,o.deadline,o.quantity,o.fiat,o.method,m.nick AS merchant_name,b.nick AS buyer_name,s.nick AS seller_name,
  (SELECT state FROM c2c_fiat_refunds f WHERE f.order_id=o.id AND f.review=r.seq AND f.state IN ('reported','contested','confirmed')) AS refund_progress, i.channel,receipt.reference AS payment_reference,receipt.refund_ref,
  EXISTS(SELECT 1 FROM c2c_overpayments x JOIN c2c_incoming t USING(order_id,revision) WHERE x.order_id=o.id AND t.voided_ms IS NULL) AS registered_excess,
  mc.id claim_id,mc.amount claim_amount,mc.state claim_state,mc.proposed_by,mc.disposition
  FROM c2c_reviews r JOIN p2p_orders o ON o.id=r.order_id JOIN ads a ON a.id=o.ad JOIN users m ON m.id=a.owner
  JOIN users b ON b.id=o.buyer JOIN users s ON s.id=o.seller
  LEFT JOIN sandbox_intents i ON i.order_id=o.id LEFT JOIN sandbox_receipts receipt ON receipt.order_id=o.id
  LEFT JOIN merchant_claims mc ON mc.id=(SELECT id FROM merchant_claims WHERE review_seq=r.seq ORDER BY created DESC,rowid DESC LIMIT 1)";
pub async fn accessible(c: &mut SqliteConnection, u: &User, seq: i64) -> Result<SqliteRow> {
    let sql = format!("{CASE} WHERE r.seq=?1 AND (?2 OR o.buyer=?3 OR o.seller=?3)");
    Ok(sqlx::query(&sql)
        .bind(seq)
        .bind(u.staff())
        .bind(&u.id)
        .fetch_one(c)
        .await?)
}
pub async fn assigned(c: &mut SqliteConnection, seq: i64, uid: &str) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_review_rooms x JOIN tickets t ON t.id=x.ticket WHERE x.review_seq=? AND t.state='open' AND t.agent=?)")
        .bind(seq).bind(uid).fetch_one(c).await?)
}
pub async fn can_inspect(c: &mut SqliteConnection, u: &User, seq: i64) -> Result<bool> {
    if u.role == "admin" {
        return Ok(true);
    }
    if !u.staff() {
        return Ok(false);
    }
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_review_rooms x JOIN tickets t ON t.id=x.ticket JOIN c2c_reviews r ON r.seq=x.review_seq WHERE x.review_seq=? AND t.agent=? AND (t.state='open' OR r.state='closed'))")
        .bind(seq).bind(&u.id).fetch_one(c).await?)
}
fn describe(r: &SqliteRow, time: i64) -> Value {
    json!({"seq":r.get::<i64,_>("seq").to_string(),"order":r.get::<&str,_>("order_id"),"phase":r.get::<&str,_>("phase"),
      "openedBy":r.get::<Option<&str>,_>("opened_by"),"originState":r.get::<&str,_>("origin_state"),"issue":r.get::<&str,_>("issue"),"state":r.get::<&str,_>("state"),
      "restricted":r.get::<Option<i64>,_>("restricted_at").is_some(),"created":r.get::<i64,_>("created"),"finished":r.get::<Option<i64>,_>("finished"),
      "result":r.get::<Option<&str>,_>("result"),"conclusion":r.get::<Option<&str>,_>("conclusion"),"orderState":r.get::<&str,_>("order_state"),
      "refundProgress":r.get::<Option<&str>,_>("refund_progress"),"appeal":crate::c2c_appeals::describe(r,time),"orderDeadline":r.get::<i64,_>("deadline"),
      "quantity":fmt(r.get("quantity")),"fiat":fmt(r.get("fiat")),"method":crate::c2c_market::order_method(r.get("method")),"merchant":r.get::<&str,_>("merchant_name"),
      "buyer":r.get::<&str,_>("buyer_name"),"seller":r.get::<&str,_>("seller_name"),"paymentReference":r.get::<Option<&str>,_>("payment_reference"),
      "refundReference":r.get::<Option<&str>,_>("refund_ref"),"agreement":r.get::<Option<&str>,_>("agreement_id").map(|id|json!({"id":id,"by":r.get::<&str,_>("agreement_by"),"terms":r.get::<&str,_>("agreement_text")})),
      "claim":r.get::<Option<&str>,_>("claim_id").map(|id|json!({"id":id,"amount":fmt(r.get("claim_amount")),"state":r.get::<&str,_>("claim_state"),
        "proposer":r.get::<&str,_>("proposed_by"),"disposition":r.get::<&str,_>("disposition")}))})
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct List {
    order: Option<String>,
    phase: Option<String>,
    state: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
    lane: Option<String>,
    mine: Option<String>,
}
pub async fn list(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<List>,
) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let size = q.limit.unwrap_or(25);
    let time = now_ms();
    let before = q.before.unwrap_or(i64::MAX);
    ensure((1..=100).contains(&size) && before > 0, "复核分页位置无效")?;
    let personal = q.mine.is_some();
    if personal || q.lane.is_some() {
        ensure(
            q.order.is_none()
                && q.phase
                    .as_deref()
                    .is_none_or(|s| s == "escrow" || (personal && s == "after_sale"))
                && q.state.as_deref().is_none_or(|s| s == "open"),
            "请选择进行中的托管申诉",
        )?;
        let next_ids = if let Some(mine) = q.mine {
            ensure(mine == "attention" && q.lane.is_none(), "待办筛选无效")?;
            "SELECT seq FROM c2c_reviews INDEXED BY c2c_appeal_respondent WHERE phase='escrow' AND state='open' AND appeal_stage='reply' AND respondent=?1 AND reply_due_ms>?4 AND seq<?2 AND (?5 IS NULL OR ?5='escrow')
             UNION ALL SELECT seq FROM c2c_reviews INDEXED BY c2c_appeal_confirmation WHERE phase='escrow' AND state='open' AND appeal_stage='agreement' AND opened_by=?1 AND seq<?2 AND (?5 IS NULL OR ?5='escrow')
             UNION SELECT f.review AS seq FROM c2c_fiat_refunds f JOIN c2c_reviews c ON c.seq=f.review WHERE f.buyer=?1 AND f.state='reported' AND f.review<?2 AND (?5 IS NULL OR c.phase=?5)
             UNION SELECT f.review AS seq FROM c2c_fiat_refunds f JOIN c2c_reviews c ON c.seq=f.review WHERE f.seller=?1 AND f.state='contested' AND f.review<?2 AND (?5 IS NULL OR c.phase=?5)
             UNION SELECT review AS seq FROM c2c_overpayment_attention WHERE seller=?1 AND review<?2 AND (?5 IS NULL OR ?5='after_sale')
             UNION SELECT review AS seq FROM c2c_excess_bond_attention WHERE buyer=?1 AND review<?2 AND (?5 IS NULL OR ?5='after_sale')"
        } else {
            if !u.staff() {
                return Err(denied("需要客服工作台权限"));
            }
            match q.lane.as_deref() {
                Some("reply") => "SELECT seq FROM c2c_reviews INDEXED BY c2c_appeal_lane WHERE phase='escrow' AND state='open' AND appeal_stage='reply' AND reply_due_ms>?4 AND seq<?2",
                Some("agreement") => "SELECT seq FROM c2c_reviews INDEXED BY c2c_appeal_lane WHERE phase='escrow' AND state='open' AND appeal_stage='agreement' AND seq<?2",
                Some("staff") => "SELECT seq FROM c2c_reviews INDEXED BY c2c_appeal_lane WHERE phase='escrow' AND state='open' AND appeal_stage='staff' AND seq<?2
                    UNION ALL SELECT seq FROM c2c_reviews INDEXED BY c2c_appeal_deadline WHERE phase='escrow' AND state='open' AND appeal_stage='reply' AND reply_due_ms<=?4 AND seq<?2",
                _=>return Err(bad("协商进度无效")),
            }
        };
        let sql = format!(
            "WITH queue AS ({next_ids} ORDER BY seq DESC LIMIT ?3) {CASE} WHERE r.seq IN (SELECT seq FROM queue) ORDER BY r.seq DESC"
        );
        let mut query = sqlx::query(&sql)
            .bind(&u.id)
            .bind(before)
            .bind((size + 1) as i64);
        if q.lane.as_deref() != Some("agreement") {
            query = query.bind(time)
        }
        if personal {
            query = query.bind(q.phase.as_deref())
        }
        let rows = query.fetch_all(&mut *tx).await?;
        let next = (rows.len() > size).then(|| rows[size - 1].get::<i64, _>("seq").to_string());
        let items: Vec<_> = rows
            .iter()
            .take(size)
            .map(|r| {
                let mut item = describe(r, time);
                item["party"] = json!(if u.id == r.get::<&str, _>("buyer") {
                    "buyer"
                } else if u.id == r.get::<&str, _>("seller") {
                    "seller"
                } else {
                    "staff"
                });
                item
            })
            .collect();
        tx.commit().await?;
        return Ok(Json(json!({"owner":u.id,"items":items,"next":next})));
    }
    let (clause, key, state) = if let Some(order) = q.order {
        ensure(order.len() == 36, "订单编号无效")?;
        let _: i64 = sqlx::query_scalar(
            "SELECT rowid FROM p2p_orders WHERE id=? AND (buyer=? OR seller=? OR ?)",
        )
        .bind(&order)
        .bind(&u.id)
        .bind(&u.id)
        .bind(u.staff())
        .fetch_one(&mut *tx)
        .await?;
        ("r.order_id=?1", order, None)
    } else {
        if !u.staff() {
            return Err(denied("需要客服工作台权限"));
        }
        let phase = q.phase.unwrap_or("escrow".into());
        let state = q.state.unwrap_or("open".into());
        ensure(
            matches!(phase.as_str(), "escrow" | "after_sale")
                && matches!(state.as_str(), "open" | "closed"),
            "复核筛选无效",
        )?;
        ("r.phase=?1 AND r.state=?4", phase, Some(state))
    };
    let sql = format!("{CASE} WHERE {clause} AND r.seq<?2 ORDER BY r.seq DESC LIMIT ?3");
    let mut query = sqlx::query(&sql)
        .bind(key)
        .bind(before)
        .bind((size + 1) as i64);
    if let Some(s) = state {
        query = query.bind(s)
    }
    let rows = query.fetch_all(&mut *tx).await?;
    let next = (rows.len() > size).then(|| rows[size - 1].get::<i64, _>("seq").to_string());
    Ok(Json(
        json!({"items":rows.iter().take(size).map(|r|describe(r,time)).collect::<Vec<_>>(),"next":next}),
    ))
}
pub async fn detail(
    State(a): State<App>,
    h: HeaderMap,
    Path(seq): Path<i64>,
) -> Result<Json<Value>> {
    let mut c = a.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    let r = accessible(&mut c, &u, seq).await?;
    let handler = assigned(&mut c, seq, &u.id).await?;
    let ticket: Option<String> =
        sqlx::query_scalar("SELECT ticket FROM c2c_review_rooms WHERE review_seq=? AND party=?")
            .bind(seq)
            .bind(&u.id)
            .fetch_optional(&mut *c)
            .await?;
    let view_all = handler || can_inspect(&mut c, &u, seq).await?;
    let evidence=crate::core::list(&mut c,"SELECT CAST(e.seq AS TEXT) id,e.width,e.height,e.created,u.nick sender FROM c2c_evidence e JOIN users u ON u.id=e.sender
      WHERE e.review_seq=CAST(? AS INTEGER) AND (?='all' OR e.sender=?) ORDER BY e.seq",&[&seq.to_string(),if view_all{"all"}else{"own"},&u.id]).await?;
    let time = now_ms();
    let refund = if a.sandbox {
        Value::Null
    } else {
        crate::c2c_refunds::summary(&mut c, &r, &u, view_all).await?
    };
    let shortfall = if a.sandbox {
        Value::Null
    } else {
        crate::c2c_shortfalls::summary(&mut c, &r, &u, view_all).await?
    };
    let short_open = shortfall["check"]["state"]
        .as_str()
        .is_some_and(|s| matches!(s, "reported" | "accepted" | "sent" | "contested"));
    let can_withdraw = !short_open
        && crate::c2c_appeals::withdrawal(&r, &u, time).is_ok()
        && refund["active"] != true;
    let fast = crate::c2c_fast::reports::by_order(&mut c, r.get("order_id")).await?;
    let fast_offer = if r.get::<&str, _>("state") == "open"
        && r.get::<&str, _>("phase") == "escrow"
        && !view_all
        && r.get::<Option<&str>, _>("opened_by") == Some(&u.id)
    {
        crate::c2c_fast::offer_for(&mut c, &u, r.get("order_id")).await?
    } else {
        None
    };
    let notices = crate::c2c_mail::appeal_receipts(&mut c, seq, &u.id, view_all).await?;
    Ok(Json(
        json!({"shortfall":shortfall,"fastGuarantee":fast,"fastOffer":fast_offer,"fiatRefund":refund,"review":describe(&r,time),"party":if u.id==r.get::<&str,_>("buyer"){"buyer"}else if u.id==r.get::<&str,_>("seller"){"seller"}else{"staff"},"assigned":handler,"canInspect":view_all,"canWithdraw":can_withdraw,"serverTime":time,"ticket":ticket,"evidence":evidence,"notices":notices}),
    ))
}

pub async fn room(
    c: &mut SqliteConnection,
    seq: i64,
    order: &str,
    party: &str,
    actor: &str,
    body: Option<&str>,
) -> Result<String> {
    if let Some(ticket) = sqlx::query_scalar::<_, String>(
        "SELECT ticket FROM c2c_review_rooms WHERE review_seq=? AND party=?",
    )
    .bind(seq)
    .bind(party)
    .fetch_optional(&mut *c)
    .await?
    {
        sqlx::query(
            "UPDATE tickets SET state='open',agent=NULL,updated=? WHERE id=? AND state='closed'",
        )
        .bind(now())
        .bind(&ticket)
        .execute(&mut *c)
        .await?;
        if let Some(s) = body {
            support::insert(c, &ticket, actor, s).await?;
        }
        return Ok(ticket);
    }
    let ticket = id();
    let t = now();
    sqlx::query("INSERT INTO tickets(id,uid,subject,linked,created,updated) VALUES(?,?,'C2C 订单复核',?,?,?)")
        .bind(&ticket).bind(party).bind(order).bind(t).bind(t).execute(&mut *c).await?;
    sqlx::query("INSERT INTO c2c_review_rooms VALUES(?,?,?)")
        .bind(&ticket)
        .bind(seq)
        .bind(party)
        .execute(&mut *c)
        .await?;
    support::insert(
        c,
        &ticket,
        actor,
        body.unwrap_or("请协助核对本单付款与结算。"),
    )
    .await?;
    Ok(ticket)
}
pub async fn after_sale(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    let order = text(v, "id", 64)?;
    let reason = text(v, "reason", 500)?;
    let mut r = sqlx::query("SELECT * FROM p2p_orders WHERE id=? AND (buyer=? OR seller=?)")
        .bind(order)
        .bind(&u.id)
        .bind(&u.id)
        .fetch_one(&mut *c)
        .await?;
    if r.get::<&str, _>("state") == "pending"
        && crate::c2c_cancellations::settle_due(c, &r, now_ms()).await?
    {
        r = sqlx::query("SELECT * FROM p2p_orders WHERE id=?")
            .bind(order)
            .fetch_one(&mut *c)
            .await?;
    }
    let state = r.get::<&str, _>("state");
    ensure(
        matches!(state, "cancelled" | "expired" | "filled" | "refunded"),
        "在途订单请从原单发起托管申诉",
    )?;
    let issue = choice(
        v,
        "issue",
        &[
            "paid_after_cancel",
            "not_received",
            "underpaid",
            "overpaid",
            "chargeback",
            "other",
        ],
    )?;
    let buyer = r.get::<&str, _>("buyer") == u.id;
    let valid = match issue {
        "paid_after_cancel" => buyer && matches!(state, "expired" | "cancelled"),
        "not_received" | "underpaid" | "chargeback" => !buyer && state == "filled",
        "overpaid" => buyer,
        _ => true,
    };
    ensure(valid, "此问题与订单角色或结算状态不符")?;
    let live: Option<i64> =
        sqlx::query_scalar("SELECT seq FROM c2c_reviews WHERE order_id=? AND state='open'")
            .bind(order)
            .fetch_optional(&mut *c)
            .await?;
    let seq = if let Some(n) = live {
        n
    } else {
        sqlx::query("INSERT INTO c2c_reviews(order_id,phase,origin_state,issue,opened_by,created) VALUES(?,'after_sale',?,?,?,?)")
        .bind(order).bind(state).bind(issue).bind(&u.id).bind(now()).execute(&mut *c).await?.last_insert_rowid()
    };
    let ticket = room(c, seq, order, &u.id, &u.id, Some(reason)).await?;
    let mut ack = json!({"review":seq.to_string(),"ticket":ticket});
    if let Some((hold, at)) = sqlx::query_as::<_, (i64, i64)>(
        "SELECT hold,reported_ms FROM c2c_fast_cases WHERE review=?",
    )
    .bind(seq)
    .fetch_optional(c)
    .await?
    {
        ack["fastProtection"] = json!({"order":order,"hold":hold.to_string(),"reportedMs":at});
    }
    Ok(ack)
}
pub async fn finish(
    c: &mut SqliteConnection,
    seq: i64,
    actor: &str,
    result: &str,
    note: &str,
) -> Result<()> {
    crate::c2c_refunds::finish(c, seq, actor, result).await?;
    let updated=sqlx::query("UPDATE c2c_reviews SET state='closed',result=?,conclusion=?,closed_by=?,finished=?,agreement_id=NULL,agreement_by=NULL,agreement_text=NULL WHERE seq=? AND state='open'")
        .bind(result).bind(note).bind(actor).bind(now()).bind(seq).execute(&mut *c).await?;
    ensure(updated.rows_affected() == 1, "复核已处理")?;
    announce(c, seq, actor, note).await?;
    sqlx::query("UPDATE tickets SET state='closed',updated=? WHERE id IN (SELECT ticket FROM c2c_review_rooms WHERE review_seq=?)")
        .bind(now()).bind(seq).execute(c).await?;
    Ok(())
}
pub async fn announce(c: &mut SqliteConnection, seq: i64, actor: &str, note: &str) -> Result<()> {
    let tickets: Vec<String> =
        sqlx::query_scalar("SELECT ticket FROM c2c_review_rooms WHERE review_seq=?")
            .bind(seq)
            .fetch_all(&mut *c)
            .await?;
    for t in tickets {
        support::insert(c, &t, actor, note).await?;
    }
    Ok(())
}
pub async fn action(c: &mut SqliteConnection, u: &User, v: &Value, kind: &str) -> Result<Value> {
    let seq = sequence(v)?;
    let r = accessible(c, u, seq).await?;
    let order = r.get::<&str, _>("order_id");
    if kind == "c2c_review_room" {
        let party = if u.staff() {
            r.get::<&str, _>(choice(v, "party", &["buyer", "seller"])?)
        } else {
            &u.id
        };
        if r.get::<&str, _>("state") == "closed" {
            let ticket: String = sqlx::query_scalar(
                "SELECT ticket FROM c2c_review_rooms WHERE review_seq=? AND party=?",
            )
            .bind(seq)
            .bind(party)
            .fetch_one(c)
            .await?;
            return Ok(json!({"ticket":ticket,"review":seq.to_string()}));
        }
        let ticket = room(c, seq, order, party, &u.id, None).await?;
        if u.staff() {
            sqlx::query("UPDATE tickets SET agent=?,updated=? WHERE id=? AND agent IS NULL")
                .bind(&u.id)
                .bind(now())
                .bind(&ticket)
                .execute(c)
                .await?;
        }
        return Ok(json!({"ticket":ticket,"review":seq.to_string()}));
    }
    ensure(r.get::<&str, _>("state") == "open", "复核已结束")?;
    ensure(
        r.get::<&str, _>("phase") == "after_sale",
        "此操作适用于订单售后",
    )?;
    ensure(
        !merchant::has_pending(c, order).await?,
        "请先完成或撤回待复核方案",
    )?;
    if kind == "c2c_review_close" {
        if !(u.role == "admin" || (u.staff() && assigned(c, seq, &u.id).await?)) {
            return Err(denied("请由接待客服或管理员核验"));
        }
        let note = text(v, "reason", 500)?;
        crate::c2c_refunds::decision(c, order, seq, "staff_closed", &v["refundCheck"]).await?;
        crate::c2c_shortfalls::authorize_close(c, seq, &u.id, "staff_closed", &v["shortfallCheck"])
            .await?;
        finish(c, seq, &u.id, "staff_closed", note).await?;
        audit(c, &u.id, kind, order, note).await?;
    } else {
        ensure(
            u.id == r.get::<&str, _>("buyer") || u.id == r.get::<&str, _>("seller"),
            "请由订单当事人确认",
        )?;
        let old = r.get::<Option<&str>, _>("agreement_id");
        if kind == "c2c_agreement" {
            ensure(old.is_none(), "已有待确认的和解内容")?;
            let terms = text(v, "terms", 500)?;
            sqlx::query(
                "UPDATE c2c_reviews SET agreement_id=?,agreement_by=?,agreement_text=? WHERE seq=?",
            )
            .bind(id())
            .bind(&u.id)
            .bind(terms)
            .bind(seq)
            .execute(&mut *c)
            .await?;
            announce(c, seq, &u.id, "一方已提交和解内容，请在订单复核中核对。").await?;
        } else {
            ensure(
                old == Some(text(v, "agreement", 64)?),
                "和解内容已更新，请重新核对",
            )?;
            let mine = r.get::<&str, _>("agreement_by") == u.id;
            if kind == "c2c_accept_agreement" {
                ensure(!mine, "请由交易对方确认和解结果")?;
                let note = r.get::<&str, _>("agreement_text");
                crate::c2c_refunds::decision(c, order, seq, "agreement", &v["refundCheck"]).await?;
                crate::c2c_shortfalls::authorize_close(
                    c,
                    seq,
                    &u.id,
                    "agreement",
                    &v["shortfallCheck"],
                )
                .await?;
                finish(c, seq, &u.id, "agreement", note).await?;
                audit(c, &u.id, kind, order, note).await?;
            } else {
                ensure(kind == "c2c_withdraw_agreement" && mine, "请由发起人撤回")?;
                sqlx::query("UPDATE c2c_reviews SET agreement_id=NULL,agreement_by=NULL,agreement_text=NULL WHERE seq=?").bind(seq).execute(c).await?;
            }
        }
    }
    Ok(json!({"review":seq.to_string()}))
}
