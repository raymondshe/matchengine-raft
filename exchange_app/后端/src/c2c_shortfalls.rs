// Each declaration describes an external fiat transfer. Only the existing escrow
// and bond settlement paths may move USDT.
use crate::{auth, c2c_incoming, c2c_pricing, c2c_refunds, c2c_reviews, core::*};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
mod audit;
pub use audit::inspect as audit;
mod view;
pub use view::{history, payment, receipt, summary};
fn conflict(s: &str) -> Error {
    Error(StatusCode::CONFLICT, s.to_owned())
}
fn state(action: &str) -> &str {
    match action {
        "report" => "reported",
        "accept" => "accepted",
        "sent" => "sent",
        "confirm" => "confirmed",
        "contest" => "contested",
        "withdraw" => "withdrawn",
        "dismiss" => "dismissed",
        _ => "none",
    }
}
fn check(r: &SqliteRow) -> Value {
    json!({"revision":r.get::<i64,_>("revision"),"state":state(r.get("action"))})
}
async fn latest(c: &mut SqliteConnection, review: i64) -> Result<Option<SqliteRow>> {
    Ok(sqlx::query(
        "SELECT * FROM c2c_shortfall_events WHERE review=? ORDER BY revision DESC LIMIT 1",
    )
    .bind(review)
    .fetch_optional(c)
    .await?)
}
fn eligible(r: &SqliteRow) -> bool {
    !r.get::<bool, _>("registered_excess")
        && r.get::<Option<&str>, _>("channel").is_none()
        && c2c_incoming::channel(r.get("method")).is_some()
        && ((r.get::<&str, _>("phase") == "after_sale"
            && r.get::<&str, _>("order_state") == "filled")
            || (r.get::<&str, _>("phase") == "escrow"
                && (r.get::<&str, _>("origin_state") == "paid"
                    || r.get::<bool, _>("previous_payment"))))
}
fn reference(v: &Value) -> Result<String> {
    c2c_incoming::reference_key(text(v, "reference", 96)?)
        .ok_or_else(|| bad("请填写支付账户上的有效流水号"))
}
async fn active_parties(c: &mut SqliteConnection, buyer: &str, seller: &str) -> Result<()> {
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM users WHERE id IN (?,?) AND frozen=0 AND banned=0",
    )
    .bind(buyer)
    .bind(seller)
    .fetch_one(&mut *c)
    .await?;
    ensure(n == 2, "账户受限，请让客服核验，暂停补付")?;
    crate::auth::protection::allow_outbound(c, buyer).await
}
async fn round_event(
    c: &mut SqliteConnection,
    review: i64,
    round: i64,
    action: &str,
) -> Result<Option<SqliteRow>> {
    Ok(sqlx::query("SELECT * FROM c2c_shortfall_events WHERE review=? AND round=? AND action=? ORDER BY revision DESC LIMIT 1").bind(review).bind(round).bind(action).fetch_optional(c).await?)
}
pub async fn change(
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    nonce: &str,
    action: &str,
) -> Result<Value> {
    let review = c2c_reviews::sequence(v)?;
    let row = c2c_reviews::accessible(c, u, review).await?;
    let order = text(v, "id", 36)?;
    let buyer = row.get::<&str, _>("buyer");
    let seller = row.get::<&str, _>("seller");
    ensure(
        row.get::<&str, _>("order_id") == order
            && row.get::<&str, _>("state") == "open"
            && eligible(&row),
        "请选择已登记付款的托管申诉或已放币售后",
    )?;
    let prev = latest(c, review).await?;
    let previous = prev.as_ref().map_or(0, |r| r.get::<i64, _>("revision"));
    if v["revision"].as_i64() != Some(previous) {
        return Err(conflict("少付款核对进度已变化，请刷新本案"));
    }
    let stage = prev.as_ref().map_or("none", |r| r.get::<&str, _>("action"));
    let permitted = match action {
        "report" | "confirm" | "withdraw" => u.id == seller,
        "accept" | "sent" => u.id == buyer,
        "contest" => u.id == seller || u.id == buyer,
        "dismiss" => {
            u.admin()?;
            true
        }
        _ => false,
    };
    if !permitted {
        return Err(denied("没有办理本次补款的权限"));
    }
    let rev = previous + 1;
    let round = if action == "report" {
        rev
    } else {
        prev.as_ref()
            .ok_or_else(|| bad("尚无少付款申请"))?
            .get("round")
    };
    let rail = c2c_incoming::channel(row.get("method")).ok_or_else(|| bad("收款方式无效"))?;
    let order_amount: i64 = row.get("fiat");
    let original = round_event(c, review, round, "report").await?;
    let paid = round_event(c, review, round, "sent").await?;
    let due = order_amount - original.as_ref().map_or(0, |r| r.get::<i64, _>("amount"));
    if action != "dismiss" && action != "withdraw" && c2c_refunds::in_progress(c, order).await? {
        return Err(conflict("本单正在核对原路退款，请先处理退款记录"));
    }
    let mut amount = None;
    let mut key = None;
    let mut when = None;
    let mut proof = None;
    let mut prior_full = None;
    let mut reason = None;
    if matches!(action, "report" | "sent" | "confirm") {
        ensure(
            v["channel"] == rail && v["checked"] == true,
            "请确认本人账单和原订单通道",
        )?;
        let cash = c2c_pricing::settlement_amount(v, "amount")?;
        let happened = v["happened"]
            .as_i64()
            .filter(|t| (row.get::<i64, _>("order_created")..=now()).contains(t))
            .ok_or_else(|| bad("账单时间须介于下单与当前之间"))?;
        let evidence = text(v, "evidence", 20)?
            .parse::<i64>()
            .map_err(|_| bad("请选择本人的账单凭证"))?;
        c2c_refunds::own_evidence(c, review, &u.id, evidence).await?;
        let r = reference(v)?;
        if action == "report" {
            ensure(
                matches!(stage, "none" | "withdraw" | "dismiss") && cash < order_amount,
                "首次实收须小于应收金额，且上一轮已经处理",
            )?;
            let settled:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_shortfall_events WHERE order_id=? AND action='confirm')").bind(order).fetch_one(&mut *c).await?;
            ensure(!settled, "本单已有双方核实的足额补款")?;
            if let Some((revision,old_ref))=sqlx::query_as::<_,(i64,String)>("SELECT revision,reference FROM c2c_incoming WHERE order_id=? AND voided_ms IS NULL").bind(order).fetch_optional(&mut *c).await?{
                ensure(row.get::<&str,_>("phase")=="after_sale" && old_ref==r && v["correctsFull"]==true,"本单已有足额记录。托管中请先更正原记录，售后需核对同一笔流水并说明更正")?;
                prior_full=Some(revision);
            }
        } else {
            ensure(cash == due, "补款金额须与本单差额一致")?;
            if action == "sent" {
                let buyer_original:Option<String>=sqlx::query_scalar("SELECT payer_reference FROM c2c_order_events WHERE order_id=? AND action='paid' AND payer_reference IS NOT NULL ORDER BY seq DESC LIMIT 1").bind(order).fetch_optional(&mut *c).await?;
                let first = original.as_ref().ok_or_else(|| bad("缺少首次收款记录"))?;
                ensure(
                    r != first.get::<&str, _>("reference")
                        && buyer_original
                            .as_deref()
                            .and_then(c2c_incoming::reference_key)
                            .as_deref()
                            != Some(&r),
                    "补付须使用第二笔实际汇出流水",
                )?;
                ensure(
                    happened >= first.get::<i64, _>("happened"),
                    "补付时间早于首次实际收款",
                )?;
                ensure(
                    stage == "accept"
                        || (stage == "contest"
                            && paid.is_some()
                            && prev.as_ref().unwrap().get::<&str, _>("actor") == seller),
                    "请先确认原实收金额，已登记的补款须由对方核对",
                )?;
            } else {
                let sent = paid.as_ref().ok_or_else(|| bad("买方尚未登记补付款"))?;
                ensure(
                    stage == "sent"
                        || (stage == "contest"
                            && prev.as_ref().unwrap().get::<&str, _>("actor") == seller),
                    "本次补款尚不可核收",
                )?;
                ensure(
                    happened >= sent.get::<i64, _>("happened"),
                    "到账时间早于本次补付时间",
                )?;
                let first = original.as_ref().unwrap();
                ensure(
                    r != first.get::<&str, _>("reference")
                        && evidence != first.get::<i64, _>("evidence"),
                    "补款须使用另一笔入账流水及其凭证",
                )?;
                let separate:bool=sqlx::query_scalar("SELECT a.digest<>b.digest AND a.digest<>i.digest FROM c2c_evidence a JOIN c2c_evidence b ON b.seq=? JOIN c2c_evidence i ON i.seq=? WHERE a.seq=?").bind(sent.get::<i64,_>("evidence")).bind(first.get::<i64,_>("evidence")).bind(evidence).fetch_one(&mut *c).await?;
                ensure(separate, "请使用卖方本人账户的补款入账凭证")?;
                ensure(
                    r == sent.get::<&str, _>("reference") || v["checkedDifference"] == true,
                    "收付款双方流水号不同，请再次核实本人入账",
                )?;
            }
        }
        let duplicate = if action == "sent" {
            sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM c2c_shortfall_events e WHERE e.actor=?1 AND e.channel=?2 AND e.reference=?3 AND e.action='sent' AND e.order_id<>?4 AND NOT EXISTS(SELECT 1 FROM c2c_shortfall_events n WHERE n.review=e.review AND n.round=e.round AND n.action IN('dismiss','withdraw')))").bind(&u.id).bind(rail).bind(&r).bind(order).fetch_one(&mut *c).await?
        } else {
            sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM c2c_shortfall_credits WHERE actor=?1 AND channel=?2 AND reference=?3)
            OR EXISTS(SELECT 1 FROM c2c_incoming WHERE seller=?1 AND channel=?2 AND reference=?3 AND (voided_ms IS NULL OR void_reason='reversed') AND NOT (order_id=?4 AND revision IS ?5 AND voided_ms IS NULL))
            OR EXISTS(SELECT 1 FROM c2c_fiat_refunds WHERE seller=?1 AND channel=?2 AND (paid_ref=?3 OR sent_ref=?3) AND state NOT IN('withdrawn','dismissed'))").bind(seller).bind(rail).bind(&r).bind(order).bind(prior_full).fetch_one(&mut *c).await?
        };
        if duplicate {
            return Err(conflict("该流水已用于其他核收、退款或已冲正"));
        }
        amount = Some(cash);
        key = Some(r);
        when = Some(happened);
        proof = Some(evidence);
    } else {
        match action {
            "accept" => {
                ensure(
                    stage == "report" || (stage == "contest" && paid.is_none()),
                    "本案不在待确认补款状态",
                )?;
                ensure(
                    v["checked"] == true
                        && c2c_pricing::settlement_amount(v, "original")?
                            == original.as_ref().unwrap().get::<i64, _>("amount")
                        && c2c_pricing::settlement_amount(v, "amount")? == due,
                    "请核对原实收和本次待补金额",
                )?;
                active_parties(c, buyer, seller).await?;
            }
            "contest" => {
                ensure(
                    (u.id == buyer && matches!(stage, "report" | "accept"))
                        || (u.id == seller && stage == "sent"),
                    "当前进度不能提出本项异议",
                )?;
                reason = Some(text(v, "reason", 500)?);
            }
            "withdraw" => {
                ensure(stage == "report", "买方已回应，须由双方或客服继续核验")?;
                reason = Some(text(v, "reason", 500)?);
            }
            "dismiss" => {
                ensure(
                    matches!(stage, "report" | "accept" | "sent" | "contest"),
                    "此轮已经处理",
                )?;
                reason = Some(text(v, "reason", 500)?);
            }
            _ => return Err(bad("未知补款操作")),
        }
    }
    let event=sqlx::query("INSERT INTO c2c_shortfall_events(review,revision,round,order_id,actor,nonce,channel,action,amount,reference,happened,evidence,reason,prior_full,at_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) RETURNING seq")
        .bind(review).bind(rev).bind(round).bind(order).bind(&u.id).bind(nonce).bind(rail).bind(action).bind(amount).bind(key).bind(when).bind(proof).bind(reason).bind(prior_full).bind(now_ms()).fetch_one(&mut *c).await?.get::<i64,_>("seq");
    sqlx::query("UPDATE c2c_reviews SET agreement_id=NULL,agreement_by=NULL,agreement_text=NULL WHERE seq=? AND agreement_id IS NOT NULL").bind(review).execute(&mut *c).await?;
    let message = match action {
        "report" => "卖方提交了首次实收与少付金额，请核对原付款。",
        "accept" => "买方已确认差额，可按原订单收款方式补付。",
        "sent" => "买方已登记补付流水，等待卖方独立核收。",
        "confirm" => "卖方已确认补款足额到账，订单可按当前资料继续处理。",
        "withdraw" => "卖方撤回了本轮少付申请。",
        "dismiss" => "管理员已记录核验意见并驳回本轮申请。",
        _ => "交易一方对补款提出异议，请查阅案件。",
    };
    c2c_reviews::announce(c, review, &u.id, message).await?;
    let sql = format!("{} WHERE e.seq=?", view::EVENT);
    let e = sqlx::query(&sql).bind(event).fetch_one(c).await?;
    Ok(view::ack(&e))
}

