// Fiat moves between the parties. These declarations, independent receipt confirmations
// and staff decisions are recorded separately from the existing USDT settlement.
use crate::{c2c_incoming, c2c_pricing::settlement_amount, c2c_reviews, core::*};
use axum::http::StatusCode;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
mod audit;
mod view;
pub use audit::audit;
pub use view::{history, latest_summary, summary};

fn conflict(s: &str) -> Error {
    Error(StatusCode::CONFLICT, s.to_owned())
}
fn reference(v: &Value, key: &str) -> Result<String> {
    c2c_incoming::reference_key(text(v, key, 96)?).ok_or_else(|| bad("请填写有效的支付账户流水号"))
}
fn positive_id(v: &Value, k: &str) -> Result<i64> {
    text(v, k, 20)?
        .parse::<i64>()
        .ok()
        .filter(|x| *x > 0)
        .ok_or_else(|| bad("请选择本案的凭证图片"))
}
fn time(v: &Value, k: &str, min: i64) -> Result<i64> {
    v[k].as_i64()
        .filter(|n| (min..=now()).contains(n))
        .ok_or_else(|| bad("账单时间超出本单可核验范围"))
}
pub(crate) async fn own_evidence(
    c: &mut SqliteConnection,
    seq: i64,
    uid: &str,
    id: i64,
) -> Result<()> {
    let ok: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM c2c_evidence WHERE seq=? AND review_seq=? AND sender=?)",
    )
    .bind(id)
    .bind(seq)
    .bind(uid)
    .fetch_one(c)
    .await?;
    ensure(ok, "请选择本人已上传到本案的凭证")
}
async fn latest(c: &mut SqliteConnection, seq: i64) -> Result<Option<SqliteRow>> {
    Ok(
        sqlx::query("SELECT * FROM c2c_fiat_refunds WHERE review=? ORDER BY revision DESC LIMIT 1")
            .bind(seq)
            .fetch_optional(c)
            .await?,
    )
}
pub async fn in_progress(c: &mut SqliteConnection, order: &str) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_fiat_refunds WHERE order_id=? AND state IN('reported','contested','confirmed'))").bind(order).fetch_one(c).await?)
}
async fn original(c: &mut SqliteConnection, order: &str) -> Result<Option<SqliteRow>> {
    Ok(sqlx::query("SELECT revision,reference,amount,received FROM c2c_incoming WHERE order_id=? AND voided_ms IS NULL")
        .bind(order).fetch_optional(c).await?)
}
fn check_row(row: &SqliteRow) -> Value {
    json!({"revision":row.get::<i64,_>("revision"),"state":row.get::<&str,_>("state")})
}
fn mode(r: &SqliteRow) -> Option<&'static str> {
    if r.get::<Option<&str>, _>("channel").is_some()
        || c2c_incoming::channel(r.get("method")).is_none()
    {
        return None;
    }
    if r.get::<&str, _>("phase") == "after_sale" {
        return Some(if r.get::<&str, _>("order_state") == "filled" {
            "excess"
        } else {
            "full"
        });
    }
    (r.get::<&str, _>("origin_state") == "paid" || r.get::<bool, _>("previous_payment"))
        .then_some("full")
}
async fn start(
    c: &mut SqliteConnection,
    r: &SqliteRow,
    u: &User,
    v: &Value,
    revision: i64,
) -> Result<i64> {
    let order = r.get::<&str, _>("order_id");
    let review = r.get::<i64, _>("seq");
    let rail =
        c2c_incoming::channel(r.get("method")).ok_or_else(|| bad("本单没有约定单一支付通道"))?;
    let purpose = mode(r).ok_or_else(|| bad("请在已付款托管申诉或已结束订单售后中核对退款"))?;
    ensure(!in_progress(c, order).await?, "本订单另有退款正在核对")?;
    ensure(
        v["channel"] == rail && v["originalRoute"] == true,
        "请核实已通过本单原支付通道退回原付款账户",
    )?;
    let paid = reference(v, "paidReference")?;
    let sent = reference(v, "sentReference")?;
    let paid_amount = settlement_amount(v, "paidAmount")?;
    let amount = settlement_amount(v, "amount")?;
    let incoming = original(c, order).await?;
    let pair = crate::c2c_shortfalls::pair(c, order).await?;
    let basis = v["basis"].as_str().unwrap_or("original");
    let purpose = if let Some(p) = &pair {
        ensure(
            v["shortfallSource"] == crate::c2c_shortfalls::pair_check(p),
            "请重新核对已收首次款及补款的版本",
        )?;
        let first = p.get::<&str, _>("original_ref");
        let last = p.get::<&str, _>("supplement_ref");
        let full = p.get::<i64, _>("original") + p.get::<i64, _>("supplement");
        let combined = basis == "combined"
            && purpose == "full"
            && r.get::<&str, _>("phase") == "escrow"
            && paid == first
            && paid_amount == full;
        let duplicate = basis == "additional"
            && r.get::<&str, _>("phase") == "after_sale"
            && matches!(r.get::<&str, _>("order_state"), "filled" | "refunded")
            && paid != first
            && paid != last;
        ensure(
            combined || duplicate,
            "请核对两笔已收款的原路合计退款，或使用独立的售后多付流水",
        )?;
        ensure(sent != first && sent != last, "退款汇出应使用另一笔流水")?;
        // Both cases return the entire amount of the declared source. The
        // immutable link distinguishes a paired return from a third transfer.
        sqlx::query("INSERT INTO c2c_shortfall_refund_sources(review,revision,source_review,source_revision,kind) VALUES(?,?,?,?,?)")
            .bind(review).bind(revision).bind(p.get::<i64,_>("review")).bind(p.get::<i64,_>("revision")).bind(basis).execute(&mut *c).await?;
        "full"
    } else if basis == "additional" {
        let excess_settled:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_overpayments x JOIN c2c_reviews r ON r.seq=x.review WHERE x.order_id=? AND r.state='closed')").bind(order).fetch_one(&mut *c).await?;
        ensure(
            purpose == "excess"
                && incoming.as_ref().is_some_and(|x| {
                    x.get::<&str, _>("reference") != paid
                        && (x.get::<i64, _>("amount") == r.get::<i64, _>("fiat") || excess_settled)
                }),
            "单独的一笔多付须有本单原收款记录和不同的多付流水",
        )?;
        "additional"
    } else {
        ensure(
            basis == "original" && v["shortfallSource"].is_null(),
            "退款依据无效",
        )?;
        purpose
    };
    let first_at =
        crate::c2c_shortfalls::refundable(c, review, order, purpose, &paid, paid_amount).await?;
    let due = if purpose == "excess" {
        let bound:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_excess_bond_claims b JOIN merchant_claims m ON m.id=b.claim JOIN c2c_overpayments x ON x.review=b.review WHERE x.order_id=? AND b.accepted_ms IS NOT NULL AND m.state IN('pending','approved'))")
            .bind(order).fetch_one(&mut *c).await?;
        ensure(
            !bound,
            "买方已确认此差额的 USDT 赔付方案，请查看本单保证金复核状态",
        )?;
        paid_amount - r.get::<i64, _>("fiat")
    } else {
        paid_amount
    };
    ensure(
        amount == due,
        if purpose == "excess" {
            "已成交订单只核对实收超过订单总额的差额"
        } else {
            "退款须覆盖本笔实际收到的全部人民币"
        },
    )?;
    if let Some(source) = &incoming
        && pair.is_none()
        && purpose != "additional"
    {
        ensure(
            paid == source.get::<&str, _>("reference")
                && paid_amount == source.get::<i64, _>("amount"),
            "原收款须与卖方已登记的到账记录一致",
        )?;
    }
    let min = incoming
        .as_ref()
        .map_or(r.get::<i64, _>("order_created"), |x| x.get("received"));
    ensure(paid != sent, "原收款和退款汇出须分别填写两笔交易的流水号")?;
    let min = min
        .max(first_at.unwrap_or(0))
        .max(pair.as_ref().map_or(0, |p| p.get("received")));
    let sent_at = time(v, "sentAt", min)?;
    let proof = positive_id(v, "evidence")?;
    own_evidence(c, review, &u.id, proof).await?;
    if let Some(p) = &pair {
        let fresh:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM c2c_evidence a JOIN c2c_evidence b ON a.digest=b.digest WHERE a.seq=? AND b.seq IN(?,?))").bind(proof).bind(p.get::<i64,_>("first_image")).bind(p.get::<i64,_>("last_image")).fetch_one(&mut *c).await?;
        ensure(fresh, "请使用本次原路退款的独立汇出凭证")?;
    }
    let used:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_fiat_refunds WHERE seller=?1 AND channel=?2 AND state NOT IN('withdrawn','dismissed') AND (paid_ref IN(?3,?4) OR sent_ref IN(?3,?4)))
        OR EXISTS(SELECT 1 FROM c2c_shortfall_credits e WHERE e.actor=?1 AND e.channel=?2 AND e.reference=?3 AND e.order_id<>?5) OR EXISTS(SELECT 1 FROM c2c_incoming WHERE seller=?1 AND channel=?2 AND reference=?3 AND order_id<>?5 AND (voided_ms IS NULL OR void_reason='reversed'))
        OR EXISTS(SELECT 1 FROM c2c_incoming WHERE seller=?1 AND channel=?2 AND reference=?3 AND void_reason='reversed')
        OR EXISTS(SELECT 1 FROM c2c_incoming WHERE seller=?1 AND channel=?2 AND reference=?4 AND (voided_ms IS NULL OR void_reason='reversed'))
        OR EXISTS(SELECT 1 FROM c2c_shortfall_credits e WHERE e.actor=?1 AND e.channel=?2 AND e.reference=?4)")
        .bind(&u.id).bind(rail).bind(&paid).bind(&sent).bind(order).fetch_one(&mut *c).await?;
    ensure(!used, "原收款或退款流水已关联其他核对记录或已冲正")?;
    let id=sqlx::query_scalar("INSERT INTO c2c_fiat_refunds(review,revision,order_id,seller,buyer,channel,purpose,paid_ref,sent_ref,paid_amount,amount,sent_at,evidence,incoming_revision,state) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,'reported') RETURNING seq")
        .bind(review).bind(revision).bind(order).bind(&u.id).bind(r.get::<&str,_>("buyer")).bind(rail).bind(purpose)
        .bind(paid).bind(sent).bind(paid_amount).bind(amount).bind(sent_at).bind(proof).bind(incoming.filter(|_|pair.is_none()).map(|x|x.get::<i64,_>("revision")))
        .fetch_one(c).await?;
    Ok(id)
}

