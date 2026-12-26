use crate::{auth, c2c_ad_cleanup, core::*, merchant};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use futures_util::TryStreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let indexed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='c2c_open_after_sales' AND type='table')").fetch_one(&mut *c).await?;
    sqlx::raw_sql(include_str!("../merchant_exits.sql"))
        .execute(&mut *c)
        .await?;
    if !indexed {
        sqlx::query("INSERT INTO c2c_open_after_sales(review,owner) SELECT r.seq,a.owner FROM c2c_reviews r JOIN p2p_orders o ON o.id=r.order_id JOIN ads a ON a.id=o.ad WHERE r.state='open' AND r.phase='after_sale'").execute(c).await?;
    }
    Ok(())
}
fn receipt(row: &SqliteRow) -> Value {
    json!({"reference":row.get::<&str,_>("id"),"owner":row.get::<&str,_>("owner"),"status":row.get::<&str,_>("state"),
        "reason":row.get::<Option<&str>,_>("reason"),"requestedMs":row.get::<i64,_>("at_ms"),"earliestRefundMs":row.get::<i64,_>("earliest_ms"),"finishedMs":row.get::<Option<i64>,_>("finished_ms"),
        "bondAtRequest":fmt(row.get("posted")),"returned":row.get::<Option<i64>,_>("returned").map(fmt),"closedAds":row.get::<i64,_>("closed_ads"),
        "inventoryReleased":fmt(row.get("inventory")),"hold":row.get::<Option<&str>,_>("hold")})
}
pub async fn latest(c: &mut SqliteConnection, owner: &str) -> Result<Option<Value>> {
    Ok(
        sqlx::query("SELECT * FROM c2c_merchant_exits WHERE owner=? ORDER BY seq DESC LIMIT 1")
            .bind(owner)
            .fetch_optional(c)
            .await?
            .as_ref()
            .map(receipt),
    )
}
async fn by_id(c: &mut SqliteConnection, owner: &str, reference: &str) -> Result<Value> {
    Ok(receipt(
        &sqlx::query("SELECT * FROM c2c_merchant_exits WHERE owner=? AND id=?")
            .bind(owner)
            .bind(reference)
            .fetch_one(c)
            .await?,
    ))
}
pub async fn after_sales(c: &mut SqliteConnection, owner: &str) -> Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT count(*) FROM c2c_open_after_sales WHERE owner=?")
            .bind(owner)
            .fetch_one(c)
            .await?,
    )
}
async fn has_claim(c: &mut SqliteConnection, owner: &str) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM merchant_claims WHERE merchant=? AND state='pending' AND amount>0)").bind(owner).fetch_one(c).await?)
}
pub async fn request(
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    nonce: &str,
    hold_secs: u32,
) -> Result<Value> {
    u.active()?;
    ensure(
        u.role == "customer" && matches!(u.merchant.as_str(), "approved" | "pending"),
        "当前无可退出的商家资格",
    )?;
    if let Some(defer) = v.get("defer") {
        ensure(defer.is_boolean(), "退保回执方式无效")?;
    }
    let why = if v.get("reason").is_some() {
        Some(text(v, "reason", 240)?)
    } else {
        None
    };
    if let Some(expected) = v.get("previousExit") {
        let last = latest(c, &u.id).await?;
        if expected.as_str()
            != Some(
                last.as_ref()
                    .and_then(|r| r["reference"].as_str())
                    .unwrap_or(""),
            )
        {
            return Err(Error(
                StatusCode::CONFLICT,
                "商家资格已更新，请重新核对".into(),
            ));
        }
    }
    ensure(
        !c2c_ad_cleanup::pending(c, &u.id).await?,
        "广告下架清算进行中，请完成后再退保",
    )?;
    ensure(
        merchant::open_orders(c, &u.id).await? == 0,
        "请先完成商家广告下的全部订单和申诉",
    )?;
    ensure(
        !has_claim(c, &u.id).await?,
        "保证金有待复核的赔付，请先完成处理",
    )?;
    ensure(
        crate::c2c_fast::reserved(c, &u.id).await? == 0,
        "快速处理保证金仍在保障期或售后复核中",
    )?;
    ensure(
        after_sales(c, &u.id).await? == 0,
        "仍有商家订单售后复核，结案后可退出",
    )?;
    let reference = id();
    let posted = balance(c, &u.id, merchant::WALLET, "USDT").await?.1;
    if v.get("expectedBond").is_some() {
        let value = text(v, "expectedBond", 32)?;
        let seen = if value == "0" { 0 } else { fixed(value)? };
        if seen != posted {
            return Err(Error(
                StatusCode::CONFLICT,
                "保证金余额已变化，请重新核对".into(),
            ));
        }
    }
    if let Some(seen) = v.get("expectedHoldSeconds")
        && seen.as_u64() != Some(u64::from(hold_secs))
    {
        return Err(Error(
            StatusCode::CONFLICT,
            "售后保障期已变化，请重新核对".into(),
        ));
    }
    let at = now_ms();
    let earliest = at
        + if posted > 0 {
            i64::from(hold_secs) * 1000
        } else {
            0
        };
    sqlx::query("INSERT INTO c2c_merchant_exits(id,owner,nonce,reason,at_ms,earliest_ms,state,posted,first_seq) VALUES(?,?,?,?,?,?,'closing',?,(SELECT COALESCE(MAX(seq),0) FROM movements))")
        .bind(&reference).bind(&u.id).bind(nonce).bind(why).bind(at).bind(earliest).bind(posted).execute(&mut *c).await?;
    sqlx::query("UPDATE users SET merchant='none' WHERE id=?")
        .bind(&u.id)
        .execute(&mut *c)
        .await?;
    c2c_ad_cleanup::exit(c, &u.id, &reference).await?;
    by_id(c, &u.id, &reference).await
}
// The final batch and the refund are one write transaction. A case or account
// restriction opened between batches retains the whole remaining bond.
pub async fn settle(c: &mut SqliteConnection, owner: &str, reference: &str) -> Result<()> {
    let checked_at = now_ms();
    let (restricted,earliest): (bool,i64) = sqlx::query_as("SELECT u.frozen OR u.banned,x.earliest_ms FROM users u JOIN c2c_merchant_exits x ON x.owner=u.id WHERE u.id=? AND x.id=? AND x.state<>'done'")
        .bind(owner).bind(reference)
        .fetch_one(&mut *c)
        .await?;
    let hold = if restricted {
        Some("account")
    } else if has_claim(c, owner).await? || crate::c2c_fast::reserved(c, owner).await? > 0 {
        Some("claim")
    } else if after_sales(c, owner).await? > 0 {
        Some("after_sale")
    } else if checked_at < earliest {
        Some("window")
    } else {
        None
    };
    if let Some(reason) = hold {
        sqlx::query(
            "UPDATE c2c_merchant_exits SET state='held',hold=? WHERE id=? AND state<>'done'",
        )
        .bind(reason)
        .bind(reference)
        .execute(c)
        .await?;
        return Ok(());
    }
    let amount = balance(c, owner, merchant::WALLET, "USDT").await?.1;
    change(
        c,
        owner,
        merchant::WALLET,
        "USDT",
        (0, -amount),
        reference,
        "U 商退还保证金",
    )
    .await?;
    change(
        c,
        owner,
        "funding",
        "USDT",
        (amount, 0),
        reference,
        "U 商保证金退回资金账户",
    )
    .await?;
    let result=sqlx::query("UPDATE c2c_merchant_exits SET state='done',hold=NULL,returned=?,finished_ms=?,last_seq=(SELECT COALESCE(MAX(seq),0) FROM movements) WHERE id=? AND owner=? AND state<>'done' AND posted>=?")
        .bind(amount).bind(checked_at).bind(reference).bind(owner).bind(amount).execute(&mut *c).await?;
    ensure(result.rows_affected() == 1, "退保单与保证金余额不符")?;
    sqlx::query("DELETE FROM merchant_terms WHERE uid=?")
        .bind(owner)
        .execute(c)
        .await?;
    Ok(())
}
pub async fn response(
    app: &App,
    h: &HeaderMap,
    owner: &str,
    v: &Value,
    saved: Value,
) -> Result<Value> {
    let Some(status) = saved["status"].as_str() else {
        return Ok(saved);
    }; // Historical command receipt.
    if status == "done" {
        return Ok(saved);
    }
    let reference = saved["reference"]
        .as_str()
        .ok_or_else(|| bad("退保回执缺少编号"))?;
    if v["defer"] != true {
        c2c_ad_cleanup::finish_exit(app, owner, reference).await?;
    }
    let mut read = app.db.begin().await?;
    // A large refund may outlive the submitting device's authenticated session.
    ensure(
        auth::user(&mut read, h).await?.id == owner,
        "退保账户已变化",
    )?;
    let latest = by_id(&mut read, owner, reference).await?;
    if v["defer"] != true && latest["status"] == "held" {
        return Err(Error(
            StatusCode::CONFLICT,
            "退保已受理，保证金仍在复核，可从 U 商中心查回".into(),
        ));
    }
    Ok(latest)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct List {
    owner: Option<String>,
    before: Option<String>,
    limit: Option<usize>,
}
pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<List>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let owner = q.owner.as_deref().unwrap_or(&u.id);
    crate::c2c_ad_history::authorize(&u, owner)?;
    let size = q.limit.unwrap_or(15);
    ensure((1..=40).contains(&size), "每页 1 至 40 条")?;
    let before = match q.before {
        Some(id) => sqlx::query_scalar("SELECT seq FROM c2c_merchant_exits WHERE id=? AND owner=?")
            .bind(id)
            .bind(owner)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| bad("退保翻页位置无效"))?,
        None => i64::MAX,
    };
    let rows = sqlx::query(
        "SELECT * FROM c2c_merchant_exits WHERE owner=? AND seq<? ORDER BY seq DESC LIMIT ?",
    )
    .bind(owner)
    .bind(before)
    .bind((size + 1) as i64)
    .fetch_all(&mut *tx)
    .await?;
    let items: Vec<_> = rows.iter().take(size).map(receipt).collect();
    let next = (rows.len() > size).then(|| rows[size - 1].get::<&str, _>("id"));
    Ok(Json(json!({"owner":owner,"items":items,"next":next})))
}
pub async fn detail(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let row = sqlx::query("SELECT * FROM c2c_merchant_exits WHERE id=?")
        .bind(&id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| Error(StatusCode::NOT_FOUND, "没有可查询的退保记录".into()))?;
    crate::c2c_ad_history::authorize(&u, row.get("owner"))?;
    Ok(Json(receipt(&row)))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lookup {
    #[serde(default)]
    end: bool,
}
pub async fn lookup(
    State(app): State<App>,
    h: HeaderMap,
    Json(q): Json<Lookup>,
) -> Result<Json<Value>> {
    let nonce = crate::api::command_nonce(&h)?;
    let mut tx = if q.end {
        app.writer.begin_with("BEGIN IMMEDIATE").await?
    } else {
        app.db.begin().await?
    };
    let u = auth::user(&mut tx, &h).await?;
    ensure(u.role == "customer", "请使用自己的顾客账户")?;
    let row = sqlx::query("SELECT * FROM c2c_merchant_exits WHERE owner=? AND nonce=?")
        .bind(&u.id)
        .bind(nonce)
        .fetch_optional(&mut *tx)
        .await?;
    let (state, entry) = if let Some(row) = row {
        ("posted", receipt(&row))
    } else {
        let prior: Option<(String, String)> =
            sqlx::query_as("SELECT fingerprint,result FROM commands WHERE uid=? AND nonce=?")
                .bind(&u.id)
                .bind(nonce)
                .fetch_optional(&mut *tx)
                .await?;
        match prior {
            Some((sig, _)) if sig == "ended-merchant-exit" => ("ended", Value::Null),
            Some((sig, body)) if sig == digest(br#"{"kind":"merchant_exit"}"#) => (
                "legacy",
                serde_json::from_str(&body).map_err(|_| bad("历史退保回执无效"))?,
            ),
            Some(_) => return Err(bad("该操作编号属于其他请求")),
            None if q.end => {
                sqlx::query("INSERT INTO commands(uid,nonce,fingerprint,result) VALUES(?,?,'ended-merchant-exit','{}')").bind(&u.id).bind(nonce).execute(&mut *tx).await?;
                ("ended", Value::Null)
            }
            None => ("unknown", Value::Null),
        }
    };
    tx.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"nonce":nonce,"status":state,"entry":entry}),
    ))
}

