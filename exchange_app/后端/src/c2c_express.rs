use crate::c2c_payees::Selection;
use crate::c2c_quote_proof::{Signer, session_binding};
use crate::{auth, core::*, p2p, sandbox};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

use crate::c2c_pricing::{self, CENT, MICRO, Preference};
pub mod receiving;
pub(super) const LIFETIME_MS: i64 = 60_000;
const SCOPE: &str = "c2c-express-receiving-v2";

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let (takers, book): (bool,bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='c2c_open_takers'),EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='c2c_quote_book')",
    )
    .fetch_one(&mut *c)
    .await?;
    sqlx::raw_sql(include_str!("../c2c_express.sql"))
        .execute(&mut *c)
        .await?;
    if !takers {
        sqlx::query("INSERT INTO c2c_open_takers SELECT o.id,CASE a.side WHEN 'sell' THEN o.buyer ELSE o.seller END FROM p2p_orders o JOIN ads a ON a.id=o.ad WHERE o.state IN ('pending','paid','disputed')").execute(&mut *c).await?;
    }
    if !book {
        sqlx::query("INSERT INTO c2c_quote_book SELECT a.id,m.channel,a.side,a.price,a.rowid FROM c2c_ad_channels m JOIN ads a ON a.id=m.ad WHERE a.active=1 AND a.remaining>=a.minimum").execute(&mut *c).await?;
    }
    receiving::install(c).await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    side: String,
    unit: String,
    amount: String,
    channel: String,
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
    merchant: String,
    side: String,
    unit: String,
    requested: i64,
    channel: String,
    price: i64,
    quantity: i64,
    fiat: i64,
    bond: i64,
    issued: i64,
    expires: i64,
    minutes: i64,
    receiving: receiving::Approved,
}
async fn capacity(c: &mut SqliteConnection, u: &User) -> Result<()> {
    u.active()?;
    crate::auth::protection::allow_outbound(c, &u.id).await?;
    ensure(u.role == "customer", "请使用顾客账户进行快捷交易")?;
    crate::c2c_taker_slots::available(c, &u.id).await?;
    Ok(())
}
fn signer<'a>(app: &'a App, u: &'a User, session: &'a str) -> Signer<'a> {
    Signer {
        key: &app.market_cursor_key,
        scope: SCOPE,
        environment: app.environment(),
        owner: &u.id,
        session,
    }
}
pub async fn quote(
    State(app): State<App>,
    h: HeaderMap,
    Json(q): Json<Request>,
) -> Result<Json<Value>> {
    ensure(
        matches!(q.side.as_str(), "buy" | "sell") && matches!(q.unit.as_str(), "CNY" | "USDT"),
        "请选择买卖方向和输入币种",
    )?;
    sandbox::name(&q.channel)?;
    let amount = c2c_pricing::input(&q.unit, &q.amount)?;
    let by_cash = q.unit == "CNY";
    let mut db = app.db.begin().await?;
    let u = auth::user(&mut db, &h).await?;
    capacity(&mut db, &u).await?;
    crate::c2c_cancellations::can_take(&mut db, &u.id).await?;
    let buy = q.side == "buy";
    let cap = if buy {
        MAX_FIXED
    } else {
        balance(&mut db, &u.id, "funding", "USDT")
            .await?
            .0
            .min(crate::outbound::sale_cap(&mut db, &u.id).await?)
    };
    if !buy {
        ensure(
            cap > 0 && (by_cash || amount <= cap),
            "资金账户可出售的 USDT 不足",
        )?;
    }
    let predicate = if by_cash {
        c2c_pricing::cash_predicate("?5", "MIN(a.maximum,a.remaining,?4)")
    } else {
        "?5 BETWEEN a.minimum AND MIN(a.maximum,a.remaining,?4)".into()
    };
    let completed = crate::c2c_experience::completed(&mut db, &u.id).await?;
    let ordering = if buy { "ASC" } else { "DESC" };
    let sql=format!("SELECT a.id,a.owner,a.side,a.payinfo,a.price,a.minimum,MIN(a.remaining,a.maximum,?4) cap,u.nick,b.posted,e.listing,e.edition,e.minutes,NULLIF(n.remarks,'') remarks,l.min_completed,l.max_completed
        FROM c2c_quote_book k CROSS JOIN outbound_ads a ON a.id=k.ad AND a.price=k.price AND a.side=k.side
        LEFT JOIN c2c_ad_limits l ON l.ad=a.id LEFT JOIN c2c_ad_notes n ON n.ad=a.id
        JOIN c2c_ad_editions e ON e.ad=a.id AND e.state='online' JOIN c2c_available_merchants b ON b.id=a.owner JOIN users u ON u.id=a.owner
        WHERE k.channel=?3 AND k.side=?1 AND a.active=1 AND a.owner<>?2 AND NOT EXISTS(SELECT 1 FROM c2c_unavailable_pairs WHERE viewer=?2 AND counterparty=a.owner) AND a.remaining>=a.minimum AND a.price>=1000000 AND {predicate}
        AND COALESCE(l.min_completed,0)<=?6 AND (l.max_completed IS NULL OR l.max_completed>=?6)
        AND NOT EXISTS(SELECT 1 FROM account_outbound_changes guarded WHERE guarded.uid=a.owner AND guarded.restored_ms>?7)
        ORDER BY k.price {ordering},k.queue_seq ASC LIMIT 1");
    let best = sqlx::query(&sql)
        .bind(if buy { "sell" } else { "buy" })
        .bind(&u.id)
        .bind(&q.channel)
        .bind(cap)
        .bind(amount)
        .bind(completed)
        .bind(auth::protection::outbound_cutoff_ms())
        .fetch_optional(&mut *db)
        .await?;
    let Some(r) = best else {
        return Ok(Json(
            json!({"owner":u.id,"serverTime":now_ms(),"quote":null,
        "message":if buy{"当前没有可按此金额及通道整笔出售的 U 商"}else{"当前余额与商家限额内没有可按此通道整笔收购的 U 商"}}),
        ));
    };
    let price: i64 = r.get("price");
    let quantity = c2c_pricing::quantity(
        &q.unit,
        amount,
        price,
        r.get("minimum"),
        r.get("cap"),
        Preference::Nearest,
    )?
    .ok_or_else(|| bad("无法按此输入精确结算当前报价"))?;
    let fiat = p2p::fiat_amount(quantity, price)?;
    ensure(
        fiat > 0 && (!by_cash || fiat == amount),
        "无法按分精确结算当前报价",
    )?;
    let time = now_ms();
    let quote_id = id();
    let receiving = receiving::approve(&app, &mut db, &u, &r, &q, &quote_id).await?;
    let floating = crate::c2c_floating::issue(&mut db, r.get("id"), price).await?;
    let t = Terms {
        remarks: r.get("remarks"),
        floating,
        order_limits: crate::c2c_experience::Limits::from_row(&r).restricted(),
        business_revision: crate::c2c_business::allow(&mut db, r.get("owner")).await?,
        peer_revision: crate::c2c_blocks::trading_revision(&mut db, &u.id, r.get("owner")).await?,
        id: quote_id,
        ad: r.get("id"),
        merchant: r.get("owner"),
        side: q.side,
        unit: q.unit,
        channel: q.channel,
        requested: amount,
        price,
        quantity,
        fiat,
        bond: r.get("posted"),
        issued: time,
        expires: time + LIFETIME_MS,
        minutes: r.get("minutes"),
        receiving,
    };
    let proof = signer(&app, &u, &session_binding(&app, &h)?).seal(&t)?;
    let mut quote = json!({"id":t.id,"proof":proof,"ad":t.ad,"merchant":t.merchant,
        "nick":r.get::<&str,_>("nick"),"paymentMinutes":t.minutes,"asset":"USDT","fiatAsset":"CNY","side":t.side,"channel":t.channel,"unit":t.unit,
        "amount":fmt(amount),"price":fmt(price),"quantity":fmt(quantity),"fiat":fmt(fiat),"bond":fmt(t.bond),"expires":t.expires,
        "receiving":t.receiving.preview(app.sandbox)});
    if let Some(remarks) = &t.remarks {
        quote["remarks"] = json!(remarks);
    }
    if let Some(p) = &t.floating {
        p.attach(&mut quote);
    }
    if let Some(limits) = t.order_limits {
        limits.attach(&mut quote);
    }
    Ok(Json(json!({"owner":u.id,"serverTime":time,"quote":quote})))
}
pub async fn confirm(
    app: &App,
    c: &mut SqliteConnection,
    u: &User,
    h: &HeaderMap,
    v: &Value,
    nonce: &str,
) -> Result<Value> {
    let binding = session_binding(app, h)?;
    let proof = text(v, "expressQuote", 10_000)?;
    let current_signer = signer(app, u, &binding);
    let (t, receipt_proof): (Terms, String) = match current_signer.open(proof) {
        Ok(terms) => (terms, proof.to_owned()),
        Err(error) => {
            let session = auth::secret(h)?;
            let old = Signer {
                scope: "c2c-express-v1",
                ..signer(app, u, &session)
            };
            let mut price = old.open::<Value>(proof).map_err(|_| error)?;
            let refresh = || {
                Error(
                    StatusCode::CONFLICT,
                    "原快捷报价需重新核对收款资料，请刷新报价".into(),
                )
            };
            let ad = text(&price, "ad", 64)?;
            let channel = text(&price, "channel", 16)?;
            let edition=sqlx::query("SELECT listing,edition,EXISTS(SELECT 1 FROM c2c_ad_payees p WHERE p.ad=e.ad AND p.channel=?) saved
                FROM c2c_ad_editions e WHERE ad=?").bind(channel).bind(ad).fetch_optional(&mut *c).await?.ok_or_else(refresh)?;
            // Older proofs bind the ad edition and channel. They do not identify
            // a specific version of a merchant's editable receiving account.
            if !app.sandbox && price["side"] == "buy" && edition.get::<bool, _>("saved") {
                return Err(refresh());
            }
            price["receiving"] = json!(receiving::Approved::previous_price(
                edition.get("listing"),
                edition.get("edition")
            ));
            if price["minutes"].is_null() {
                price["minutes"] = json!(15);
            }
            let terms: Terms = serde_json::from_value(price).map_err(|_| refresh())?;
            let attestation = current_signer.seal(&terms)?;
            (terms, attestation)
        }
    };
    ensure(
        v["ad"] == t.ad
            && v["channel"] == t.channel
            && number(v, "quantity")? == t.quantity
            && number(v, "expectedPrice")? == t.price,
        "快捷下单内容与已选报价不符",
    )?;
    ensure(
        v["remarks"] == json!(t.remarks),
        "请核对原快捷报价的商家交易条款",
    )?;
    ensure(
        v["floatingPrice"] == json!(t.floating),
        "请核对原报价的浮动比例与参考价",
    )?;
    if let Some(echo) = v.get("expressReceiving") {
        let mut shown = t.receiving.preview(app.sandbox);
        shown["quoteId"] = json!(&t.id);
        ensure(
            shown["stage"] == "quote" && *echo == shown,
            "收款核对信息与原快捷报价不符",
        )?;
    }
    crate::c2c_business::check_quote(c, &t.merchant, t.business_revision).await?;
    crate::c2c_blocks::check_quote(c, &u.id, &t.merchant, t.peer_revision).await?;
    let row = sqlx::query("SELECT min_completed,max_completed FROM c2c_ad_limits WHERE ad=?")
        .bind(&t.ad)
        .fetch_optional(&mut *c)
        .await?;
    let current_limits = row
        .as_ref()
        .map(crate::c2c_experience::Limits::from_row)
        .unwrap_or_default();
    if current_limits.restricted() != t.order_limits {
        return Err(Error(
            StatusCode::CONFLICT,
            "广告成交条件已变化，请重新报价".into(),
        ));
    }
    let accepted = now_ms();
    if accepted < t.issued || accepted >= t.expires {
        return Err(Error(
            StatusCode::CONFLICT,
            "快捷报价已到期，请重新获取并核对".into(),
        ));
    }
    let used: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_express_orders WHERE quote_id=?)")
            .bind(&t.id)
            .fetch_one(&mut *c)
            .await?;
    if used {
        return Err(Error(
            StatusCode::CONFLICT,
            "此报价已创建订单，请在我的订单核对".into(),
        ));
    }
    capacity(c, u).await?;
    let current:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ads a JOIN c2c_ad_editions e ON e.ad=a.id AND e.state='online' JOIN c2c_available_merchants b ON b.id=a.owner
        WHERE e.minutes=? AND a.id=? AND a.owner=? AND a.active=1 AND a.side=? AND a.price=? AND b.posted>=? AND ? BETWEEN a.minimum AND MIN(a.maximum,a.remaining)
        AND e.listing=? AND e.edition=?
        AND EXISTS(SELECT 1 FROM c2c_ad_channels m WHERE m.ad=a.id AND m.channel=?))")
        .bind(t.minutes).bind(&t.ad).bind(&t.merchant).bind(if t.side=="buy"{"sell"}else{"buy"}).bind(t.price).bind(t.bond).bind(t.quantity).bind(&t.receiving.listing).bind(t.receiving.edition).bind(&t.channel)
        .fetch_one(&mut *c).await?;
    if !current {
        return Err(Error(
            StatusCode::CONFLICT,
            "商家、报价或可用库存已变化，请重新获取并核对".into(),
        ));
    }
    if t.side == "buy" || app.sandbox {
        ensure(
            v["payee"].is_null() && (v["payment"].is_null() || v["payment"].as_str() == Some("")),
            "该报价无需另外指定收款方式",
        )?;
    }
    let mut out = p2p::order(
        c,
        u,
        v,
        app.sandbox,
        t.floating.as_ref(),
        t.remarks.as_deref().map(|s| (t.id.as_str(), s)),
    )
    .await?;
    ensure(out["fiat"] == fmt(t.fiat), "订单实际金额与核对报价不一致")?;
    let order = text(&out, "id", 64)?;
    let approval = receiving::record(
        c,
        app,
        &t,
        order,
        &u.id,
        nonce,
        &binding,
        &receipt_proof,
        accepted,
    )
    .await?;
    out["expressReceiving"] = approval;
    sqlx::query("INSERT INTO c2c_express_orders(order_id,quote_id,taker,unit,requested,price,channel,bond,issued_ms,expires_ms,accepted_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?)")
        .bind(text(&out,"id",64)?).bind(t.id).bind(&u.id).bind(t.unit).bind(t.requested).bind(t.price).bind(t.channel)
        .bind(t.bond).bind(t.issued).bind(t.expires).bind(accepted).execute(c).await?;
    Ok(out)
}

