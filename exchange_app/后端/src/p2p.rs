use crate::{c2c_reviews, core::*, merchant, sandbox};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

pub(super) fn fiat_amount(quantity: i64, price: i64) -> Result<i64> {
    const CENT: i128 = 1_000_000;
    let divisor = i128::from(SCALE) * CENT;
    let cents = (i128::from(quantity) * i128::from(price) + divisor / 2) / divisor;
    i64::try_from(cents * CENT).map_err(|_| bad("人民币金额超出范围"))
}

// Floating ads can be repriced after checkout. Only pre-timeline fixed
// listings can use the price on the original, versioned advertisement.
pub(super) const BOOKED: &str = "SELECT o.id,o.seller,o.quantity,o.fiat,
 CASE WHEN e.seq IS NOT NULL THEN e.price
      WHEN f.ad IS NULL THEN a.price END booked
 FROM p2p_orders o LEFT JOIN ads a ON a.id=o.ad
 LEFT JOIN c2c_float_ads f ON f.ad=o.ad
 LEFT JOIN c2c_order_events e ON e.seq=(SELECT v.seq FROM c2c_order_events v
 WHERE v.order_id=o.id AND v.previous IS NULL AND v.state='pending' ORDER BY v.seq LIMIT 1)";

pub(super) fn exact_fiat(row: &sqlx::sqlite::SqliteRow) -> bool {
    let quantity = row.get::<i64, _>("quantity");
    let cash = row.get::<i64, _>("fiat");
    let price = row.get::<Option<i64>, _>("booked").unwrap_or(0);
    quantity > 0 && price > 0 && cash > 0 && fiat_amount(quantity, price).ok() == Some(cash)
}
pub(super) async fn verify_fiat(c: &mut SqliteConnection, order: &str) -> Result<()> {
    let row = sqlx::query(&format!("{BOOKED} WHERE o.id=?"))
        .bind(order)
        .fetch_one(c)
        .await?;
    ensure(
        exact_fiat(&row),
        "订单人民币金额与成交单价、数量不符，请联系平台复核",
    )
}

pub async fn apply(c: &mut SqliteConnection, u: &User) -> Result<Value> {
    u.active()?;
    ensure(
        u.role == "customer" && !matches!(u.merchant.as_str(), "pending" | "approved"),
        "当前状态无法重复申请",
    )?;
    let exiting: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM c2c_merchant_exits WHERE owner=? AND state<>'done')",
    )
    .bind(&u.id)
    .fetch_one(&mut *c)
    .await?;
    ensure(!exiting, "退保清算尚未完成，可在 U 商中心查看进度")?;
    sqlx::query("UPDATE users SET merchant='pending' WHERE id=?")
        .bind(&u.id)
        .execute(c)
        .await?;
    Ok(json!({"state":"pending"}))
}
pub(super) struct Receiving {
    pub instructions: String,
    pub saved: Option<crate::c2c_payees::settlement::Saved>,
}
pub(super) async fn receiving(
    c: &mut SqliteConnection,
    seller: &str,
    r: &sqlx::sqlite::SqliteRow,
    channel: Option<&str>,
    test_payments: bool,
    v: &Value,
) -> Result<Receiving> {
    let ad = r.get::<&str, _>("id");
    let selling = r.get::<&str, _>("side") == "sell";
    let saved =
        crate::c2c_payees::settlement::for_order(c, seller, ad, channel, selling, test_payments, v)
            .await?;
    let pay = if let Some(account) = &saved {
        account.instructions.clone()
    } else if test_payments {
        String::new()
    } else if selling {
        let specific: Option<String> =
            sqlx::query_scalar("SELECT details FROM c2c_ad_payment WHERE ad=? AND channel=?")
                .bind(ad)
                .bind(channel)
                .fetch_optional(&mut *c)
                .await?;
        specific.unwrap_or_else(|| r.get("payinfo"))
    } else {
        text(v, "payment", 360)?.to_owned()
    };
    Ok(Receiving {
        instructions: pay,
        saved,
    })
}

