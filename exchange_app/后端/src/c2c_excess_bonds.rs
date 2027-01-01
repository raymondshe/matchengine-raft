use crate::{c2c_reviews, core::*};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

// Round up to one tradable micro-USDT so a cash difference is covered in full.
fn equivalent(excess: i64, price: i64, principal: i64) -> Option<i64> {
    if excess <= 0 || price <= 0 {
        return None;
    }
    let divisor = i128::from(price) * 100;
    let micros = (i128::from(excess) * i128::from(SCALE) + divisor - 1) / divisor;
    i64::try_from(micros * 100)
        .ok()
        .filter(|n| *n > 0 && *n <= principal)
}

async fn terms(c: &mut SqliteConnection, review: i64) -> Result<Option<SqliteRow>> {
    Ok(sqlx::query("SELECT x.excess,x.order_id,x.seller,o.buyer,COALESCE(v.price,0) price,o.quantity,a.owner,r.state
      FROM c2c_overpayments x JOIN p2p_orders o ON o.id=x.order_id JOIN ads a ON a.id=o.ad JOIN c2c_reviews r ON r.seq=x.review
      LEFT JOIN c2c_order_events v ON v.seq=(SELECT seq FROM c2c_order_events WHERE order_id=o.id ORDER BY seq LIMIT 1) AND v.previous IS NULL
      WHERE x.review=?").bind(review).fetch_optional(c).await?)
}

pub async fn propose(
    c: &mut SqliteConnection,
    claim: &str,
    review: i64,
    amount: i64,
) -> Result<()> {
    let Some(r) = terms(c, review).await? else {
        return Ok(());
    };
    ensure(
        r.get::<&str, _>("seller") == r.get::<&str, _>("owner"),
        "保证金仅可赔付 U 商卖方欠买方的差额",
    )?;
    ensure(
        equivalent(r.get("excess"), r.get("price"), r.get("quantity")) == Some(amount),
        "赔付须按本单原单价覆盖全部多付差额，并在订单担保范围内",
    )?;
    sqlx::query(
        "INSERT INTO c2c_excess_bond_claims(claim,review,buyer,price,quantity) VALUES(?,?,?,?,?)",
    )
    .bind(claim)
    .bind(review)
    .bind(r.get::<&str, _>("buyer"))
    .bind(r.get::<i64, _>("price"))
    .bind(amount)
    .execute(c)
    .await?;
    Ok(())
}

pub async fn summary(c: &mut SqliteConnection, review: i64) -> Result<Option<Value>> {
    let Some(r) = terms(c, review).await? else {
        return Ok(None);
    };
    let Some(q) = equivalent(r.get("excess"), r.get("price"), r.get("quantity")) else {
        return Ok(None);
    };
    if r.get::<&str, _>("seller") != r.get::<&str, _>("owner") {
        return Ok(None);
    }
    let claim=sqlx::query("SELECT b.claim,b.accepted_ms,m.state FROM c2c_excess_bond_claims b JOIN merchant_claims m ON m.id=b.claim
      WHERE b.review=? AND m.state IN('pending','approved') ORDER BY m.created DESC LIMIT 1").bind(review).fetch_optional(c).await?;
    Ok(Some(
        json!({"price":fmt(r.get("price")),"quantity":fmt(q),"claim":claim.as_ref().map(|b|b.get::<&str,_>("claim")),
        "accepted":claim.as_ref().and_then(|b|b.get::<Option<i64>,_>("accepted_ms")),"paid":claim.as_ref().is_some_and(|b|b.get::<&str,_>("state")=="approved")}),
    ))
}

fn consent_receipt(
    order: &str,
    review: i64,
    claim: &str,
    quantity: i64,
    excess: i64,
    price: i64,
    stamp: i64,
) -> Value {
    json!({"excessBondConsent":{"order":order,"review":review.to_string(),"claim":claim,"quantity":fmt(quantity),"excess":fmt(excess),"price":fmt(price),"acceptedMs":stamp}})
}

pub async fn accept(c: &mut SqliteConnection, u: &User, v: &Value, nonce: &str) -> Result<Value> {
    u.active()?;
    let review = c2c_reviews::sequence(v)?;
    let claim = text(v, "claim", 36)?;
    let row=sqlx::query("SELECT x.order_id,x.excess,b.price,b.quantity,b.accepted_ms FROM c2c_excess_bond_claims b
      JOIN merchant_claims m ON m.id=b.claim JOIN c2c_overpayments x ON x.review=b.review JOIN c2c_reviews r ON r.seq=b.review
      WHERE b.claim=? AND b.review=? AND b.buyer=? AND m.state='pending' AND r.state='open'
      AND NOT EXISTS(SELECT 1 FROM c2c_fiat_refunds f WHERE f.review=b.review AND f.state IN('reported','contested','confirmed','applied'))")
        .bind(claim).bind(review).bind(&u.id).fetch_optional(&mut *c).await?.ok_or_else(||bad("仅买方可确认当前有效的保证金方案，请刷新案件"))?;
    let order = row.get::<&str, _>("order_id");
    let (quantity, excess, price) = (
        row.get::<i64, _>("quantity"),
        row.get::<i64, _>("excess"),
        row.get::<i64, _>("price"),
    );
    ensure(
        v["id"] == order
            && v["quantity"] == fmt(quantity)
            && v["excess"] == fmt(excess)
            && v["price"] == fmt(price)
            && v["acceptUsdt"] == true,
        "请核对订单单价、人民币差额和同意收取的 USDT 数量",
    )?;
    ensure(
        row.get::<Option<i64>, _>("accepted_ms").is_none(),
        "本方案已有买方确认，请查看最新进度",
    )?;
    let stamp = now_ms();
    sqlx::query("UPDATE c2c_excess_bond_claims SET accept_nonce=?,accepted_ms=? WHERE claim=?")
        .bind(nonce)
        .bind(stamp)
        .bind(claim)
        .execute(c)
        .await?;
    Ok(consent_receipt(
        order, review, claim, quantity, excess, price, stamp,
    ))
}

pub async fn allow_approval(c: &mut SqliteConnection, claim: &str) -> Result<()> {
    let waiting: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM c2c_excess_bond_claims WHERE claim=? AND accepted_ms IS NULL)",
    )
    .bind(claim)
    .fetch_one(c)
    .await?;
    ensure(!waiting, "须先由买方确认按本单价格收取 USDT 差额赔付")
}

pub async fn audit(c: &mut SqliteConnection, emit: &mut impl FnMut(Value)) -> Result<i64> {
    use futures_util::TryStreamExt;
    let mut errors = 0;
    let sql="SELECT b.*,x.order_id,x.excess,v.price fill_price,o.quantity principal,o.buyer party,a.owner,m.merchant,m.beneficiary,m.amount,m.state,m.review_seq,
       r.result,cmd.result confirmation FROM c2c_excess_bond_claims b LEFT JOIN c2c_overpayments x ON x.review=b.review
       LEFT JOIN p2p_orders o ON o.id=x.order_id LEFT JOIN ads a ON a.id=o.ad LEFT JOIN c2c_reviews r ON r.seq=b.review
       LEFT JOIN c2c_order_events v ON v.seq=(SELECT seq FROM c2c_order_events WHERE order_id=o.id ORDER BY seq LIMIT 1) AND v.previous IS NULL
       LEFT JOIN merchant_claims m ON m.id=b.claim LEFT JOIN commands cmd ON cmd.uid=b.buyer AND cmd.nonce=b.accept_nonce";
    let mut rows = sqlx::query(sql).fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        let review = r.get::<i64, _>("review");
        let claim = r.get::<&str, _>("claim");
        let accepted = r.get::<Option<i64>, _>("accepted_ms");
        let q = r.get::<i64, _>("quantity");
        let price = r.get::<i64, _>("price");
        let order = r.get::<Option<&str>, _>("order_id");
        let excess = r.get::<Option<i64>, _>("excess");
        let expected = accepted
            .zip(order)
            .zip(excess)
            .map(|((ms, id), e)| consent_receipt(id, review, claim, q, e, price, ms));
        let ack = r
            .get::<Option<&str>, _>("confirmation")
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        let good = order.is_some()
            && ack == expected
            && excess
                .zip(r.get::<Option<i64>, _>("principal"))
                .and_then(|(e, n)| equivalent(e, price, n))
                == Some(q)
            && r.get::<Option<i64>, _>("fill_price") == Some(price)
            && r.get::<Option<i64>, _>("amount") == Some(q)
            && r.get::<Option<i64>, _>("review_seq") == Some(review)
            && r.get::<Option<&str>, _>("party") == Some(r.get("buyer"))
            && r.get::<Option<&str>, _>("beneficiary") == Some(r.get("buyer"))
            && r.get::<Option<&str>, _>("owner") == r.get::<Option<&str>, _>("merchant")
            && (r.get::<Option<&str>, _>("state") != Some("approved")
                || (accepted.is_some() && r.get::<Option<&str>, _>("result") == Some("bond_paid")));
        if !good {
            errors += 1;
            emit(json!({"review":review.to_string(),"checks":["overpayment_bond"]}));
        }
    }
    drop(rows);
    let missing:i64=sqlx::query_scalar("SELECT count(*) FROM commands c WHERE json_type(result,'$.excessBondConsent')='object'
      AND NOT EXISTS(SELECT 1 FROM c2c_excess_bond_claims b WHERE b.buyer=c.uid AND b.accept_nonce=c.nonce)").fetch_one(c).await?;
    if missing > 0 {
        emit(json!({"receipts":missing,"checks":["overpayment_bond_consent_missing"]}));
    }
    Ok(errors + missing)
}