pub async fn audit(
    c: &mut SqliteConnection,
    emit: &mut impl FnMut(Value),
) -> Result<(i64, i64, i64, i64)> {
    use futures_util::TryStreamExt;
    let tables:i64=sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN ('c2c_express_orders','c2c_open_takers','c2c_quote_book')").fetch_one(&mut *c).await?;
    if tables == 0 {
        return Ok((0, 0, 0, 0));
    }
    ensure(tables == 3, "快捷报价核账表不完整")?;
    let mut count = 0;
    let mut invalid = 0;
    let mut missing = 0;
    let mut rows=sqlx::query("SELECT x.*,o.quantity,o.fiat,o.method,CASE a.side WHEN 'sell' THEN o.buyer ELSE o.seller END actual_taker,
        (SELECT e.price FROM c2c_order_events e WHERE e.order_id=o.id ORDER BY e.seq LIMIT 1) booked_price
        FROM c2c_express_orders x JOIN p2p_orders o ON o.id=x.order_id JOIN ads a ON a.id=o.ad").fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        count += 1;
        let qty: i64 = r.get("quantity");
        let price: i64 = r.get("price");
        let fiat: i64 = r.get("fiat");
        let cash = r.get::<&str, _>("unit") == "CNY";
        let issued: i64 = r.get("issued_ms");
        let expires: i64 = r.get("expires_ms");
        let accepted: i64 = r.get("accepted_ms");
        let ok = r.get::<&str, _>("taker") == r.get::<&str, _>("actual_taker")
            && r.get::<Option<i64>, _>("booked_price") == Some(price)
            && qty > 0
            && qty % MICRO == 0
            && price > 0
            && price % CENT == 0
            && fiat > 0
            && p2p::fiat_amount(qty, price).ok() == Some(fiat)
            && r.get::<i64, _>("requested") == if cash { fiat } else { qty }
            && sandbox::name(r.get("channel")).ok() == Some(r.get("method"))
            && expires.checked_sub(issued) == Some(LIFETIME_MS)
            && (issued..expires).contains(&accepted);
        if !ok {
            invalid += 1;
            emit(
                json!({"user":r.get::<&str,_>("taker"),"order":r.get::<&str,_>("order_id"),"checks":["express_terms"]}),
            );
        }
    }
    drop(rows);
    let mut slots=sqlx::query("SELECT o.id,CASE a.side WHEN 'sell' THEN o.buyer ELSE o.seller END uid FROM p2p_orders o JOIN ads a ON a.id=o.ad
          LEFT JOIN c2c_open_takers t ON t.order_id=o.id WHERE o.state IN ('pending','paid','disputed') AND t.uid IS NOT CASE a.side WHEN 'sell' THEN o.buyer ELSE o.seller END
          UNION ALL SELECT t.order_id,t.uid FROM c2c_open_takers t LEFT JOIN p2p_orders o ON o.id=t.order_id WHERE o.id IS NULL OR o.state NOT IN ('pending','paid','disputed')").fetch(&mut *c);
    while let Some(r) = slots.try_next().await? {
        missing += 1;
        emit(
            json!({"user":r.get::<&str,_>("uid"),"order":r.get::<&str,_>("id"),"checks":["open_taker_index"]}),
        );
    }
    drop(slots);
    let mut book_differences = 0;
    let mut book = sqlx::query(
        "SELECT a.owner,m.ad,m.channel FROM c2c_ad_channels m JOIN ads a ON a.id=m.ad
         LEFT JOIN c2c_quote_book k ON k.ad=m.ad AND k.channel=m.channel
         WHERE a.active=1 AND a.remaining>=a.minimum AND (k.ad IS NULL OR k.side<>a.side OR k.price<>a.price OR k.queue_seq<>a.rowid)
         UNION ALL SELECT COALESCE(a.owner,''),k.ad,k.channel FROM c2c_quote_book k
         LEFT JOIN c2c_ad_channels m ON m.ad=k.ad AND m.channel=k.channel LEFT JOIN ads a ON a.id=k.ad
         WHERE m.ad IS NULL OR a.id IS NULL OR a.active<>1 OR a.remaining<a.minimum"
    ).fetch(c);
    while let Some(r) = book.try_next().await? {
        book_differences += 1;
        emit(
            json!({"user":r.get::<&str,_>("owner"),"ad":r.get::<&str,_>("ad"),"channel":r.get::<&str,_>("channel"),"checks":["channel_quote_book"]}),
        );
    }
    Ok((count, invalid, missing, book_differences))
}
