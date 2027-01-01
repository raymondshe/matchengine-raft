use crate::{auth, c2c_market, core::*};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use futures_util::TryStreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

const CARD:&str="SELECT e.seq,e.ad,e.owner,e.listing,e.edition,e.revision,e.state,e.minutes,n.remarks,n.auto_reply,l.min_completed,l.max_completed,
    f.bps,s.asof,s.rate,s.source,a.side,a.price,a.minimum,a.maximum,a.created,CASE e.state WHEN 'paused' THEN e.planned ELSE a.remaining END quantity,
    EXISTS(SELECT 1 FROM c2c_ad_cleanup j WHERE j.owner=e.owner) cleaning, (SELECT group_concat(channel) FROM c2c_ad_channels WHERE ad=e.ad) methods
    FROM c2c_ad_editions e JOIN ads a ON a.id=e.ad LEFT JOIN c2c_ad_notes n ON n.ad=e.ad LEFT JOIN c2c_ad_limits l ON l.ad=e.ad LEFT JOIN c2c_float_ads f ON f.ad=e.ad LEFT JOIN c2c_price_samples s ON s.asof=f.applied";
fn card(r: &SqliteRow) -> Value {
    let (codes, label) = c2c_market::public_methods(r.get("methods"));
    let mut item = json!({"id":r.get::<&str,_>("ad"),"listing":r.get::<&str,_>("listing"),"owner":r.get::<&str,_>("owner"),
        "edition":r.get::<i64,_>("edition"),"revision":r.get::<i64,_>("revision"),"status":r.get::<&str,_>("state"),"side":r.get::<&str,_>("side"),
        "price":fmt(r.get("price")),"minimum":fmt(r.get("minimum")),"maximum":fmt(r.get("maximum")),"quantity":fmt(r.get("quantity")),
        "cleanupPending":r.get::<bool,_>("cleaning"),"paymentMinutes":r.get::<i64,_>("minutes"),"methods":codes,"method":label,"created":r.get::<i64,_>("created")});
    if r.get::<Option<i64>, _>("bps").is_some() {
        crate::c2c_floating::Price::from_row(r).attach(&mut item);
    }
    crate::c2c_experience::Limits::from_row(r).attach(&mut item);
    crate::c2c_ad_notes::Notes::from_row(r).attach(&mut item, false);
    item
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    owner: Option<String>,
    state: Option<String>,
    before: Option<String>,
    limit: Option<usize>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    before: Option<i64>,
    limit: Option<usize>,
}
fn page_size(n: Option<usize>) -> Result<usize> {
    let n = n.unwrap_or(20);
    ensure((1..=50).contains(&n), "每页可读取 1 至 50 条")?;
    Ok(n)
}
pub(crate) fn authorize(u: &User, owner: &str) -> Result<()> {
    if u.role == "customer" && u.id == owner {
        return Ok(());
    }
    if u.role == "admin" {
        return u.admin();
    }
    Err(Error(StatusCode::NOT_FOUND, "没有可查询的商家记录".into()))
}
pub async fn catalog(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<Catalog>,
) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    let owner = q.owner.as_deref().unwrap_or(&u.id);
    authorize(&u, owner)?;
    let n = page_size(q.limit)?;
    let anchor = if let Some(ad) = q.before {
        sqlx::query_scalar("SELECT seq FROM c2c_ad_editions WHERE ad=? AND owner=?")
            .bind(ad)
            .bind(owner)
            .fetch_optional(&mut *c)
            .await?
            .ok_or_else(|| bad("广告翻页位置无效"))?
    } else {
        i64::MAX
    };
    let state = q.state.as_deref().unwrap_or("all");
    ensure(
        matches!(state, "all" | "online" | "paused" | "closed"),
        "广告状态无效",
    )?;
    let filter = if state == "all" {
        ""
    } else {
        " AND e.state=?4"
    };
    let sql = format!(
        "{CARD} WHERE e.owner=?1 AND e.state<>'retired' AND e.seq<?2 {filter} ORDER BY e.seq DESC LIMIT ?3"
    );
    let mut query = sqlx::query(&sql)
        .bind(owner)
        .bind(anchor)
        .bind((n + 1) as i64);
    if state != "all" {
        query = query.bind(state);
    }
    let rows = query.fetch_all(&mut *c).await?;
    let next = (rows.len() > n).then(|| rows[n - 1].get::<&str, _>("ad"));
    let items: Vec<_> = rows.iter().take(n).map(card).collect();
    Ok(Json(json!({"owner":owner,"items":items,"next":next})))
}
pub async fn details(
    State(app): State<App>,
    h: HeaderMap,
    Path(ad): Path<String>,
    Query(q): Query<History>,
) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    let missing = || Error(StatusCode::NOT_FOUND, "没有可查询的商家广告".into());
    let (listing, owner): (String, String) =
        sqlx::query_as("SELECT listing,owner FROM c2c_ad_editions WHERE ad=?")
            .bind(ad)
            .fetch_optional(&mut *c)
            .await?
            .ok_or_else(missing)?;
    authorize(&u, &owner)?;
    let head = sqlx::query(&format!("{CARD} WHERE e.listing=? AND e.state<>'retired'"))
        .bind(&listing)
        .fetch_one(&mut *c)
        .await?;
    let mut current = card(&head);
    let is_owner = u.id == owner && u.role == "customer";
    crate::c2c_ad_notes::Notes::from_row(&head).attach(&mut current, is_owner);
    if is_owner {
        let private:Vec<(String,String)>=sqlx::query_as("SELECT m.channel,COALESCE(p.details,a.payinfo) FROM c2c_ad_channels m JOIN ads a ON a.id=m.ad LEFT JOIN c2c_ad_payment p ON p.ad=m.ad AND p.channel=m.channel WHERE m.ad=?")
            .bind(head.get::<&str,_>("ad")).fetch_all(&mut *c).await?;
        current["payAccounts"] = json!(
            private
                .into_iter()
                .collect::<std::collections::BTreeMap<_, _>>()
        );
        let methods=sqlx::query("SELECT x.channel,p.id,p.revision,p.removed_ms FROM c2c_ad_payees x JOIN c2c_payees p ON p.id=x.method WHERE x.ad=?")
            .bind(head.get::<&str,_>("ad")).fetch_all(&mut *c).await?;
        if !methods.is_empty() {
            let mut refs = json!({});
            for r in methods {
                refs[r.get::<&str, _>("channel")] = json!({"id":r.get::<&str,_>("id"),"revision":r.get::<i64,_>("revision"),"removed":r.get::<Option<i64>,_>("removed_ms").is_some()});
            }
            current["payMethods"] = refs;
        }
    }
    let n = page_size(q.limit)?;
    if let Some(before) = q.before {
        let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM c2c_ad_changes WHERE listing=? AND revision=?)",
        )
        .bind(&listing)
        .bind(before)
        .fetch_one(&mut *c)
        .await?;
        ensure(valid, "版本翻页位置无效")?;
    }
    let rows=sqlx::query("SELECT h.*,n.remarks,n.auto_reply,l.min_completed,l.max_completed,f.bps,s.asof,s.rate,s.source FROM c2c_ad_changes h LEFT JOIN c2c_ad_notes n ON n.ad=h.ad LEFT JOIN c2c_float_change_rates z ON z.listing=h.listing AND z.revision=h.revision LEFT JOIN c2c_float_ads f ON f.ad=h.ad LEFT JOIN c2c_price_samples s ON s.asof=z.sample LEFT JOIN c2c_ad_limits l ON l.ad=h.ad WHERE h.listing=? AND h.revision<? ORDER BY h.revision DESC LIMIT ?")
        .bind(&listing).bind(q.before.unwrap_or(i64::MAX)).bind((n+1) as i64).fetch_all(&mut *c).await?;
    let next = (rows.len() > n).then(|| rows[n - 1].get::<i64, _>("revision"));
    let history:Vec<_>=rows.iter().take(n).map(|r|{let mut item=json!({"revision":r.get::<i64,_>("revision"),"ad":r.get::<&str,_>("ad"),"action":r.get::<&str,_>("action"),
        "status":r.get::<&str,_>("state"),"before":fmt(r.get("before_qty")),"quantity":fmt(r.get("quantity")),"price":fmt(r.get("price")),
        "minimum":fmt(r.get("minimum")),"maximum":fmt(r.get("maximum")),"paymentMinutes":r.get::<i64,_>("minutes"),
        "holdDelta":fmt(r.get("hold_delta")),"reference":r.get::<&str,_>("ref"),"at":r.get::<i64,_>("at_ms")});if r.get::<Option<i64>,_>("asof").is_some(){crate::c2c_floating::Price::from_row(r).attach(&mut item); }crate::c2c_experience::Limits::from_row(r).attach(&mut item);crate::c2c_ad_notes::Notes::from_row(r).attach(&mut item,is_owner);item}).collect();
    Ok(Json(
        json!({"owner":owner,"current":current,"history":history,"next":next}),
    ))
}
pub async fn audit(c: &mut SqliteConnection, emit: &mut impl FnMut(Value)) -> Result<(i64, i64)> {
    let tables:i64=sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN ('c2c_ad_editions','c2c_ad_changes')").fetch_one(&mut *c).await?;
    if tables == 0 {
        return Ok((0, 0));
    }
    ensure(tables == 2, "广告版本核账表不完整")?;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM c2c_ad_changes")
        .fetch_one(&mut *c)
        .await?;
    let mut differences = 0;
    let has_float: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='c2c_float_ads')")
            .fetch_one(&mut *c)
            .await?;
    let price_mismatch = if has_float {
        "(v.price<>a.price AND NOT EXISTS(SELECT 1 FROM c2c_float_ads f WHERE f.ad=a.id))"
    } else {
        "v.price<>a.price"
    };
    let checks=format!("SELECT a.owner,a.id ad,'ad_edition' flag FROM ads a LEFT JOIN c2c_ad_editions e ON e.ad=a.id
        WHERE e.ad IS NULL OR e.owner<>a.owner OR a.active<>(e.state='online') OR (e.state<>'online' AND a.remaining<>0)
        OR NOT EXISTS(SELECT 1 FROM c2c_ad_editions h WHERE h.listing=e.listing AND h.state<>'retired' AND h.owner=e.owner)
        OR (e.revision>1 AND NOT EXISTS(SELECT 1 FROM c2c_ad_changes v WHERE v.listing=e.listing AND v.revision=e.revision AND v.ad=e.ad))
        UNION ALL SELECT e.owner,v.ad,'ad_change' FROM c2c_ad_changes v JOIN c2c_ad_editions e ON e.ad=v.ad JOIN ads a ON a.id=v.ad
        WHERE v.listing<>e.listing OR {price_mismatch} OR v.minimum<>a.minimum OR v.maximum<>a.maximum OR v.minutes<>e.minutes
        OR (v.revision>1 AND NOT EXISTS(SELECT 1 FROM c2c_ad_changes p WHERE p.listing=v.listing AND p.revision=v.revision-1 AND p.state=v.previous_state))
        OR v.hold_delta<>(CASE WHEN a.side='sell' AND v.state='online' THEN v.quantity ELSE 0 END-CASE WHEN a.side='sell' AND v.previous_state='online' THEN v.before_qty ELSE 0 END)
        OR (SELECT count(*)<>(v.hold_delta<>0) OR
               count(*) FILTER (WHERE m.uid=e.owner AND m.held_delta=v.hold_delta AND m.free_delta=-v.hold_delta)<>(v.hold_delta<>0)
            FROM movements m WHERE m.ref=v.ref AND m.wallet='funding' AND m.asset='USDT')");
    let mut rows = sqlx::query(&checks).fetch(c);
    while let Some(r) = rows.try_next().await? {
        differences += 1;
        emit(
            json!({"user":r.get::<&str,_>("owner"),"ad":r.get::<&str,_>("ad"),"checks":[r.get::<&str,_>("flag")]}),
        );
    }
    Ok((count, differences))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Operation {
    action: String,
    target: String,
    #[serde(default)]
    end: bool,
}

pub async fn receipt(
    State(app): State<App>,
    h: HeaderMap,
    Json(q): Json<Operation>,
) -> Result<Json<Value>> {
    let nonce = crate::api::command_nonce(&h)?;
    ensure(
        matches!(
            q.action.as_str(),
            "publish" | "edit" | "pause" | "resume" | "close"
        ) && (if q.action == "publish" {
            q.target.is_empty()
        } else {
            !q.target.is_empty() && q.target.len() <= 64
        }),
        "广告操作标识无效",
    )?;
    let mut tx = if q.end {
        app.writer.begin_with("BEGIN IMMEDIATE").await?
    } else {
        app.db.begin().await?
    };
    let u = auth::user(&mut tx, &h).await?;
    ensure(u.role == "customer", "请使用商家账户")?;
    let stored: Option<String> =
        sqlx::query_scalar("SELECT result FROM commands WHERE uid=? AND nonce=?")
            .bind(&u.id)
            .bind(nonce)
            .fetch_optional(&mut *tx)
            .await?;
    let (status, entry) = if let Some(stored) = stored {
        let original: Value = serde_json::from_str(&stored).map_err(|_| bad("广告操作回执无效"))?;
        ensure(
            original["adAction"] == q.action && original["target"] == q.target,
            "此操作编号属于其他请求",
        )?;
        if original["ended"] == true {
            ("ended", Value::Null)
        } else {
            ("posted", original)
        }
    } else if q.end {
        // The same writer serializes ending an uncertain request and its original submission.
        let result = json!({"adAction":q.action,"target":q.target,"ended":true});
        sqlx::query(
            "INSERT INTO commands(uid,nonce,fingerprint,result) VALUES(?,?,'ended-c2c-ad',?)",
        )
        .bind(&u.id)
        .bind(nonce)
        .bind(result.to_string())
        .execute(&mut *tx)
        .await?;
        ("ended", Value::Null)
    } else {
        ("unknown", Value::Null)
    };
    tx.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"nonce":nonce,"action":q.action,"target":q.target,"status":status,"entry":entry}),
    ))
}