pub async fn change(
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    nonce: &str,
    action: &str,
) -> Result<Value> {
    let seq = c2c_reviews::sequence(v)?;
    let r = c2c_reviews::accessible(c, u, seq).await?;
    let order = text(v, "id", 36)?;
    let actor = match action {
        "report" | "withdraw" => r.get::<&str, _>("seller") == u.id,
        "contest" | "confirm" => r.get::<&str, _>("buyer") == u.id,
        "dismiss" => {
            u.admin()?;
            u.id != r.get::<&str, _>("buyer") && u.id != r.get::<&str, _>("seller")
        }
        _ => false,
    };
    ensure(
        actor && order == r.get::<&str, _>("order_id"),
        "此操作与订单当事人或复核权限不符",
    )?;
    ensure(
        r.get::<&str, _>("state") == "open" && mode(&r).is_some(),
        "本轮线下退款核对未开放或已经结束",
    )?;
    let prior = latest(c, seq).await?;
    let revision = prior.as_ref().map_or(0, |x| x.get::<i64, _>("revision"));
    let expected = prior
        .as_ref()
        .map(check_row)
        .unwrap_or_else(|| json!({"revision":0,"state":"none"}));
    if v["expected"] != expected {
        return Err(conflict("退款凭证已更新，请按最新版本核对"));
    }
    let mut receive = None;
    let mut received_at = None;
    let mut proof = None;
    let mut channel = None;
    let mut reason = None;
    let id = if action == "report" {
        start(
            c,
            &r,
            u,
            v,
            revision
                .checked_add(1)
                .ok_or_else(|| bad("退款版本超出范围"))?,
        )
        .await?
    } else {
        let x = prior
            .as_ref()
            .ok_or_else(|| bad("没有待核对的卖方退款凭证"))?;
        let state = x.get::<&str, _>("state");
        ensure(
            matches!(state, "reported" | "contested"),
            "这个版本已经结束",
        )?;
        if action == "confirm" {
            ensure(
                v["checked"] == true
                    && v["channel"] == x.get::<&str, _>("channel")
                    && settlement_amount(v, "amount")? == x.get::<i64, _>("amount"),
                "请在原付款账户核实相同通道和金额的实际到账",
            )?;
            let key = reference(v, "receivedReference")?;
            let rail = x.get::<&str, _>("channel");
            let used:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_fiat_refund_events WHERE actor=? AND channel=? AND received_ref=? AND action='confirm')")
                .bind(&u.id).bind(rail).bind(&key).fetch_one(&mut *c).await?;
            ensure(!used, "这笔买方退款入账已关联其他订单")?;
            receive = Some(key);
            channel = Some(rail.to_owned());
            received_at = Some(time(v, "receivedAt", x.get("sent_at"))?);
            let e = positive_id(v, "evidence")?;
            own_evidence(c, seq, &u.id, e).await?;
            let independent:bool=sqlx::query_scalar("SELECT b.digest<>s.digest FROM c2c_evidence b JOIN c2c_evidence s ON s.seq=? WHERE b.seq=?")
                .bind(x.get::<i64,_>("evidence")).bind(e).fetch_one(&mut *c).await?;
            ensure(independent, "请提交原付款账户自己的退款入账凭证")?;
            proof = Some(e);
        } else {
            ensure(
                action != "contest" || state == "reported",
                "买方已经提出异议",
            )?;
            reason = Some(text(v, "reason", 500)?);
        }
        x.get("seq")
    };
    let event:i64=sqlx::query_scalar("INSERT INTO c2c_fiat_refund_events(refund,action,actor,nonce,at_ms,reason,channel,received_ref,received_at,evidence) VALUES(?,?,?,?,?,?,?,?,?,?) RETURNING seq")
        .bind(id).bind(action).bind(&u.id).bind(nonce).bind(now_ms()).bind(reason).bind(channel).bind(receive).bind(received_at).bind(proof).fetch_one(&mut *c).await?;
    let note = match action {
        "report" => "卖方已提交原路退款凭证，等待买方核实实际到账。",
        "confirm" => "买方已核实原付款账户收到退款，等待案件处理。",
        "contest" => "买方对本次人民币退款提出异议，请接待人员核实。",
        "withdraw" => "卖方撤回本版退款登记，历史凭证已保留。",
        _ => "管理员已驳回本版退款凭证，案件继续核验。",
    };
    c2c_reviews::announce(c, seq, &u.id, note).await?;
    let sql = format!("{} WHERE e.seq=?", audit::EVENT);
    let row = sqlx::query(&sql).bind(event).fetch_one(c).await?;
    Ok(audit::ack(&row))
}