pub async fn audit(c: &mut SqliteConnection, mut emit: impl FnMut(Value)) -> Result<(i64, i64)> {
    let installed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='c2c_merchant_exits')").fetch_one(&mut *c).await?;
    if !installed {
        return Ok((0, 0));
    }
    let exits: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM c2c_merchant_exits")
        .fetch_one(&mut *c)
        .await?;
    let mut items=sqlx::query("WITH batches AS (
        SELECT b.exit_id,count(v.ad) n,coalesce(SUM(-v.hold_delta),0) amounts FROM c2c_exit_batches b
        LEFT JOIN c2c_ad_changes v ON v.batch=b.batch GROUP BY b.exit_id)
        SELECT x.owner,x.id ref,'exit_journal' flag FROM c2c_merchant_exits x LEFT JOIN batches b ON b.exit_id=x.id
        WHERE x.closed_ads<>coalesce(b.n,0) OR x.inventory<>coalesce(b.amounts,0) OR x.finished_ms<x.earliest_ms
        OR (x.state<>'done' AND NOT EXISTS(SELECT 1 FROM users u WHERE u.id=x.owner AND u.merchant='none'))
        OR (x.state='closing' AND NOT EXISTS(SELECT 1 FROM c2c_ad_cleanup j WHERE j.owner=x.owner))
        OR (x.state='held' AND EXISTS(SELECT 1 FROM c2c_ad_editions e WHERE e.owner=x.owner AND e.state IN ('online','paused')))
        OR (SELECT count(*) FROM movements m WHERE m.ref=x.id)<>CASE WHEN x.returned>0 THEN 2 ELSE 0 END
        OR (x.returned>0 AND (NOT EXISTS(SELECT 1 FROM movements m WHERE m.ref=x.id AND m.uid=x.owner AND m.asset='USDT'
            AND m.wallet='merchant_bond' AND m.free_delta=0 AND m.held_delta=-x.returned AND m.seq>x.first_seq AND m.seq<=x.last_seq)
          OR NOT EXISTS(SELECT 1 FROM movements m WHERE m.ref=x.id AND m.uid=x.owner AND m.asset='USDT'
            AND m.wallet='funding' AND m.held_delta=0 AND m.free_delta=x.returned AND m.seq>x.first_seq AND m.seq<=x.last_seq)))
        OR x.posted+coalesce((SELECT SUM(m.held_delta) FROM movements m WHERE m.uid=x.owner AND m.wallet='merchant_bond'
            AND m.asset='USDT' AND m.seq>x.first_seq AND m.seq<=coalesce(x.last_seq,9223372036854775807) AND m.ref<>x.id),0)
            <>coalesce(x.returned,(SELECT held FROM wallets WHERE uid=x.owner AND wallet='merchant_bond' AND asset='USDT'),0)
        UNION ALL SELECT x.owner,x.id,'exit_batch' FROM c2c_exit_batches b JOIN c2c_merchant_exits x ON x.id=b.exit_id
        WHERE NOT EXISTS(SELECT 1 FROM c2c_ad_changes v WHERE v.batch=b.batch) OR EXISTS(
          SELECT 1 FROM c2c_ad_changes v JOIN ads a ON a.id=v.ad WHERE v.batch=b.batch
          AND (v.action<>'exit' OR v.actor IS NOT x.owner OR a.owner<>x.owner))
        UNION ALL SELECT a.owner,o.id,'after_sale_hold' FROM c2c_reviews r
        JOIN p2p_orders o ON o.id=r.order_id JOIN ads a ON a.id=o.ad WHERE r.phase='after_sale' AND r.state='open'
        AND NOT EXISTS(SELECT 1 FROM c2c_open_after_sales h WHERE h.review=r.seq AND h.owner=a.owner)
        UNION ALL SELECT h.owner,CAST(h.review AS TEXT),'stale_after_sale' FROM c2c_open_after_sales h WHERE NOT EXISTS(
          SELECT 1 FROM c2c_reviews r JOIN p2p_orders o ON o.id=r.order_id JOIN ads a ON a.id=o.ad
          WHERE r.seq=h.review AND r.state='open' AND r.phase='after_sale' AND a.owner=h.owner)").fetch(c);
    let mut differences = 0;
    while let Some(r) = items.try_next().await? {
        differences += 1;
        emit(
            json!({"user":r.get::<&str,_>("owner"),"reference":r.get::<&str,_>("ref"),"checks":[r.get::<&str,_>("flag")]}),
        );
    }
    Ok((exits, differences))
}
