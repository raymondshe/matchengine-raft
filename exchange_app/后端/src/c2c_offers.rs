use crate::{
    auth,
    c2c_payees::Selection,
    c2c_pricing::{self, Preference},
    c2c_quote_proof::{Signer, payment_tag, session_binding as binding},
    core::*,
    p2p, sandbox,
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use ring::hmac;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
pub mod audit;

const SCOPE: &str = "c2c-selected-offer-v1";
const AVAILABLE:&str="SELECT a.id,a.owner,a.side,a.price,a.minimum,a.maximum,a.remaining,a.payinfo,e.listing,e.edition,e.minutes,b.posted,u.nick,NULLIF(n.remarks,'') remarks,l.min_completed,l.max_completed
    FROM outbound_ads a LEFT JOIN c2c_ad_notes n ON n.ad=a.id LEFT JOIN c2c_ad_limits l ON l.ad=a.id JOIN c2c_ad_editions e ON e.ad=a.id AND e.state='online' JOIN c2c_available_merchants b ON b.id=a.owner JOIN users u ON u.id=a.owner
    WHERE a.id=? AND a.active=1";
const HAS_TABLE: &str =
    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='c2c_offer_receipts')";
const EVIDENCE: &str = "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='c2c_offer_approved_command') OR EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.offerQuote.id')='text')";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    if !sqlx::query_scalar::<_, bool>(HAS_TABLE)
        .fetch_one(&mut *c)
        .await?
    {
        ensure(
            !sqlx::query_scalar::<_, bool>(EVIDENCE)
                .fetch_one(&mut *c)
                .await?,
            "原有自选广告报价回执缺失",
        )?;
    }
    sqlx::raw_sql(include_str!("../c2c_offer_receipts.sql"))
        .execute(c)
        .await?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    ad: String,
    side: String,
    unit: String,
    amount: String,
    #[serde(default)]
    channel: String,
    expected_price: String,
    min_bond: String,
    payment: Option<String>,
    payee: Option<Selection>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Terms {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remarks: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    floating: Option<crate::c2c_floating::Price>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    order_limits: Option<crate::c2c_experience::Limits>,
    #[serde(default, skip_serializing_if = "crate::c2c_blocks::unchanged")]
    peer_revision: i64,
    #[serde(default, skip_serializing_if = "crate::c2c_blocks::unchanged")]
    business_revision: i64,
    id: String,
    ad: String,
    listing: String,
    edition: i64,
    merchant: String,
    side: String,
    channel: String,
    unit: String,
    requested: i64,
    price: i64,
    quantity: i64,
    fiat: i64,
    bond: i64,
    minutes: i64,
    issued: i64,
    expires: i64,
    receiving: String,
}
impl Terms {
    fn public(&self) -> Value {
        let mut terms = json!({"id":self.id,"ad":self.ad,"listing":self.listing,"edition":self.edition.to_string(),"merchant":self.merchant,"side":self.side,"channel":self.channel,"unit":self.unit,
            "amount":fmt(self.requested),"asset":"USDT","fiatAsset":"CNY","price":fmt(self.price),"quantity":fmt(self.quantity),"fiat":fmt(self.fiat),"bond":fmt(self.bond),
            "paymentMinutes":self.minutes,"issued":self.issued,"expires":self.expires});
        if let Some(remarks) = &self.remarks {
            terms["remarks"] = json!(remarks);
        }
        if let Some(p) = &self.floating {
            p.attach(&mut terms);
        }
        if let Some(limits) = self.order_limits {
            limits.attach(&mut terms);
        }
        terms
    }
    fn receipt(&self, at: i64) -> Value {
        let mut v = self.public();
        v["accepted"] = json!(at);
        v
    }
}
fn changed() -> Error {
    Error(
        StatusCode::CONFLICT,
        "广告、担保、库存或收款资料已变化，请刷新并重新核对".into(),
    )
}
fn signer<'a>(app: &'a App, uid: &'a str, binding: &'a str) -> Signer<'a> {
    Signer {
        key: &app.market_cursor_key,
        scope: SCOPE,
        environment: app.environment(),
        owner: uid,
        session: binding,
    }
}
pub async fn quote(
    State(app): State<App>,
    h: HeaderMap,
    Json(q): Json<Request>,
) -> Result<Json<Value>> {
    ensure(
        matches!(q.side.as_str(), "buy" | "sell") && !q.ad.is_empty() && q.ad.len() <= 64,
        "请选择一条有效广告",
    )?;
    let amount = c2c_pricing::input(&q.unit, &q.amount)?;
    let expected = c2c_pricing::input("CNY", &q.expected_price)?;
    ensure(q.min_bond.len() <= 32, "担保金额无效")?;
    let floor = nonnegative_fixed(&q.min_bond)?;
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    u.active()?;
    ensure(u.role == "customer", "请使用顾客账户选择广告")?;
    auth::protection::allow_outbound(&mut tx, &u.id).await?;
    crate::c2c_cancellations::can_take(&mut tx, &u.id).await?;
    crate::c2c_taker_slots::available(&mut tx, &u.id).await?;
    let ad = sqlx::query(AVAILABLE)
        .bind(&q.ad)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(changed)?;
    let merchant = ad.get::<&str, _>("owner");
    ensure(merchant != u.id, "不能与自己交易")?;
    let peer_revision = crate::c2c_blocks::trading_revision(&mut tx, &u.id, merchant).await?;
    auth::protection::allow_outbound(&mut tx, merchant).await?;
    let limits = crate::c2c_experience::Limits::from_row(&ad);
    crate::c2c_experience::check(&mut tx, &u.id, limits).await?;
    let buying = q.side == "buy";
    if ad.get::<&str, _>("side") != if buying { "sell" } else { "buy" }
        || expected != ad.get::<i64, _>("price")
        || floor > ad.get::<i64, _>("posted")
    {
        return Err(changed());
    }
    let channel = if q.channel.is_empty() {
        None
    } else {
        sandbox::name(&q.channel)?;
        Some(q.channel.as_str())
    };
    let rails: Vec<String> = sqlx::query_scalar("SELECT channel FROM c2c_ad_channels WHERE ad=?")
        .bind(&q.ad)
        .fetch_all(&mut *tx)
        .await?;
    ensure(
        channel.map_or(!app.sandbox && rails.is_empty(), |ch| {
            rails.iter().any(|r| r == ch)
        }),
        "请选择本条广告的支付通道",
    )?;
    let max = ad.get::<i64, _>("maximum").min(ad.get("remaining"));
    let cap = if buying {
        max
    } else {
        max.min(balance(&mut tx, &u.id, "funding", "USDT").await?.0)
            .min(crate::outbound::sale_cap(&mut tx, &u.id).await?)
    };
    let quantity = c2c_pricing::quantity(
        &q.unit,
        amount,
        expected,
        ad.get("minimum"),
        cap,
        Preference::Down,
    )?
    .ok_or_else(|| bad("当前限额、库存及可用余额无法按输入金额整笔成交"))?;
    let fiat = p2p::fiat_amount(quantity, expected)?;
    let mut details = json!({});
    if buying || app.sandbox {
        ensure(
            q.payee.is_none() && q.payment.as_deref().unwrap_or("").is_empty(),
            "当前方向无需填写收款资料",
        )?;
    }
    if let Some(payee) = q.payee {
        details["payee"] = json!(payee);
    }
    if let Some(payment) = q.payment {
        details["payment"] = json!(payment);
    }
    let receive = p2p::receiving(
        &mut tx,
        if buying { merchant } else { &u.id },
        &ad,
        channel,
        app.sandbox,
        &details,
    )
    .await?;
    let id = id();
    let tag = payment_tag(
        &app.market_cursor_key,
        &id,
        &receive.instructions,
        receive.saved.as_ref().map(|s| &s.selection),
    )?;
    let at = now_ms();
    let floating = crate::c2c_floating::issue(&mut tx, &q.ad, expected).await?;
    let t = Terms {
        remarks: ad.get("remarks"),
        floating,
        order_limits: limits.restricted(),
        peer_revision,
        business_revision: crate::c2c_business::allow(&mut tx, merchant).await?,
        id,
        ad: q.ad,
        listing: ad.get("listing"),
        edition: ad.get("edition"),
        merchant: merchant.into(),
        side: q.side,
        channel: q.channel,
        unit: q.unit,
        requested: amount,
        price: expected,
        quantity,
        fiat,
        bond: ad.get("posted"),
        minutes: ad.get("minutes"),
        issued: at,
        expires: at + crate::c2c_express::LIFETIME_MS,
        receiving: tag,
    };
    let mut out = t.public();
    out["proof"] = json!(signer(&app, &u.id, &binding(&app, &h)?).seal(&t)?);
    out["nick"] = json!(ad.get::<&str, _>("nick"));
    tx.commit().await?;
    Ok(Json(json!({"owner":u.id,"serverTime":at,"quote":out})))
}
pub async fn confirm(
    app: &App,
    c: &mut SqliteConnection,
    u: &User,
    h: &HeaderMap,
    v: &Value,
    nonce: &str,
) -> Result<Value> {
    let session = binding(app, h)?;
    let proof = text(v, "offerQuote", 10_000)?;
    let t: Terms = signer(app, &u.id, &session).open(proof)?;
    ensure(
        v["ad"] == t.ad
            && v["quoteId"] == t.id
            && v["channel"] == t.channel
            && number(v, "quantity")? == t.quantity
            && number(v, "expectedPrice")? == t.price
            && v["approved"] == t.public()
            && v.get("expressQuote").is_none(),
        "下单内容与所选商家报价不符",
    )?;
    if t.side == "buy" || app.sandbox {
        ensure(
            v["payee"].is_null() && (v["payment"].is_null() || v["payment"].as_str() == Some("")),
            "该报价无需另外指定收款方式",
        )?;
    }
    let at = now_ms();
    if !(t.issued..t.expires).contains(&at) {
        return Err(Error(
            StatusCode::CONFLICT,
            "本次广告报价已到期，请重新核对".into(),
        ));
    }
    if sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM c2c_offer_receipts WHERE quote_id=?)",
    )
    .bind(&t.id)
    .fetch_one(&mut *c)
    .await?
    {
        return Err(Error(
            StatusCode::CONFLICT,
            "该报价已创建订单，可查询原回执".into(),
        ));
    }
    crate::c2c_business::check_quote(c, &t.merchant, t.business_revision).await?;
    crate::c2c_blocks::check_quote(c, &u.id, &t.merchant, t.peer_revision).await?;
    let a = sqlx::query(AVAILABLE)
        .bind(&t.ad)
        .fetch_optional(&mut *c)
        .await?
        .ok_or_else(changed)?;
    if crate::c2c_experience::Limits::from_row(&a).restricted() != t.order_limits
        || a.get::<&str, _>("owner") != t.merchant
        || a.get::<&str, _>("side") != if t.side == "buy" { "sell" } else { "buy" }
        || a.get::<i64, _>("price") != t.price
        || a.get::<&str, _>("listing") != t.listing
        || a.get::<i64, _>("edition") != t.edition
        || a.get::<i64, _>("minutes") != t.minutes
        || a.get::<i64, _>("posted") < t.bond
        || a.get::<i64, _>("remaining") < t.quantity
    {
        return Err(changed());
    }
    let mut ack = p2p::order(
        c,
        u,
        v,
        app.sandbox,
        t.floating.as_ref(),
        t.remarks.as_deref().map(|s| (t.id.as_str(), s)),
    )
    .await?;
    let order = text(&ack, "id", 64)?;
    let payment=sqlx::query("SELECT o.payinfo,p.method,p.revision FROM p2p_orders o LEFT JOIN c2c_order_payees p ON p.order_id=o.id WHERE o.id=?")
        .bind(order).fetch_one(&mut *c).await?;
    let method = payment
        .get::<Option<String>, _>("method")
        .map(|id| Selection {
            id,
            revision: payment.get("revision"),
        });
    if ack["fiat"] != fmt(t.fiat)
        || payment_tag(
            &app.market_cursor_key,
            &t.id,
            payment.get("payinfo"),
            method.as_ref(),
        )? != t.receiving
    {
        return Err(changed());
    }
    sqlx::query("INSERT INTO c2c_offer_receipts(order_id,quote_id,taker,nonce,session_binding,proof,accepted_ms) VALUES(?,?,?,?,?,?,?)")
        .bind(order).bind(&t.id).bind(&u.id).bind(nonce).bind(session).bind(proof).bind(at).execute(c).await?;
    ack["offerQuote"] = t.receipt(at);
    Ok(ack)
}