// Staff confirmations and dual-control proposals name exactly the evidence that was reviewed.
pub async fn decision(
    c: &mut SqliteConnection,
    order: &str,
    review: i64,
    step: &str,
    seen: &Value,
) -> Result<Option<(i64, String)>> {
    let r = latest(c, review).await?;
    if seen != &r.as_ref().map(check_row).unwrap_or(Value::Null) {
        return Err(conflict("请核对本案当前退款版本及买方回应后重新提交"));
    }
    let excess: Option<i64> =
        sqlx::query_scalar("SELECT excess FROM c2c_overpayments WHERE review=?")
            .bind(review)
            .fetch_optional(&mut *c)
            .await?;
    if let Some(due) = excess {
        if step == "bond_only" {
            ensure(
                r.as_ref()
                    .is_none_or(|f| matches!(f.get::<&str, _>("state"), "withdrawn" | "dismissed")),
                "本单人民币退款已有凭证待核对或已经到账",
            )?;
        } else {
            ensure(
                r.as_ref().is_some_and(|f| {
                    f.get::<&str, _>("purpose") == "excess"
                        && f.get::<i64, _>("amount") == due
                        && f.get::<&str, _>("state") == "confirmed"
                }),
                "本单多付款须由卖方原路退回，并由买方核实实收差额后结案",
            )?;
        }
    }
    if let Some(x) = &r {
        let state = x.get::<&str, _>("state");
        ensure(
            !matches!(state, "reported" | "contested"),
            "退款仍在核对，请等待买方确认或由管理员核验异议",
        )?;
        ensure(
            state != "confirmed" || step != "resolve_release",
            "买方已确认原路退款，不能再向买方放币",
        )?;
    }
    if step == "resolve_refund"
        && r.as_ref()
            .is_none_or(|x| x.get::<&str, _>("state") != "confirmed")
    {
        ensure(
            original(c, order).await?.is_none(),
            "卖方已确认收款，退回托管币前须核实原路退款及买方实收凭证",
        )?;
    }
    Ok(r.map(|x| (x.get("seq"), x.get("state"))))
}
pub async fn finish(
    c: &mut SqliteConnection,
    review: i64,
    actor: &str,
    result: &str,
) -> Result<()> {
    let active=sqlx::query("SELECT f.seq,f.state,f.order_id,r.phase FROM c2c_fiat_refunds f JOIN c2c_reviews r ON r.seq=f.review WHERE f.review=? AND f.state IN('reported','contested','confirmed')").bind(review).fetch_optional(&mut *c).await?;
    let Some(r) = active else { return Ok(()) };
    ensure(
        r.get::<&str, _>("state") == "confirmed",
        "人民币退款尚在核对，案件不能结案或撤回",
    )?;
    let settlement = if r.get::<&str, _>("phase") == "escrow" {
        ensure(
            result == "resolve_refund",
            "已确认人民币退款，须由工作人员退回托管币",
        )?;
        Some(sqlx::query_scalar::<_,i64>("SELECT seq FROM c2c_order_events WHERE order_id=? AND state='refunded' AND action='resolve_refund' ORDER BY seq DESC LIMIT 1").bind(r.get::<&str,_>("order_id")).fetch_one(&mut *c).await?)
    } else {
        None
    };
    sqlx::query("INSERT INTO c2c_fiat_refund_events(refund,action,actor,at_ms,settlement_event) VALUES(?,'apply',?,?,?)")
        .bind(r.get::<i64,_>("seq")).bind(actor).bind(now_ms()).bind(settlement).execute(c).await?;
    Ok(())
}