pub async fn disposition(
    c: &mut SqliteConnection,
    review: i64,
    step: &str,
    seen: &Value,
    bond: i64,
) -> Result<Option<i64>> {
    let head = latest(c, review).await?;
    if seen != &head.as_ref().map(check).unwrap_or(Value::Null) {
        return Err(conflict("请刷新并核对本案当前的少付款记录"));
    }
    if step == "resolve_refund" {
        let unrepaid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_reviews r JOIN c2c_shortfall_pairs p ON p.order_id=r.order_id WHERE r.seq=? AND NOT EXISTS(SELECT 1 FROM c2c_shortfall_refund_sources s JOIN c2c_fiat_refunds f ON f.review=s.review AND f.revision=s.revision WHERE s.review=r.seq AND s.source_review=p.review AND s.source_revision=p.revision AND s.kind='combined' AND f.state='confirmed'))").bind(review).fetch_one(&mut *c).await?;
        ensure(
            !unrepaid,
            "退回托管币前，买方须确认收到包含首次收款和补款的全额原路退款",
        )?;
    }
    let Some(h) = head else { return Ok(None) };
    match h.get::<&str, _>("action") {
        "confirm" => ensure(
            bond == 0
                && matches!(
                    step,
                    "resolve_release"
                        | "resolve_refund"
                        | "appeal_withdrawn"
                        | "staff_closed"
                        | "agreement"
                ),
            "本案的少付款已经补齐，请按足额收款处理",
        )?,
        "withdraw" | "dismiss" => {}
        _ => {
            let refunded:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_fiat_refunds f JOIN c2c_shortfall_events r ON r.review=f.review AND r.revision=? WHERE f.review=? AND f.state='confirmed' AND f.purpose='full' AND f.paid_ref=r.reference AND f.amount=r.amount AND NOT EXISTS(SELECT 1 FROM c2c_shortfall_events e WHERE e.review=r.review AND e.round=r.round AND e.action='sent'))")
            .bind(h.get::<i64,_>("round")).bind(review).fetch_one(c).await?;
            ensure(
                step == "resolve_refund" && refunded,
                "少付款仍在核对。可补齐、核实已退回的原实收款，或由管理员记录核验结果",
            )?
        }
    }
    Ok(Some(h.get("revision")))
}
pub async fn authorize_close(
    c: &mut SqliteConnection,
    review: i64,
    actor: &str,
    step: &str,
    seen: &Value,
) -> Result<()> {
    if let Some(rev) = disposition(c, review, step, seen, 0).await? {
        sqlx::query(
            "INSERT INTO c2c_shortfall_closures(review,revision,actor,result) VALUES(?,?,?,?)",
        )
        .bind(review)
        .bind(rev)
        .bind(actor)
        .bind(step)
        .execute(c)
        .await?;
    }
    Ok(())
}
pub async fn pair(c: &mut SqliteConnection, order: &str) -> Result<Option<SqliteRow>> {
    Ok(
        sqlx::query("SELECT * FROM c2c_shortfall_pairs WHERE order_id=?")
            .bind(order)
            .fetch_optional(c)
            .await?,
    )
}
pub fn pair_check(p: &SqliteRow) -> Value {
    json!({"review":p.get::<i64,_>("review").to_string(),"revision":p.get::<i64,_>("revision"),"original":fmt(p.get("original")),"supplement":fmt(p.get("supplement"))})
}
pub async fn refundable(
    c: &mut SqliteConnection,
    review: i64,
    order: &str,
    purpose: &str,
    reference: &str,
    amount: i64,
) -> Result<Option<i64>> {
    let row=sqlx::query("SELECT h.review,i.reference,i.amount,i.happened,EXISTS(SELECT 1 FROM c2c_shortfall_events s WHERE s.review=h.review AND s.round=h.round AND s.action='sent') sent FROM c2c_shortfall_heads h JOIN c2c_shortfall_events i ON i.review=h.review AND i.revision=h.round WHERE h.order_id=? AND h.action NOT IN('withdraw','dismiss','confirm') AND NOT EXISTS(SELECT 1 FROM c2c_shortfall_closures z JOIN c2c_fiat_refunds f ON f.review=z.review WHERE z.review=h.review AND z.result='resolve_refund' AND f.state='applied' AND f.paid_ref=i.reference AND f.amount=i.amount) ORDER BY h.seq DESC LIMIT 1").bind(order).fetch_optional(&mut *c).await?;
    if let Some(r) = row {
        ensure(
            review == r.get::<i64, _>("review")
                && purpose == "full"
                && !r.get::<bool, _>("sent")
                && r.get::<&str, _>("reference") == reference
                && r.get::<i64, _>("amount") == amount,
            "本案只可原路退回已登记的首次实收；补付已登记时须先核对补款",
        )?;
        return Ok(Some(r.get("happened")));
    }
    Ok(None)
}
