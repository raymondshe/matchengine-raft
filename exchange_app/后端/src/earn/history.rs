use super::*;
use crate::auth;
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::Deserialize;
type Reply = Result<Json<Value>>;
pub async fn overview(State(a): State<App>, h: HeaderMap) -> Reply {
    let mut tx = a.db.begin().await?;
    let c = &mut *tx;
    let u = auth::user(c, &h).await?;
    let admin = u.role == "admin";
    if admin {
        u.admin()?
    } else {
        ensure(u.role == "customer", "仅限顾客或管理员")?;
    }
    let time = now();
    let rows =
        sqlx::query("SELECT * FROM earn_products WHERE closed IS NULL ORDER BY start DESC,asset")
            .fetch_all(&mut *c)
            .await?;
    let mut products = Vec::new();
    for r in rows {
        let p = Product::from(&r);
        p.reserve(c).await?;
        let mut view = json!({"product":p.id,"asset":p.asset,"cap":fmt(p.cap),"personal":fmt(p.personal),"bps":p.bps,
             "start":p.start,"ends":p.ends,"revision":p.revision,"remaining":fmt(p.cap-p.principal),
             "state":if time>=p.ends{"settling"}else if !p.enabled{"paused"}else if p.cap==p.principal{"full"}else{"open"}});
        if admin {
            view["admin"] = json!(p.admin);
            view["budget"] = json!(fmt(p.budget));
            view["paid"] = json!(fmt(p.paid));
            view["principal"] = json!(fmt(p.principal));
            view["reserve"] = json!(fmt(p.budget - p.paid));
            view["holders"] = json!(
                sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM earn_positions WHERE product=? AND principal>0"
                )
                .bind(&p.id)
                .fetch_one(&mut *c)
                .await?
            );
        } else {
            let pos = Position::read(c, &p.id, &u.id).await?;
            let (pending, _) = pos.accrued(&p, time)?;
            view["roll"] = reinvest::overview(c, &p, &u.id, time).await?;
            view["position"] = json!({"principal":fmt(pos.principal),"paid":fmt(pos.paid),"pending":fmt(pending),
                "next":pos.due,"available":fmt(if p.enabled && time<p.ends{(p.cap-p.principal).min(p.personal-pos.principal)}else{0})});
        }
        products.push(view);
    }
    let mut funds = json!({});
    for coin in COINS {
        let funding = balance(c, &u.id, "funding", coin).await?.0;
        let spot = balance(c, &u.id, "spot", coin).await?.0;
        funds[coin] = json!({"funding":fmt(funding),"spot":fmt(spot)});
    }
    let sandbox_grant = if admin && a.sandbox {
        Some(crate::sandbox::profile(c, &u.id).await?)
    } else {
        None
    };
    tx.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"scope":if admin{"platform"}else{"mine"},"time":time,"funds":funds,"products":products,"sandboxGrant":sandbox_grant}),
    ))
}
const SELECT: &str = "SELECT e.*,p.asset,p.bps,p.start,p.ends,p.cap,p.personal,p.budget,m.reason AS roll_reason FROM earn_events e JOIN earn_products p ON p.id=e.product LEFT JOIN earn_roll_postings m ON m.event=e.seq";
fn item(r: &SqliteRow, admin: bool) -> Value {
    let op = r.get::<&str, _>("op");
    let n = r.get::<i64, _>("amount");
    let reward = r.get::<i64, _>("reward");
    let movement = |k: &str| r.get::<Option<i64>, _>(k).map(|n| n.to_string());
    let mut out = json!({"seq":r.get::<i64,_>("seq").to_string(),"id":r.get::<&str,_>("id"),"state":op,
        "product":r.get::<&str,_>("product"),"asset":r.get::<&str,_>("asset"),"owner":r.get::<&str,_>("uid"),
        "created":r.get::<i64,_>("created"),"through":r.get::<i64,_>("through"),"bps":r.get::<i64,_>("bps"),
        "start":r.get::<i64,_>("start"),"ends":r.get::<i64,_>("ends"),"account":r.get::<&str,_>("account"),
        "amount":fmt(if matches!(op,"collect"|"reward"){reward}else{n}),"reward":fmt(reward),"principalAfter":fmt(r.get("principal")),"paidAfter":fmt(r.get("paid")),
        "debit":movement("debit"),"credit":movement("credit"),"rewardCredit":movement("reward_credit")});
    if let Some(reason) = r.get::<Option<&str>, _>("roll_reason") {
        out["roll"] = json!({"amount":fmt(n),"spot":fmt(reward-n),"reason":reason});
    }
    if admin || matches!(op, "publish" | "close" | "pause" | "resume") {
        out["rewardDebit"] = json!(movement("reward_debit"));
        out["budget"] = json!(fmt(r.get("budget")));
        out["cap"] = json!(fmt(r.get("cap")));
        out["personal"] = json!(fmt(r.get("personal")));
    }
    out
}
pub(super) async fn one(
    c: &mut SqliteConnection,
    uid: &str,
    key: &str,
    admin: bool,
) -> Result<Option<Value>> {
    Ok(sqlx::query(&format!("{SELECT} WHERE e.id=? AND e.uid=?"))
        .bind(key)
        .bind(uid)
        .fetch_optional(c)
        .await?
        .map(|r| item(&r, admin)))
}
pub async fn support_card(c: &mut SqliteConnection, uid: &str, key: &str) -> Result<Option<Value>> {
    let mut r = one(c, uid, key, false).await?;
    if let Some(obj) = r.as_mut().and_then(Value::as_object_mut) {
        // The agent needs the specific posting, not the customer's aggregate position.
        obj.remove("principalAfter");
        obj.remove("paidAfter");
    }
    Ok(r)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    scope: Option<String>,
    uid: Option<String>,
    id: Option<String>,
    product: Option<String>,
    asset: Option<String>,
    op: Option<String>,
    before: Option<String>,
    request: Option<String>,
}
pub async fn events(State(a): State<App>, h: HeaderMap, Query(q): Query<Page>) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let admin = match q.scope.as_deref().unwrap_or("mine") {
        "mine" => {
            ensure(
                q.uid.is_none() && matches!(u.role.as_str(), "customer" | "admin"),
                "仅可查询本人的活期凭证",
            )?;
            false
        }
        "platform" => {
            u.admin()?;
            true
        }
        _ => return Err(bad("记录范围无效")),
    };
    let uid = if !admin || q.request.is_some() {
        Some(u.id.clone())
    } else {
        q.uid
    };
    let before = if let Some(s) = q.before {
        s.parse::<i64>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| bad("分页位置错误"))?
    } else {
        i64::MAX
    };
    let mut builder = sqlx::QueryBuilder::<sqlx::Sqlite>::new(SELECT);
    builder.push(" WHERE e.seq<").push_bind(before);
    for (col, term) in [
        ("e.uid", uid),
        ("e.id", q.id),
        ("e.product", q.product),
        ("e.op", q.op),
        ("p.asset", q.asset),
        ("e.nonce", q.request),
    ] {
        if let Some(s) = term {
            ensure(!s.is_empty() && s.len() <= 96, "查询条件无效")?;
            builder.push(" AND ").push(col).push("=").push_bind(s);
        }
    }
    let rows = builder
        .push(" ORDER BY e.seq DESC LIMIT 21")
        .build()
        .fetch_all(&mut *tx)
        .await?;
    let next = (rows.len() > 20).then(|| rows[19].get::<i64, _>("seq").to_string());
    let items = rows
        .iter()
        .take(20)
        .map(|r| item(r, admin))
        .collect::<Vec<_>>();
    tx.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"items":items,"next":next,"scope":if admin{"platform"}else{"mine"}}),
    ))
}
// On an unknown outcome, either fetch the posted receipt or reserve the exact
// nonce as cancelled under the same write lock used by the original command.
pub async fn resolve(State(a): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let nonce = crate::api::command_nonce(&h)?;
    let op = choice(
        &v,
        "kind",
        &[
            "earn_subscribe",
            "earn_redeem",
            "earn_collect",
            "earn_auto",
            "earn_reinvest",
            "earn_publish",
            "earn_pause",
            "earn_resume",
        ],
    )?;
    let expected = digest(v.to_string().as_bytes());
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let session = auth::command_session(&mut *tx, &h, nonce).await?;
    let u = session.user;
    if matches!(op, "earn_publish" | "earn_pause" | "earn_resume") {
        u.admin()?
    } else {
        ensure(u.role == "customer", "仅限顾客查询活期请求")?
    }
    let tag = format!("earn-abandoned/{expected}");
    let item = match session.record {
        Some((key, _)) if key == tag => None,
        Some((key, body)) => Some(crate::api::stored_result(&key, &body, &expected)?),
        None => {
            auth::rate(&a, format!("earn-resolution:{}", u.id), 48)?;
            sqlx::query("INSERT INTO commands(uid,nonce,fingerprint,result) VALUES(?,?,?,'null')")
                .bind(&u.id)
                .bind(nonce)
                .bind(tag)
                .execute(&mut *tx)
                .await?;
            None
        }
    };
    tx.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"operation":nonce,"status":if item.is_some(){"posted"}else{"abandoned"},"item":item}),
    ))
}
