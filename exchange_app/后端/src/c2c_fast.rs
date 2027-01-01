use crate::{api, auth, c2c_incoming, c2c_reviews, core::*};
use auth::action_mail::{Binding, Issue};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
pub mod reports;
const HOLD_MS: i64 = 3 * 24 * 60 * 60 * 1000;
const PURPOSE: &str = "c2c_fast_settle";
const SCHEMA: &str = "SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN ('c2c_fast_holds','c2c_fast_cases')";
const USED: &str = "SELECT EXISTS(SELECT 1 FROM c2c_operations WHERE action IN('fast_release','fast_cancel') AND status='posted') OR EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.fastGuarantee')='object') OR EXISTS(SELECT 1 FROM c2c_order_events WHERE action IN('fast_release','fast_cancel'))";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    if n != 2 {
        ensure(
            n == 0
                && !sqlx::query_scalar::<_, bool>(USED)
                    .fetch_one(&mut *c)
                    .await?,
            "快速处理担保资料不完整，请核对备份",
        )?;
    }
    sqlx::raw_sql(include_str!("../c2c_fast.sql"))
        .execute(c)
        .await?;
    Ok(())
}
pub async fn reserved(c: &mut SqliteConnection, owner: &str) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT COALESCE(SUM(quantity-paid),0) FROM c2c_fast_holds WHERE merchant=? AND ended_ms IS NULL").bind(owner).fetch_one(c).await?)
}
// Only a review opened inside the guarantee window may spend its dedicated lien.
// A later review for the same order uses ordinary, unallocated merchant collateral.
pub async fn unrelated_reserves(
    c: &mut SqliteConnection,
    owner: &str,
    review: Option<i64>,
) -> Result<(i64, i64)> {
    Ok(sqlx::query_as("SELECT (SELECT COALESCE(SUM(quantity-paid),0) FROM c2c_fast_holds
        WHERE merchant=?1 AND ended_ms IS NULL AND seq IS NOT (SELECT hold FROM c2c_fast_cases WHERE review=?2)),
        (SELECT COALESCE(SUM(m.amount),0) FROM merchant_claims m WHERE m.merchant=?1 AND m.state='pending'
        AND NOT EXISTS(SELECT 1 FROM c2c_fast_covered_reviews x WHERE x.review=m.review_seq AND x.order_id=m.order_id))")
        .bind(owner).bind(review).fetch_one(c).await?)
}
fn capacity(posted: i64) -> i64 {
    (i128::from(posted) * 80 / 100) as i64
}
// Amounts in the ledger have eight decimals. Merchant deposits accept six.
fn funding_gap(posted: i64, required: i64, held: i64, claims: i64, quantity: i64) -> i128 {
    let used = i128::from(held) + i128::from(quantity);
    let target = ((used * 5 + 3) / 4)
        .max(used + i128::from(claims))
        .max(i128::from(required));
    let missing = (target - i128::from(posted)).max(0);
    (missing + 99) / 100 * 100
}
const ORDER:&str="SELECT o.*,a.owner maker,u.merchant merchant_status,u.frozen mf,u.banned mb,v.frozen pf,v.banned pb,t.required,
 COALESCE(w.held,0) posted,r.seq review,r.issue,r.opened_by,r.respondent,r.appeal_stage,r.handoff,r.appeal_reply,r.reply_due_ms,r.restricted_at,
 EXISTS(SELECT 1 FROM c2c_merchant_exits x WHERE x.owner=a.owner AND x.state<>'done') exiting,
 EXISTS(SELECT 1 FROM c2c_ad_cleanup x WHERE x.owner=a.owner) cleaning,
 EXISTS(SELECT 1 FROM c2c_review_rooms rm JOIN tickets tk ON tk.id=rm.ticket WHERE rm.review_seq=r.seq AND (tk.agent IS NOT NULL OR EXISTS(SELECT 1 FROM support_queue_history sh WHERE sh.ticket=tk.id AND sh.agent IS NOT NULL))) assigned,
 EXISTS(SELECT 1 FROM c2c_evidence x WHERE x.review_seq=r.seq AND x.sender=v.id)
 OR EXISTS(SELECT 1 FROM c2c_messages x WHERE x.order_id=o.id AND x.sender=v.id AND x.at_ms>=r.reply_due_ms-600000)
 OR EXISTS(SELECT 1 FROM c2c_review_rooms rm JOIN messages m ON m.ticket=rm.ticket WHERE rm.review_seq=r.seq AND m.sender=v.id) responded,
 EXISTS(SELECT 1 FROM c2c_incoming i WHERE i.order_id=o.id AND i.voided_ms IS NULL) incoming,
 EXISTS(SELECT 1 FROM sandbox_receipts s WHERE s.order_id=o.id AND s.refunded IS NULL) test_paid,
 EXISTS(SELECT 1 FROM merchant_claims m WHERE m.order_id=o.id AND m.state IN('pending','approved')) claimed
 FROM p2p_orders o JOIN ads a ON a.id=o.ad JOIN users u ON u.id=a.owner JOIN users v ON v.id=CASE a.owner WHEN o.buyer THEN o.seller ELSE o.buyer END
 LEFT JOIN merchant_terms t ON t.uid=a.owner LEFT JOIN wallets w ON w.uid=a.owner AND w.wallet='merchant_bond' AND w.asset='USDT'
 LEFT JOIN c2c_reviews r ON r.order_id=o.id AND r.phase='escrow' AND r.state='open' AND r.origin_state='paid' WHERE o.id=? AND a.owner=?";