pub async fn order(
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    test_payments: bool,
    floating: Option<&crate::c2c_floating::Price>,
    reviewed_remarks: Option<(&str, &str)>,
) -> Result<Value> {
    u.active()?;
    ensure(u.role == "customer", "请选择顾客账户进行 C2C 交易")?;
    crate::c2c_cancellations::can_take(c, &u.id).await?;
    crate::c2c_taker_slots::available(c, &u.id).await?;
    let a = text(v, "ad", 64)?;
    let q = number(v, "quantity")?;
    ensure(q % 100 == 0, "USDT 最多六位小数")?;
    let r=sqlx::query("SELECT a.*,e.minutes,NULLIF(n.remarks,'') remarks,l.min_completed,l.max_completed FROM ads a LEFT JOIN c2c_ad_notes n ON n.ad=a.id LEFT JOIN c2c_ad_limits l ON l.ad=a.id JOIN c2c_ad_editions e ON e.ad=a.id AND e.state='online' JOIN users m ON m.id=a.owner WHERE a.id=? AND a.active=1 AND m.merchant='approved' AND m.frozen=0 AND m.banned=0").bind(a).fetch_one(&mut *c).await?;
    let owner: String = r.get("owner");
    crate::auth::protection::allow_outbound(c, &owner).await?;
    merchant::ensure_bonded(c, &owner).await?;
    ensure(owner != u.id, "不能与自己交易")?;
    crate::c2c_blocks::trading_revision(c, &u.id, &owner).await?;
    ensure(
        q >= r.get("minimum") && q <= r.get("maximum") && q <= r.get("remaining"),
        "广告额度或限额已变化",
    )?;
    crate::c2c_experience::check(c, &u.id, crate::c2c_experience::Limits::from_row(&r)).await?;
    let order = id();
    let remarks = r.get::<Option<&str>, _>("remarks");
    crate::c2c_ad_notes::approve(c, &order, a, &u.id, remarks, reviewed_remarks).await?;
    crate::c2c_business::book(c, &order, &owner).await?;
    let selling = r.get::<String, _>("side") == "sell";
    let (buyer, seller) = if selling {
        (&u.id, &owner)
    } else {
        (&owner, &u.id)
    };
    if seller == &u.id {
        crate::outbound::allow(c, seller, "USDT", q).await?;
    } else {
        ensure(
            crate::outbound::sale_cap(c, seller).await? >= q,
            "卖方可成交数量不足，请刷新报价",
        )?;
    }
    if let Some(expected) = v.get("expectedPrice") {
        ensure(
            expected.as_str().and_then(|s| fixed(s).ok()) == Some(r.get("price")),
            "报价已变化，请重新核对",
        )?;
    }
    let choices: Vec<String> =
        sqlx::query_scalar("SELECT channel FROM c2c_ad_channels WHERE ad=? ORDER BY channel")
            .bind(a)
            .fetch_all(&mut *c)
            .await?;
    let channel = if let Some(code) = v["channel"].as_str().filter(|s| !s.is_empty()) {
        ensure(
            choices.iter().any(|s| s == code),
            "该广告不支持所选支付方式",
        )?;
        Some(code)
    } else if test_payments || choices.len() > 1 {
        return Err(bad("请选择本单支付方式"));
    } else {
        choices.first().map(String::as_str)
    };
    let method = if let Some(code) = channel {
        sandbox::name(code)?
    } else {
        "转账"
    };
    let payment = receiving(c, seller, &r, channel, test_payments, v).await?;
    let booked_at = crate::c2c_floating::book(&mut *c, &order, a, r.get("price"), floating).await?;
    let cash = fiat_amount(q, r.get("price"))?;
    ensure(cash > 0, "金额过小")?;
    if !selling {
        change(
            c,
            seller,
            "funding",
            "USDT",
            (-q, q),
            &order,
            "C2C 卖方托管冻结",
        )
        .await?
    }
    sqlx::query("UPDATE ads SET remaining=remaining-? WHERE id=?")
        .bind(q)
        .bind(a)
        .execute(&mut *c)
        .await?;
    let created = booked_at.unwrap_or_else(now);
    sqlx::query("INSERT INTO p2p_orders VALUES(?,?,?,?,?,?,?,?,?,?,?)")
        .bind(&order)
        .bind(a)
        .bind(buyer)
        .bind(seller)
        .bind(q)
        .bind(cash)
        .bind(method)
        .bind(&payment.instructions)
        .bind("pending")
        .bind(created + 60 * r.get::<i64, _>("minutes"))
        .bind(created)
        .execute(&mut *c)
        .await?;
    if test_payments && let Some(code) = channel {
        sqlx::query("INSERT INTO sandbox_intents VALUES(?,?)")
            .bind(&order)
            .bind(code)
            .execute(&mut *c)
            .await?;
    }
    if let Some(account) = payment.saved {
        account.attach(c, &order).await?;
    }
    crate::c2c_receipts::note(c, &order, &u.id, "create", None).await?;
    let mut ack = json!({"id":order,"fiat":fmt(cash)});
    if let Some(value) = remarks {
        ack["remarks"] = json!(value);
    }
    if let Some(p) = floating {
        p.attach(&mut ack)
    }
    Ok(ack)
}
pub(crate) async fn cancel(
    c: &mut SqliteConnection,
    r: &sqlx::sqlite::SqliteRow,
    state: &str,
) -> Result<()> {
    if state != "refunded" {
        let paid: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sandbox_receipts WHERE order_id=? AND refunded IS NULL)",
        )
        .bind(r.get::<&str, _>("id"))
        .fetch_one(&mut *c)
        .await?;
        ensure(!paid, "本单已有付款回执，请核对托管款")?;
    }
    let ad: String = r.get("ad");
    let q: i64 = r.get("quantity");
    let id: String = r.get("id");
    let seller: String = r.get("seller");
    let (side, active): (String, bool) = sqlx::query_as("SELECT side,active AND NOT EXISTS(SELECT 1 FROM c2c_ad_cleanup j WHERE j.owner=ads.owner) FROM ads WHERE id=?")
        .bind(&ad)
        .fetch_one(&mut *c)
        .await?;
    if active {
        sqlx::query("UPDATE ads SET remaining=remaining+? WHERE id=?")
            .bind(q)
            .bind(&ad)
            .execute(&mut *c)
            .await?;
    }
    if !active || side == "buy" {
        change(c, &seller, "funding", "USDT", (q, -q), &id, "C2C 交易退回").await?
    }
    sqlx::query("UPDATE p2p_orders SET state=? WHERE id=?")
        .bind(state)
        .bind(&id)
        .execute(&mut *c)
        .await?;
    sqlx::query("UPDATE c2c_order_events SET settled_to=? WHERE seq=(SELECT MAX(seq) FROM c2c_order_events WHERE order_id=?)")
        .bind(if active && side=="sell" {"ad"} else {"seller"}).bind(id).execute(c).await?;
    Ok(())
}
pub(super) async fn pay_buyer(
    c: &mut SqliteConnection,
    order: &str,
    buyer: &str,
    seller: &str,
    qty: i64,
) -> Result<()> {
    verify_fiat(c, order).await?;
    change(c, seller, "funding", "USDT", (0, -qty), order, "C2C 已放币").await?;
    change(c, buyer, "funding", "USDT", (qty, 0), order, "C2C 买币到账").await?;
    Ok(())
}
pub async fn expire_worker(app: App) {
    loop {
        let mut backlog = false;
        for result in [
            crate::c2c_cancellations::expire(&app).await,
            crate::c2c_appeals::expire(&app).await,
            crate::c2c_fast::expire(&app).await,
        ] {
            match result {
                Ok(more) => backlog |= more,
                Err(e) => eprintln!("C2C 到期处理: {}", e.1),
            }
        }
        let delay = if backlog { 5 } else { 750 };
        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
    }
}
pub async fn step(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    ensure(v["step"] != "release", "请完成本单放币验证")?;
    advance(c, u, v).await
}
pub async fn release(
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    authorization: crate::c2c_release::Authorization,
) -> Result<Value> {
    ensure(
        v["step"] == "release" && authorization.matches(&u.id, text(v, "id", 64)?),
        "放币授权与本单不符",
    )?;
    let out = advance(c, u, v).await?;
    if let Some(revision) = authorization.incoming_revision {
        crate::c2c_incoming::mark_release(c, text(v, "id", 64)?, revision).await?;
    }
    Ok(out)
}
async fn advance(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    let id = text(v, "id", 64)?;
    let op = text(v, "step", 30)?;
    let r = sqlx::query("SELECT * FROM p2p_orders WHERE id=?")
        .bind(id)
        .fetch_one(&mut *c)
        .await?;
    let buyer: String = r.get("buyer");
    let seller: String = r.get("seller");
    let state: String = r.get("state");
    let qty: i64 = r.get("quantity");
    let staff = op.starts_with("resolve_");
    if staff {
        u.admin()?;
        ensure(state == "disputed", "仅可裁决申诉中的订单")?;
        let seq: i64 = sqlx::query_scalar(
            "SELECT seq FROM c2c_reviews WHERE order_id=? AND phase='escrow' AND state='open'",
        )
        .bind(id)
        .fetch_one(&mut *c)
        .await?;
        crate::c2c_appeals::check_case(c, id, seq, v).await?;
        crate::c2c_refunds::decision(c, id, seq, op, &v["refundCheck"]).await?;
        crate::c2c_shortfalls::authorize_close(c, seq, &u.id, op, &v["shortfallCheck"]).await?;
        ensure(
            !merchant::has_pending(c, id).await?,
            "请先复核该订单的保证金赔付申请",
        )?;
        let independent:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM c2c_reviews r WHERE r.order_id=?1 AND r.phase='escrow' AND r.state='open' AND r.restricted_at IS NOT NULL
          AND NOT EXISTS(SELECT 1 FROM merchant_claims m WHERE m.review_seq=r.seq AND m.state='approved' AND m.disposition=?2 AND m.reviewed_by=?3 AND m.proposed_by<>?3))")
            .bind(id).bind(op).bind(&u.id).fetch_one(&mut *c).await?;
        ensure(
            independent,
            "安全复核须由接待人员提出结算方案，再由另一位管理员复核",
        )?;
        audit(c, &u.id, op, id, text(v, "reason", 500)?).await?
    } else {
        ensure(u.id == seller || u.id == buyer, "没有此订单的操作权限")?;
    }
    let payer_reference = if op == "paid" && v.get("payerReference").is_some() {
        let reference = text(v, "payerReference", 96)?;
        ensure(
            !reference.chars().any(char::is_control),
            "付款流水号格式无效",
        )?;
        Some(reference)
    } else {
        None
    };
    if op == "appeal_chat" {
        ensure(state == "disputed", "当前订单未处于申诉中")?;
        let seq: i64 = sqlx::query_scalar(
            "SELECT seq FROM c2c_reviews WHERE order_id=? AND phase='escrow' AND state='open'",
        )
        .bind(id)
        .fetch_one(&mut *c)
        .await?;
        let ticket = c2c_reviews::room(c, seq, id, &u.id, &u.id, None).await?;
        return Ok(json!({"id":id,"ticket":ticket}));
    }
    sandbox::check_step(c, id, op, &buyer, &seller).await?;
    match op {
        "cancel" => return crate::c2c_cancellations::cancel(c, u, &r, v).await,
        "cancel_accept" | "cancel_withdraw" => {
            return crate::c2c_cancellations::decide(c, u, &r, v, op == "cancel_accept").await;
        }
        "resolve_refund" => cancel(c, &r, "refunded").await?,
        "paid" => {
            u.active()?;
            crate::c2c_cancellations::active_request(c, id).await?;
            ensure(
                state == "pending" && r.get::<i64, _>("deadline") > now() && u.id == buyer,
                "仅买方可在付款期限内标记付款",
            )?;
            verify_fiat(c, id).await?;
            sqlx::query("UPDATE p2p_orders SET state='paid' WHERE id=?")
                .bind(id)
                .execute(&mut *c)
                .await?;
        }
        "release" | "resolve_release" => {
            if !staff {
                u.active()?;
                ensure(u.id == seller && state == "paid", "请由卖方核实收款后放币")?
            }
            pay_buyer(c, id, &buyer, &seller, qty).await?;
            sqlx::query("UPDATE p2p_orders SET state='filled' WHERE id=?")
                .bind(id)
                .execute(&mut *c)
                .await?;
        }
        "dispute" => {
            ensure(
                state == "paid"
                    || (state == "pending"
                        && (crate::c2c_cancellations::active_request(c, id).await?
                            || r.get::<i64, _>("deadline") > now())),
                "订单已处理或付款期限已过",
            )?;
            let reason = text(v, "reason", 500)?;
            let issue = crate::c2c_appeals::issue(v, u.id == buyer, &state)?;
            let (seq, ticket) = crate::c2c_appeals::open(
                c,
                u,
                id,
                &state,
                if u.id == buyer { &seller } else { &buyer },
                issue,
                reason,
            )
            .await?;
            sqlx::query("UPDATE p2p_orders SET state='disputed' WHERE id=?")
                .bind(id)
                .execute(&mut *c)
                .await?;
            crate::c2c_receipts::note(c, id, &u.id, "dispute", None).await?;
            return Ok(json!({"id":id,"ticket":ticket,"review":seq.to_string()}));
        }
        _ => return Err(bad("未知订单操作")),
    }
    crate::c2c_receipts::note(c, id, &u.id, op, payer_reference).await?;
    if staff {
        let seq: i64 = sqlx::query_scalar(
            "SELECT seq FROM c2c_reviews WHERE order_id=? AND phase='escrow' AND state='open'",
        )
        .bind(id)
        .fetch_one(&mut *c)
        .await?;
        let outcome = if op == "resolve_release" {
            "订单托管 USDT 已放给买方"
        } else {
            "订单 USDT 已退回卖方或恢复广告额度"
        };
        let note = format!("{outcome}。");
        c2c_reviews::finish(c, seq, &u.id, op, &note).await?;
    }
    Ok(json!({"id":id}))
}
pub const PUBLIC_ADS: &str = "SELECT a.id,a.owner,u.nick,a.side,a.price,a.remaining,a.minimum,a.maximum,b.posted bond_posted,NULLIF(n.remarks,'') remarks,l.min_completed,l.max_completed,(SELECT GROUP_CONCAT(channel) FROM c2c_ad_channels ac WHERE ac.ad=a.id) method_codes FROM outbound_ads a LEFT JOIN c2c_ad_notes n ON n.ad=a.id LEFT JOIN c2c_ad_limits l ON l.ad=a.id JOIN users u ON a.owner=u.id JOIN c2c_available_merchants b ON a.owner=b.id WHERE l.max_completed IS NOT 0 AND a.active=1 AND a.remaining>=a.minimum AND u.banned=0 AND u.frozen=0 AND u.merchant='approved' ORDER BY a.price,a.created";
