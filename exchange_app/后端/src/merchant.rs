use crate::{c2c_reviews, core::*, p2p};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

pub const WALLET: &str = "merchant_bond";

pub(crate) async fn open_orders(c: &mut SqliteConnection, uid: &str) -> Result<i64> {
    // Start at this account's open orders, including archived ad editions.
    Ok(sqlx::query_scalar("SELECT
      (SELECT COUNT(*) FROM p2p_orders o CROSS JOIN ads a ON a.id=o.ad WHERE o.buyer=?1 AND o.state IN ('pending','paid','disputed') AND a.owner=?1)
      +(SELECT COUNT(*) FROM p2p_orders o CROSS JOIN ads a ON a.id=o.ad WHERE o.seller=?1 AND o.state IN ('pending','paid','disputed') AND a.owner=?1)")
      .bind(uid).fetch_one(c).await?)
}

pub async fn summary(c: &mut SqliteConnection, uid: &str) -> Result<Value> {
    let fast = crate::c2c_fast::reserved(c, uid).await?;
    let cleanup = crate::c2c_ad_cleanup::pending(c, uid).await?;
    let orders = open_orders(c, uid).await?;
    let cases = crate::merchant_exits::after_sales(c, uid).await?;
    let exit = crate::merchant_exits::latest(c, uid).await?;
    let exiting = exit.as_ref().is_some_and(|r| r["status"] != "done");
    let (required, posted, reserved): (i64,i64,i64) = sqlx::query_as(
        "SELECT COALESCE((SELECT required FROM merchant_terms WHERE uid=?1),0),
         COALESCE((SELECT held FROM wallets WHERE uid=?1 AND wallet='merchant_bond' AND asset='USDT'),0),
         (SELECT COALESCE(SUM(amount),0) FROM merchant_claims WHERE merchant=?1 AND state='pending')")
        .bind(uid).fetch_one(c).await?;
    Ok(
        json!({"required":fmt(required),"posted":fmt(posted),"reserved":fmt(reserved),"openOrders":orders,"openAfterSales":cases,"exit":exit,"adCleanupPending":cleanup,
        "fastHeld":fmt(fast),"shortfall":fmt((required-posted).max(0)),"eligible":!exiting && !cleanup && required>0 && posted>=required && reserved==0}),
    )
}

pub async fn review(c: &mut SqliteConnection, admin: &User, target: &str, v: &Value) -> Result<()> {
    let decision = choice(v, "decision", &["approved", "rejected"])?;
    let (status, frozen, banned, has_terms): (String,bool,bool,bool)=sqlx::query_as(
        "SELECT merchant,frozen,banned,EXISTS(SELECT 1 FROM merchant_terms WHERE uid=users.id) FROM users WHERE id=?")
        .bind(target).fetch_one(&mut *c).await?;
    let legacy =
        status == "approved" && !has_terms && decision == "approved" && v.get("required").is_some();
    ensure(status == "pending" || legacy, "商家申请状态已变化")?;
    if decision == "approved" {
        ensure(!frozen && !banned, "受限账户暂不能通过商家审核")?;
        // Earlier staff clients can approve an application without quoting a bond.
        // A positive quote and a separately confirmed funding transaction gate all new business.
        if v.get("required").is_some() {
            let amount = number(v, "required")?;
            ensure(amount % 100 == 0, "USDT 保证金最多六位小数")?;
            sqlx::query(
                "INSERT INTO merchant_terms(uid,required,reviewer,updated) VALUES(?,?,?,?)",
            )
            .bind(target)
            .bind(amount)
            .bind(&admin.id)
            .bind(now())
            .execute(&mut *c)
            .await?;
        }
    }
    sqlx::query("UPDATE users SET merchant=? WHERE id=?")
        .bind(decision)
        .bind(target)
        .execute(c)
        .await?;
    Ok(())
}

pub async fn pledge(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    u.active()?;
    ensure(
        u.role == "customer" && u.merchant == "approved",
        "请先通过商家审核",
    )?;
    let required = sqlx::query_scalar::<_, i64>("SELECT required FROM merchant_terms WHERE uid=?")
        .bind(&u.id)
        .fetch_optional(&mut *c)
        .await?
        .ok_or_else(|| bad("请先由管理员核定保证金额度"))?;
    let posted = balance(c, &u.id, WALLET, "USDT").await?.1;
    let amount = number(v, "quantity")?;
    if v["kind"] == "merchant_bond_topup" {
        crate::auth::protection::allow_outbound(c, &u.id).await?;
        if v.get("forOrder").is_some() {
            crate::c2c_fast::check_topup(c, u, v).await?;
        }
        ensure(
            v["expectedPosted"] == fmt(posted) && v["expectedRequired"] == fmt(required),
            "实缴保证金或审核额度已变化，请重新确认",
        )?;
        ensure(
            amount % 100 == 0 && posted <= MAX_FIXED - amount,
            "追加金额最多六位小数且不能超过余额上限",
        )?;
        let exiting: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_merchant_exits WHERE owner=?1 AND state<>'done') OR EXISTS(SELECT 1 FROM c2c_ad_cleanup WHERE owner=?1)")
            .bind(&u.id).fetch_one(&mut *c).await?;
        ensure(!exiting, "商家退出或广告清理期间不能追加保证金")?;
    } else {
        ensure(required - posted == amount, "应缴额度已变化，请刷新后确认")?;
    }
    let reference = id();
    change(
        c,
        &u.id,
        "funding",
        "USDT",
        (-amount, 0),
        &reference,
        "U 商缴纳履约保证金",
    )
    .await?;
    change(
        c,
        &u.id,
        WALLET,
        "USDT",
        (0, amount),
        &reference,
        "U 商保证金锁定",
    )
    .await?;
    let mut result = json!({"posted":fmt(posted+amount),"reference":reference});
    if let Some(order) = v["forOrder"]["order"].as_str() {
        result["order"] = json!(order);
        result["quantity"] = json!(fmt(amount));
        audit(
            c,
            &u.id,
            "merchant_bond_topup",
            order,
            &format!(
                "本单自助追加 {} USDT，保证金流水 {}",
                fmt(amount),
                reference
            ),
        )
        .await?;
    }
    Ok(result)
}

pub async fn ensure_bonded(c: &mut SqliteConnection, uid: &str) -> Result<()> {
    let ok: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM bonded_merchants b WHERE b.id=? AND NOT EXISTS(SELECT 1 FROM c2c_ad_cleanup j WHERE j.owner=b.id))")
            .bind(uid)
            .fetch_one(c)
            .await?;
    ensure(ok, "商家须通过审核并足额缴纳保证金后方可接新单")
}