async fn context(c: &mut SqliteConnection, u: &User, order: &str) -> Result<Option<SqliteRow>> {
    Ok(sqlx::query(ORDER)
        .bind(order)
        .bind(&u.id)
        .fetch_optional(c)
        .await?)
}
struct Offer {
    terms: Value,
    reason: &'static str,
    held: i64,
    claims: i64,
    topup: Option<Value>,
}
impl Offer {
    fn view(self, posted: i64) -> Value {
        json!({"terms":self.terms,"available":self.reason.is_empty(),"reason":self.reason,"topup":self.topup,
            "held":fmt(self.held),"otherClaims":fmt(self.claims),"cap":fmt(capacity(posted))})
    }
}
async fn offer(c: &mut SqliteConnection, u: &User, r: &SqliteRow) -> Result<Option<Offer>> {
    let Some(review) = r.get::<Option<i64>, _>("review") else {
        return Ok(None);
    };
    let due = r.get::<Option<i64>, _>("reply_due_ms");
    let issue = r.get::<&str, _>("issue");
    let buy = u.id == r.get::<&str, _>("buyer");
    let action = if buy { "fast_release" } else { "fast_cancel" };
    let order = r.get::<&str, _>("id");
    let Some(channel) = c2c_incoming::channel(r.get("method")) else {
        return Ok(None);
    };
    if r.get::<Option<&str>, _>("opened_by") != Some(&u.id)
        || issue
            != if buy {
                "release_delay"
            } else {
                "payment_missing"
            }
        || due.is_none()
    {
        return Ok(None);
    }
    let qty = r.get::<i64, _>("quantity");
    let posted = r.get::<i64, _>("posted");
    let (held, claims) = unrelated_reserves(c, &u.id, None).await?;
    let required = r.get::<Option<i64>, _>("required").unwrap_or(0);
    let gap = funding_gap(posted, required, held, claims, qty);
    let mut can_topup = false;
    let reason = if r.get::<&str, _>("state") != "disputed"
        || r.get::<&str, _>("merchant_status") != "approved"
        || r.get::<bool, _>("exiting")
        || r.get::<bool, _>("cleaning")
    {
        "商家资格或托管状态已变化"
    } else if r.get::<bool, _>("mf")
        || r.get::<bool, _>("mb")
        || r.get::<bool, _>("pf")
        || r.get::<bool, _>("pb")
        || r.get::<Option<i64>, _>("restricted_at").is_some()
    {
        "账户或订单处于安全复核"
    } else if r.get::<bool, _>("assigned")
        || r.get::<bool, _>("claimed")
        || r.get::<bool, _>("responded")
        || r.get::<Option<&str>, _>("appeal_reply").is_some()
        || !(r.get::<&str, _>("appeal_stage") == "reply"
            || r.get::<Option<&str>, _>("handoff") == Some("timeout"))
    {
        "交易对方已回应或案件已由人工接待"
    } else if now_ms() < due.unwrap() {
        "等待本轮申诉的回应时限结束"
    } else if !buy && (r.get::<bool, _>("incoming") || r.get::<bool, _>("test_paid")) {
        "已有实际到账记录，请核对付款或办理原路退款"
    } else if sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM c2c_shortfall_events WHERE review=?1) OR EXISTS(SELECT 1 FROM c2c_reviews r JOIN c2c_shortfall_pairs p ON p.order_id=r.order_id WHERE r.seq=?1)",
    )
    .bind(review)
    .fetch_one(&mut *c)
    .await?
    {
        "本案有少付款核对记录，请按本案当前资料核验结算"
    } else if crate::c2c_refunds::in_progress(c, order).await? {
        "本单已有人民币退款核对"
    } else if required <= 0 {
        "商家尚未核定履约保证金额度"
    } else if gap > 0 {
        can_topup = i128::from(posted) + gap <= i128::from(MAX_FIXED);
        "可用保证金或八成保障额度不足"
    } else {
        ""
    };
    let terms = json!({"order":order,"review":review.to_string(),"action":action,"merchant":u.id,"party":r.get::<&str,_>("respondent"),"quantity":fmt(qty),"fiat":fmt(r.get("fiat")),"channel":channel,"bond":fmt(posted),"holdMs":HOLD_MS,"capPercent":80,"replyDueMs":due});
    let topup = can_topup.then(|| {
        json!({"kind":"merchant_bond_topup","forOrder":terms,
        "quantity":fmt_wide(gap),"expectedRequired":fmt(required),"expectedPosted":fmt(posted)})
    });
    Ok(Some(Offer {
        terms,
        reason,
        held,
        claims,
        topup,
    }))
}
pub async fn check_topup(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<()> {
    let order = text(&v["forOrder"], "order", 36)?;
    let current = offer_for(c, u, order).await?;
    ensure(
        current.as_ref().and_then(|o| o.get("topup")) == Some(v),
        "本单可用担保、所需补款或申诉进度已变化，请重新核对",
    )
}
pub async fn offer_for(c: &mut SqliteConnection, u: &User, order: &str) -> Result<Option<Value>> {
    let Some(r) = context(c, u, order).await? else {
        return Ok(None);
    };
    Ok(offer(c, u, &r).await?.map(|o| o.view(r.get("posted"))))
}
pub async fn quote(
    State(a): State<App>,
    h: HeaderMap,
    Path(order): Path<String>,
) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let r = context(&mut tx, &u, &order)
        .await?
        .ok_or_else(|| Error(StatusCode::NOT_FOUND, "没有本人的广告方订单".into()))?;
    let quote = offer(&mut tx, &u, &r)
        .await?
        .map(|o| o.view(r.get("posted")));
    Ok(Json(
        json!({"owner":u.id,"order":order,"offer":quote,"serverTime":now_ms()}),
    ))
}
struct Approved {
    row: SqliteRow,
    offer: Offer,
    photo: Option<(i64, String)>,
}
async fn approved(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Approved> {
    u.active()?;
    crate::auth::protection::allow_outbound(c, &u.id).await?;
    ensure(
        v["kind"] == PURPOSE
            && v["confirmed"] == true
            && v.as_object().is_some_and(|x| {
                x.keys().all(|k| {
                    ["id", "kind", "terms", "confirmed", "evidence", "shareProof"]
                        .contains(&k.as_str())
                })
            }),
        "请确认本单的保证金额及期限",
    )?;
    let order = text(v, "id", 36)?;
    let row = context(c, u, order)
        .await?
        .ok_or_else(|| bad("只有本单广告方可以申请快速处理"))?;
    let offer = offer(c, u, &row)
        .await?
        .ok_or_else(|| bad("该托管申诉无法快速处理"))?;
    ensure(offer.reason.is_empty(), offer.reason)?;
    ensure(
        v["terms"] == offer.terms,
        "订单、申诉或保证金条款已变化，请重新核对",
    )?;
    let photo = if offer.terms["action"] == "fast_release" {
        ensure(
            v["shareProof"] == true,
            "请确认向本单卖方出示选定的付款证明",
        )?;
        let seq = v["evidence"]
            .as_str()
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|n| *n > 0)
            .ok_or_else(|| bad("请选择本案本人上传的付款证明"))?;
        let hash: String = sqlx::query_scalar(
            "SELECT digest FROM c2c_evidence WHERE seq=? AND review_seq=? AND sender=?",
        )
        .bind(seq)
        .bind(row.get::<i64, _>("review"))
        .bind(&u.id)
        .fetch_optional(&mut *c)
        .await?
        .ok_or_else(|| bad("付款凭证与本案不符"))?;
        let already_used: bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_fast_holds WHERE merchant=? AND proof_digest=? AND evidence IS NOT NULL)")
            .bind(&u.id).bind(&hash).fetch_one(&mut *c).await?;
        ensure(!already_used, "这张付款凭证已用于另一笔快速收币订单")?;
        Some((seq, hash))
    } else {
        ensure(
            v.get("evidence").is_none() && v.get("shareProof").is_none(),
            "卖单取消无需公开付款凭证",
        )?;
        None
    };
    Ok(Approved { row, offer, photo })
}
async fn binding(
    c: &mut SqliteConnection,
    h: &HeaderMap,
    u: &User,
    nonce: &str,
    v: &Value,
) -> Result<Binding> {
    Binding::new(
        c,
        h,
        u,
        nonce,
        &digest(v.to_string().as_bytes()),
        PURPOSE,
        "c2c-fast-guarantee-v1",
    )
    .await
}
pub async fn challenge(
    State(a): State<App>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    let nonce = api::command_nonce(&h)?;
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    ensure(
        api::committed(&mut tx, &u.id, nonce, &digest(v.to_string().as_bytes()))
            .await?
            .is_none(),
        "该操作已有回执",
    )?;
    let p = approved(&mut tx, &u, &v).await?;
    let bound = binding(&mut tx, &h, &u, nonce, &v).await?;
    let factor = auth::authenticator::enabled(&mut tx, &u.id).await?;
    let receipt = |mut reply: Json<Value>| {
        reply.0["authenticatorRequired"] = json!(factor);
        reply.0["terms"] = p.offer.terms.clone();
        reply.0["evidence"] = v["evidence"].clone();
        reply
    };
    let mail = match bound.issue(&mut tx, &a, &u).await? {
        Issue::Ready(r) => return Ok(receipt(r)),
        Issue::Send(letter) => letter,
    };
    tx.commit().await?;
    let action = if p.photo.is_some() {
        "快速收币并向卖方出示付款凭证"
    } else {
        "快速取消并取回卖单托管币"
    };
    let body = format!(
        "本单申请{action}。\r\n订单 {}\r\n等额保证金 {} USDT 将占用三天。保障期内的售后争议继续占用担保。\r\n验证码 {}\r\n",
        text(&v, "id", 36)?,
        fmt(p.row.get("quantity")),
        mail.code
    );
    bound
        .deliver(&a, &mail, "C2C 广告方快速处理验证", body)
        .await?;
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let current = auth::user(&mut tx, &h).await?;
    ensure(current.id == u.id, "登录账户已变化")?;
    approved(&mut tx, &current, &v).await?;
    let reply = bound.ready(&mut tx, &mail).await?;
    tx.commit().await?;
    Ok(receipt(reply))
}
pub async fn confirm(
    c: &mut SqliteConnection,
    a: &App,
    h: &HeaderMap,
    u: &User,
    nonce: &str,
    v: &Value,
    verification: Option<&Value>,
) -> Result<Option<Value>> {
    let p = approved(c, u, v).await?;
    let Some(login) =
        verification.and_then(|x| serde_json::from_value::<auth::Login>(x.clone()).ok())
    else {
        return Ok(None);
    };
    let bound = binding(c, h, u, nonce, v).await?;
    if !bound.verify(c, a, u, &login).await? {
        return Ok(None);
    }
    let r = &p.row;
    let order = r.get::<&str, _>("id");
    let review = r.get::<i64, _>("review");
    let q = r.get::<i64, _>("quantity");
    let buyer = r.get::<&str, _>("buyer");
    let seller = r.get::<&str, _>("seller");
    let buy = p.photo.is_some();
    let action = if buy { "fast_release" } else { "fast_cancel" };
    let peer = if buy { seller } else { buyer };
    let checkpoint:i64=sqlx::query_scalar("SELECT seq FROM movements WHERE uid=? AND wallet='merchant_bond' AND asset='USDT' ORDER BY seq DESC LIMIT 1").bind(&u.id).fetch_one(&mut *c).await?;
    let at = now_ms();
    let end = at + HOLD_MS;
    if buy {
        crate::p2p::pay_buyer(c, order, buyer, seller, q).await?;
    } else {
        change(c, seller, "funding", "USDT", (q, -q), order, "C2C 交易退回").await?;
    }
    let state = if buy { "filled" } else { "cancelled" };
    let n = sqlx::query("UPDATE p2p_orders SET state=? WHERE id=? AND state='disputed'")
        .bind(state)
        .bind(order)
        .execute(&mut *c)
        .await?
        .rows_affected();
    ensure(n == 1, "订单已处理")?;
    let event:i64=sqlx::query_scalar("UPDATE c2c_order_events SET action=?,actor=?,settled_to=?,appeal_review=? WHERE seq=(SELECT MAX(seq) FROM c2c_order_events WHERE order_id=? AND state=? AND previous='disputed') RETURNING seq")
  .bind(action).bind(&u.id).bind(if buy{"buyer"}else{"seller"}).bind(review).bind(order).bind(state).fetch_one(&mut *c).await?;
    let summary = if buy {
        "广告方凭付款证明快速收币，等额 USDT 保证金进入三天保障期。"
    } else {
        "卖方广告方快速取消，等额 USDT 保证金进入三天保障期。"
    };
    c2c_reviews::finish(c, review, &u.id, action, summary).await?;
    sqlx::query("INSERT INTO c2c_fast_holds(order_id,review,merchant,party,action,quantity,fiat,channel,posted,prior_held,other_claims,bond_entry,evidence,proof_digest,nonce,grant_id,generation,reply_due,started_ms,due_ms,check_ms,event) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
  .bind(order).bind(review).bind(&u.id).bind(peer).bind(action).bind(q).bind(r.get::<i64,_>("fiat")).bind(p.offer.terms["channel"].as_str()).bind(r.get::<i64,_>("posted")).bind(p.offer.held).bind(p.offer.claims).bind(checkpoint)
  .bind(p.photo.as_ref().map(|p|p.0)).bind(p.photo.as_ref().map(|p|&p.1)).bind(nonce).bind(verification.and_then(|v|v["challenge"].as_str())).bind(bound.generation()).bind(r.get::<i64,_>("reply_due_ms")).bind(at).bind(end).bind(end).bind(event).execute(&mut *c).await?;
    audit(c, &u.id, action, order, summary).await?;
    let receipt = reports::by_order(c, order)
        .await?
        .ok_or_else(|| bad("未找到保证金回执"))?;
    Ok(Some(json!({"id":order,"fastGuarantee":receipt})))
}
pub async fn expire_due(c: &mut SqliteConnection, at: i64) -> Result<usize> {
    let rows=sqlx::query("SELECT h.seq,(u.frozen OR u.banned OR p.frozen OR p.banned
  OR EXISTS(SELECT 1 FROM c2c_fast_cases x JOIN c2c_reviews r ON r.seq=x.review WHERE x.hold=h.seq AND r.state='open')
  OR EXISTS(SELECT 1 FROM merchant_claims m JOIN c2c_fast_cases x ON x.review=m.review_seq WHERE m.order_id=h.order_id AND x.hold=h.seq AND m.state='pending')) blocked
  FROM c2c_fast_holds h JOIN users u ON u.id=h.merchant JOIN users p ON p.id=h.party WHERE h.ended_ms IS NULL AND h.check_ms<=? ORDER BY h.check_ms,h.seq LIMIT 64").bind(at).fetch_all(&mut *c).await?;
    for r in &rows {
        let blocked = r.get::<bool, _>("blocked");
        sqlx::query(
            "UPDATE c2c_fast_holds SET ended_ms=?,check_ms=? WHERE seq=? AND ended_ms IS NULL",
        )
        .bind((!blocked).then_some(at))
        .bind(if blocked { at + 60000 } else { at })
        .bind(r.get::<i64, _>("seq"))
        .execute(&mut *c)
        .await?;
    }
    Ok(rows.len())
}
pub async fn expire(a: &App) -> Result<bool> {
    let at = now_ms();
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM c2c_fast_holds WHERE ended_ms IS NULL AND check_ms<=?)",
    )
    .bind(at)
    .fetch_one(&a.db)
    .await?;
    if !pending {
        return Ok(false);
    }
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let n = expire_due(&mut tx, now_ms()).await?;
    tx.commit().await?;
    Ok(n == 64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Connection;

    #[tokio::test]
    async fn expiry_at_72_hours_respects_frozen_parties_claims_and_timely_reviews() {
        let mut c = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql("CREATE TABLE users(id INTEGER PRIMARY KEY,frozen INTEGER DEFAULT 0,banned INTEGER DEFAULT 0);
            CREATE TABLE c2c_fast_holds(seq INTEGER PRIMARY KEY,merchant INTEGER,party INTEGER,order_id INTEGER,check_ms INTEGER,ended_ms INTEGER);
            CREATE TABLE c2c_reviews(seq INTEGER PRIMARY KEY,state TEXT);
            CREATE TABLE c2c_fast_cases(hold INTEGER,review INTEGER);
            CREATE TABLE merchant_claims(order_id INTEGER,review_seq INTEGER,state TEXT);
            INSERT INTO users(id) VALUES(1),(2),(3),(4);
            UPDATE users SET frozen=1 WHERE id=3;
            UPDATE users SET banned=1 WHERE id=4;
            INSERT INTO c2c_reviews VALUES(42,'open'); INSERT INTO c2c_fast_cases VALUES(4,42);
            INSERT INTO c2c_fast_cases VALUES(5,43);
            INSERT INTO merchant_claims VALUES(5,43,'pending'),(6,44,'pending');").execute(&mut c).await.unwrap();
        let at = 1_790_000_000_000 + HOLD_MS;
        for (i, m, p) in [
            (1, 1, 2),
            (2, 3, 2),
            (3, 1, 4),
            (4, 1, 2),
            (5, 1, 2),
            (6, 1, 2),
        ] {
            sqlx::query("INSERT INTO c2c_fast_holds VALUES(?,?,?,?,?,NULL)")
                .bind(i)
                .bind(m)
                .bind(p)
                .bind(i)
                .bind(at)
                .execute(&mut c)
                .await
                .unwrap();
        }
        assert_eq!(expire_due(&mut c, at - 1).await.unwrap(), 0);
        assert_eq!(expire_due(&mut c, at).await.unwrap(), 6);
        let ended: Vec<i64> = sqlx::query_scalar(
            "SELECT seq FROM c2c_fast_holds WHERE ended_ms IS NOT NULL ORDER BY seq",
        )
        .fetch_all(&mut c)
        .await
        .unwrap();
        assert_eq!(ended, vec![1, 6]);
        assert_eq!(expire_due(&mut c, at + 59_999).await.unwrap(), 0);
        sqlx::raw_sql("UPDATE users SET frozen=0,banned=0; UPDATE c2c_reviews SET state='closed'; UPDATE merchant_claims SET state='rejected'").execute(&mut c).await.unwrap();
        assert_eq!(expire_due(&mut c, at + 60_000).await.unwrap(), 4);
        assert_eq!(expire_due(&mut c, at + 120_000).await.unwrap(), 0);
        assert_eq!(capacity(101), 80);
        assert_eq!(i128::from(capacity(i64::MAX)), i128::from(i64::MAX) * 4 / 5);
        assert_eq!(funding_gap(10000, 5000, 8000, 0, 1), 100);
        assert_eq!(funding_gap(10000, 5000, 7900, 3000, 100), 1000);
        assert_eq!(funding_gap(5000, 10000, 0, 0, 1), 5000);
        assert_eq!(funding_gap(10000, 5000, 0, 0, 8000), 0);
    }
}