pub async fn propose(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    if !u.staff() {
        return Err(denied("需要工单接待权限"));
    }
    let order = text(v, "order", 64)?;
    let reason = text(v, "reason", 500)?;
    let disposition = choice(
        v,
        "disposition",
        &["resolve_refund", "resolve_release", "bond_only"],
    )?;
    let quantity = if v["quantity"].as_str() == Some("0") {
        0
    } else {
        number(v, "quantity")?
    };
    let r=sqlx::query("SELECT o.quantity,o.state,a.owner,CASE WHEN a.owner=o.buyer THEN o.seller ELSE o.buyer END claimant,
        review.seq AS review_seq,review.phase,review.restricted_at FROM p2p_orders o JOIN ads a ON a.id=o.ad JOIN c2c_reviews review ON review.order_id=o.id AND review.state='open' WHERE o.id=?")
        .bind(order).fetch_one(&mut *c).await?;
    let seq: i64 = r.get("review_seq");
    if r.get::<&str, _>("phase") == "escrow" {
        crate::c2c_appeals::check_case(c, order, seq, v).await?;
    } else if let Some(provided) = v.get("review") {
        ensure(
            provided
                .as_str()
                .is_some_and(|n| n.parse::<i64>() == Ok(seq)),
            "复核案件已更新",
        )?;
    }
    let after = r.get::<&str, _>("phase") == "after_sale";
    ensure(
        (disposition == "bond_only") == after && (after || r.get::<&str, _>("state") == "disputed"),
        "结算方式与原订单状态不符",
    )?;
    ensure(
        quantity > 0 || (!after && r.get::<Option<i64>, _>("restricted_at").is_some()),
        "此方案须指定保证金赔付数量",
    )?;
    ensure(
        c2c_reviews::assigned(c, seq, &u.id).await?,
        "请由该案件当前的接待人员提交核验意见",
    )?;
    let reviewer: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM users WHERE role='admin' AND frozen=0 AND banned=0 AND id<>?)",
    )
    .bind(&u.id)
    .fetch_one(&mut *c)
    .await?;
    ensure(
        reviewer,
        "需要独立的管理员复核，可将会话交回队列由客服提出赔付",
    )?;
    let merchant = r.get::<&str, _>("owner");
    let beneficiary = r.get::<&str, _>("claimant");
    ensure(
        u.id != merchant && u.id != beneficiary,
        "订单当事人不能提议赔付",
    )?;
    let posted = balance(c, merchant, WALLET, "USDT").await?.1;
    let (liens, reserved) = crate::c2c_fast::unrelated_reserves(c, merchant, Some(seq)).await?;
    ensure(
        quantity % 100 == 0
            && quantity <= r.get::<i64, _>("quantity")
            && i128::from(quantity) + i128::from(reserved) + i128::from(liens)
                <= i128::from(posted),
        "赔付额须在本订单数量及可用保证金范围内，最多六位小数",
    )?;
    ensure(!has_pending(c, order).await?, "该订单已有待复核赔付")?;
    if quantity > 0 {
        let compensated:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM merchant_claims WHERE order_id=? AND state='approved' AND amount>0)").bind(order).fetch_one(&mut *c).await?;
        ensure(!compensated, "此订单已经完成保证金赔付")?;
    }
    let refund =
        crate::c2c_refunds::decision(c, order, seq, disposition, &v["refundCheck"]).await?;
    let short =
        crate::c2c_shortfalls::disposition(c, seq, disposition, &v["shortfallCheck"], quantity)
            .await?;
    let claim = id();
    if disposition == "bond_only" {
        crate::c2c_excess_bonds::propose(c, &claim, seq, quantity).await?;
    }
    sqlx::query("INSERT INTO merchant_claims(id,order_id,merchant,beneficiary,amount,disposition,proposed_by,reason,created,review_seq)
        VALUES(?,?,?,?,?,?,?,?,?,?)").bind(&claim).bind(order).bind(merchant).bind(beneficiary).bind(quantity)
        .bind(disposition).bind(&u.id).bind(reason).bind(now()).bind(seq).execute(&mut *c).await?;
    if let Some(rev) = short {
        sqlx::query("INSERT INTO c2c_shortfall_claims(claim,review,revision) VALUES(?,?,?)")
            .bind(&claim)
            .bind(seq)
            .bind(rev)
            .execute(&mut *c)
            .await?;
    }
    if let Some((declaration, state)) = refund {
        sqlx::query("INSERT INTO c2c_fiat_refund_claims(claim,refund,state) VALUES(?,?,?)")
            .bind(&claim)
            .bind(declaration)
            .bind(state)
            .execute(&mut *c)
            .await?;
    }
    audit(c, &u.id, "bond_propose", order, reason).await?;
    Ok(json!({"id":claim,"amount":fmt(quantity)}))
}
pub async fn has_pending(c: &mut SqliteConnection, order: &str) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM merchant_claims WHERE order_id=? AND state='pending')",
    )
    .bind(order)
    .fetch_one(c)
    .await?)
}
pub async fn case_details(c: &mut SqliteConnection, ticket: &str) -> Result<Option<Value>> {
    Ok(sqlx::query("SELECT o.id,o.state,o.quantity,o.fiat,o.method,CAST(rr.review_seq AS TEXT) review_id,rev.phase review_phase,rev.state review_state,(rev.restricted_at IS NOT NULL) review_restricted,r.reference payment_reference,r.paid payment_time,r.refund_ref,u.nick merchant_name,b.nick beneficiary_name,
        COALESCE(w.held,0) bond_posted,
        mc.id claim_id,CASE WHEN mc.state='rejected' AND mc.reviewed_by=mc.proposed_by THEN 'withdrawn' ELSE mc.state END claim_state,mc.amount claim_amount,mc.proposed_by
        FROM tickets t LEFT JOIN c2c_review_rooms rr ON rr.ticket=t.id LEFT JOIN c2c_reviews rev ON rev.seq=rr.review_seq JOIN p2p_orders o ON o.id=t.linked JOIN ads a ON a.id=o.ad JOIN users u ON u.id=a.owner LEFT JOIN sandbox_receipts r ON r.order_id=o.id
        JOIN users b ON b.id=CASE WHEN o.buyer=a.owner THEN o.seller ELSE o.buyer END
        LEFT JOIN wallets w ON w.uid=a.owner AND w.wallet='merchant_bond' AND w.asset='USDT'
        LEFT JOIN merchant_claims mc ON mc.id=(SELECT id FROM merchant_claims WHERE order_id=o.id AND (rr.review_seq IS NULL OR review_seq=rr.review_seq) ORDER BY created DESC,rowid DESC LIMIT 1)
        WHERE t.id=?").bind(ticket).fetch_optional(c).await?.map(|r|{ let mut value=row(r);crate::c2c_market::redact_order_method(&mut value);value }))
}

pub async fn withdraw_proposal(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    if !u.staff() {
        return Err(denied("需要接待权限"));
    }
    let claim = text(v, "id", 64)?;
    let reason = text(v, "reason", 500)?;
    let order:Option<String> =sqlx::query_scalar("UPDATE merchant_claims SET state='rejected',reviewed_by=?,review_reason=?,reviewed=? WHERE id=? AND proposed_by=? AND state='pending' RETURNING order_id")
        .bind(&u.id).bind(reason).bind(now()).bind(claim).bind(&u.id).fetch_optional(&mut *c).await?;
    let order = order.ok_or_else(|| bad("仅可撤回本人待复核的赔付方案"))?;
    audit(c, &u.id, "bond_withdraw", &order, reason).await?;
    let seq: i64 = sqlx::query_scalar("SELECT review_seq FROM merchant_claims WHERE id=?")
        .bind(claim)
        .fetch_one(&mut *c)
        .await?;
    c2c_reviews::announce(c, seq, &u.id, "提议人已撤回方案，案件继续核验。").await?;
    Ok(json!({"id":claim,"state":"withdrawn"}))
}
pub async fn decide(c: &mut SqliteConnection, admin: &User, v: &Value) -> Result<Value> {
    admin.admin()?;
    let claim = text(v, "id", 64)?;
    let decision = choice(v, "decision", &["approved", "rejected"])?;
    let reason = text(v, "reason", 500)?;
    let r = sqlx::query("SELECT * FROM merchant_claims WHERE id=?")
        .bind(claim)
        .fetch_one(&mut *c)
        .await?;
    ensure(r.get::<&str, _>("state") == "pending", "赔付申请已处理")?;
    ensure(
        r.get::<&str, _>("proposed_by") != admin.id,
        "请由另一位管理员复核",
    )?;
    let order = r.get::<&str, _>("order_id");
    ensure(
        admin.id != r.get::<&str, _>("merchant") && admin.id != r.get::<&str, _>("beneficiary"),
        "订单当事人不能复核赔付",
    )?;
    if decision == "approved" {
        crate::c2c_excess_bonds::allow_approval(c, claim).await?;
    }
    sqlx::query(
        "UPDATE merchant_claims SET state=?,reviewed_by=?,review_reason=?,reviewed=? WHERE id=?",
    )
    .bind(decision)
    .bind(&admin.id)
    .bind(reason)
    .bind(now())
    .bind(claim)
    .execute(&mut *c)
    .await?;
    let seq: i64 = r.get("review_seq");
    let disposition = r.get::<&str, _>("disposition");
    let amount: i64 = r.get("amount");
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM c2c_reviews WHERE seq=? AND order_id=? AND state='open')",
    )
    .bind(seq)
    .bind(order)
    .fetch_one(&mut *c)
    .await?;
    ensure(current, "关联复核状态已变化")?;
    if decision == "approved" {
        let short =
            crate::c2c_shortfalls::disposition(c, seq, disposition, &v["shortfallCheck"], amount)
                .await?;
        let pinned: Option<i64> = sqlx::query_scalar(
            "SELECT revision FROM c2c_shortfall_claims WHERE claim=? AND review=?",
        )
        .bind(claim)
        .bind(seq)
        .fetch_optional(&mut *c)
        .await?;
        ensure(short == pinned, "提案后少付款资料发生变化，请重新提案")?;
        let current =
            crate::c2c_refunds::decision(c, order, seq, disposition, &v["refundCheck"]).await?;
        let bound: Option<(i64, String)> =
            sqlx::query_as("SELECT refund,state FROM c2c_fiat_refund_claims WHERE claim=?")
                .bind(claim)
                .fetch_optional(&mut *c)
                .await?;
        if current != bound {
            return Err(Error(
                axum::http::StatusCode::CONFLICT,
                "提案后的退款资料已变更，请退回并由接待人员重新提出方案".into(),
            ));
        }
        if disposition != "bond_only" {
            p2p::step(
                c,
                admin,
                &json!({"id":order,"review":seq.to_string(),"step":disposition,"reason":reason,"refundCheck":v["refundCheck"],"shortfallCheck":v["shortfallCheck"]}),
            )
            .await?;
        }
        if amount > 0 {
            let merchant = r.get::<&str, _>("merchant");
            let (other_liens, other_claims) =
                crate::c2c_fast::unrelated_reserves(c, merchant, Some(seq)).await?;
            let posted = balance(c, merchant, WALLET, "USDT").await?.1;
            ensure(
                i128::from(amount) + i128::from(other_liens) + i128::from(other_claims)
                    <= i128::from(posted),
                "保证金已被其他订单占用，请重新核对赔付方案",
            )?;
            change(
                c,
                r.get("merchant"),
                WALLET,
                "USDT",
                (0, -amount),
                claim,
                "C2C 保证金赔付",
            )
            .await?;
            change(
                c,
                r.get("beneficiary"),
                "funding",
                "USDT",
                (amount, 0),
                claim,
                "C2C 商家保证金赔付到账",
            )
            .await?;
            let note = format!(
                "保证金赔付已复核，{} USDT 已记入交易对方的资金账户。",
                fmt(amount)
            );
            if disposition == "bond_only" {
                crate::c2c_shortfalls::authorize_close(
                    c,
                    seq,
                    &admin.id,
                    "bond_paid",
                    &v["shortfallCheck"],
                )
                .await?;
                c2c_reviews::finish(c, seq, &admin.id, "bond_paid", &note).await?;
            } else {
                c2c_reviews::announce(c, seq, &admin.id, &note).await?;
            }
        }
    } else {
        c2c_reviews::announce(c, seq, &admin.id, "方案已退回，案件继续核验。").await?;
    }
    audit(
        c,
        &admin.id,
        if decision == "approved" {
            "bond_approved"
        } else {
            "bond_rejected"
        },
        order,
        reason,
    )
    .await?;
    Ok(json!({"id":claim,"state":decision,"order":order}))
}
