//! Opt-in investment of this product's newly settled rewards only.
//! All checks and wallet legs run under the original immediate writer.
use super::*;
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::Deserialize;

pub(super) const TABLES: &str = "SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN ('earn_roll_rules','earn_roll_postings')";
pub(super) const USED: &str = "SELECT EXISTS(SELECT 1 FROM audit WHERE action='savings_auto')
 OR EXISTS(SELECT 1 FROM movements WHERE reason='活期奖励复投')
 OR EXISTS(SELECT 1 FROM earn_events WHERE op IN ('reward','collect') AND amount>0)";
pub(super) async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n = sqlx::query_scalar::<_, i64>(TABLES)
        .fetch_one(&mut *c)
        .await?;
    ensure(
        n == 2
            || (n == 0
                && !sqlx::query_scalar::<_, bool>(USED)
                    .fetch_one(&mut *c)
                    .await?),
        "活期复投记录不完整，请核对原账本",
    )?;
    sqlx::raw_sql(include_str!("../../earn_reinvest.sql"))
        .execute(c)
        .await?;
    Ok(())
}

const STALE: &str = "持仓或复投授权已变化，请刷新后重新确认";
async fn generation(c: &mut SqliteConnection, uid: &str) -> Result<i64> {
    sqlx::query_scalar("SELECT generation FROM account_devices WHERE uid=?")
        .bind(uid)
        .fetch_optional(c)
        .await?
        .ok_or_else(|| bad("请重新验证登录设备"))
}
pub(super) async fn latest(c: &mut SqliteConnection, p: &Product, uid: &str) -> Result<i64> {
    Ok(
        sqlx::query_scalar(
            "SELECT coalesce(max(seq),0) FROM earn_events WHERE product=? AND uid=?",
        )
        .bind(&p.id)
        .bind(uid)
        .fetch_one(c)
        .await?,
    )
}
const RULE:&str="SELECT r.*,p.asset,p.ends,
  coalesce((SELECT sum(e.amount) FROM earn_roll_postings m JOIN earn_events e ON e.seq=m.event WHERE m.rule=r.seq),0) used,
  NOT EXISTS(SELECT 1 FROM earn_events t WHERE t.product=r.product AND t.uid=r.uid AND t.seq>r.anchor AND t.principal=0 AND t.op IN ('mature','redeem')) same_lot
  FROM earn_roll_rules r JOIN earn_products p ON p.id=r.product";
async fn last(c: &mut SqliteConnection, p: &Product, uid: &str) -> Result<Option<SqliteRow>> {
    Ok(sqlx::query(&format!(
        "{RULE} WHERE r.product=? AND r.uid=? ORDER BY r.seq DESC LIMIT 1"
    ))
    .bind(&p.id)
    .bind(uid)
    .fetch_optional(c)
    .await?)
}
fn receipt(r: &SqliteRow) -> Value {
    let n = r.get::<i64, _>("ceiling");
    json!({"id":r.get::<&str,_>("id"),"seq":r.get::<i64,_>("seq").to_string(),"state":"auto",
 "product":r.get::<&str,_>("product"),"owner":r.get::<&str,_>("uid"),"asset":r.get::<&str,_>("asset"),
 "created":r.get::<i64,_>("created"),"ends":r.get::<i64,_>("ends"),"limit":fmt(n),"enabled":n>0,
 "previous":r.get::<Option<&str>,_>("previous"),"latest":r.get::<i64,_>("latest").to_string(),"revision":r.get::<i64,_>("revision")})
}
pub(super) async fn overview(
    c: &mut SqliteConnection,
    p: &Product,
    uid: &str,
    t: i64,
) -> Result<Value> {
    let head = latest(c, p, uid).await?.to_string();
    let Some(r) = last(c, p, uid).await? else {
        return Ok(
            json!({"latest":head,"id":null,"state":"off","limit":"0","used":"0","left":"0"}),
        );
    };
    let limit = r.get::<i64, _>("ceiling");
    let used = r.get::<i64, _>("used");
    ensure(used <= limit, "复投累计超过授权")?;
    let state = if limit == 0 {
        "off"
    } else if !r.get::<bool, _>("same_lot") || p.ends <= t {
        "ended"
    } else if r.get::<i64, _>("generation") != generation(c, uid).await? {
        "device"
    } else if used >= limit {
        "limit"
    } else {
        "enabled"
    };
    Ok(
        json!({"latest":head,"id":r.get::<&str,_>("id"),"state":state,"limit":fmt(limit),"used":fmt(used),"left":fmt(limit-used)}),
    )
}
pub(super) async fn authorize(
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    nonce: &str,
) -> Result<Value> {
    ensure(
        u.role == "customer" && u.id != POOL,
        "仅持仓本人可以设置复投",
    )?;
    let time = now();
    let p = Product::read(c, text(v, "product", 36)?).await?;
    let enabled = v["enabled"]
        .as_bool()
        .ok_or_else(|| bad("请选择开启或关闭复投"))?;
    let limit = if enabled {
        number(v, "limit")?
    } else {
        ensure(v["limit"] == "0", "关闭复投时额度应为零")?;
        0
    };
    let pos = Position::read(c, &p.id, &u.id).await?;
    let prev = overview(c, &p, &u.id, time).await?;
    ensure(
        v.get("previous") == Some(&prev["id"])
            && v["latest"] == prev["latest"]
            && integer(v, "revision")? == p.revision
            && time >= p.updated
            && time < p.ends
            && pos.principal > 0
            && pos.due == pos.next(&p),
        STALE,
    )?;
    if enabled {
        u.active()?;
        native_deposits::asset_available(c, &p.asset).await?;
        ensure(
            p.enabled && limit > 0 && limit <= p.personal,
            "请核对本期状态与复投累计上限",
        )?;
        ensure(prev["state"] != "enabled", "请先关闭本次授权再设置新额度")?;
    } else {
        ensure(prev["state"] == "enabled", "当前无需关闭自动复投")?
    }
    let generation = generation(c, &u.id).await?;
    let id = id();
    let anchor: i64 = sqlx::query_scalar("SELECT max(seq) FROM earn_events WHERE product=?")
        .bind(&p.id)
        .fetch_one(&mut *c)
        .await?;
    let head = latest(c, &p, &u.id).await?;
    sqlx::query("INSERT INTO earn_roll_rules(id,product,uid,nonce,previous,anchor,latest,ceiling,generation,revision,created) VALUES(?,?,?,?,?,?,?,?,?,?,?)")
 .bind(&id).bind(&p.id).bind(&u.id).bind(nonce).bind(prev["id"].as_str()).bind(anchor).bind(head).bind(limit)
 .bind(generation).bind(p.revision).bind(time).execute(&mut *c).await?;
    audit(c, &u.id, "savings_auto", &id, &p.id).await?;
    let row = sqlx::query(&format!("{RULE} WHERE r.id=?"))
        .bind(&id)
        .fetch_one(c)
        .await?;
    Ok(receipt(&row))
}

pub(super) struct Plan {
    pub amount: i64,
    pub rule: Option<i64>,
    pub reason: &'static str,
}
pub(super) fn allocation(
    reward: i64,
    remaining: i64,
    personal: i64,
    left: i64,
) -> (i64, &'static str) {
    let amount = reward.min(remaining).min(personal).min(left);
    (
        amount,
        if amount == reward {
            "applied"
        } else if amount == left {
            "limit"
        } else if amount == personal {
            "personal"
        } else {
            "capacity"
        },
    )
}
pub(super) async fn decide(
    c: &mut SqliteConnection,
    p: &Product,
    x: &Position,
    a: &Action<'_>,
    reward: i64,
) -> Result<Option<Plan>> {
    if a.op == "reinvest" {
        ensure(
            p.enabled
                && a.amount > 0
                && a.amount <= reward
                && a.amount <= p.cap - p.principal
                && a.amount <= p.personal - x.principal,
            "待领奖励或剩余额度不足，请刷新后重新确认",
        )?;
        return Ok(Some(Plan {
            amount: a.amount,
            rule: None,
            reason: "manual",
        }));
    }
    if a.op != "reward" {
        return Ok(None);
    }
    let Some(row) = last(c, p, a.uid).await? else {
        return Ok(None);
    };
    let limit = row.get::<i64, _>("ceiling");
    if limit == 0 || !row.get::<bool, _>("same_lot") {
        return Ok(None);
    }
    let used = row.get::<i64, _>("used");
    ensure(
        used <= limit && row.get::<i64, _>("created") <= a.time,
        "复投授权异常",
    )?;
    let (amount, reason) = if !p.enabled {
        (0, "paused")
    } else if used == limit {
        (0, "limit")
    } else if sqlx::query_scalar::<_, bool>(
        "SELECT banned OR frozen OR role<>'customer' FROM users WHERE id=?",
    )
    .bind(a.uid)
    .fetch_one(&mut *c)
    .await?
    {
        (0, "restricted")
    } else if row.get::<i64, _>("generation") != generation(c, a.uid).await? {
        (0, "device")
    } else if let Some(n) = crate::native_nodes::network_for(&p.asset)
        && native_deposits::network_held(c, n).await?
    {
        (0, "asset")
    } else {
        allocation(
            reward,
            p.cap - p.principal,
            p.personal - x.principal,
            limit - used,
        )
    };
    Ok(Some(Plan {
        amount,
        rule: Some(row.get("seq")),
        reason,
    }))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    scope: Option<String>,
    uid: Option<String>,
    product: Option<String>,
    before: Option<i64>,
}
pub async fn history(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<Filter>,
) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    let u = crate::auth::user(&mut tx, &h).await?;
    let (scope, uid) = match (q.scope.as_deref().unwrap_or("mine"), q.uid.as_deref()) {
        ("mine", None) if u.role == "customer" => ("mine", Some(u.id.as_str())),
        ("platform", id) => {
            u.admin()?;
            ("platform", id)
        }
        _ => return Err(denied("仅本人或管理员可查复投授权")),
    };
    ensure(
        q.before.is_none_or(|s| s > 0)
            && uid.is_none_or(|id| !id.is_empty() && id.len() <= 96)
            && q.product.as_ref().is_none_or(|s| s.len() == 36),
        "请核对筛选条件",
    )?;
    crate::auth::rate(&a, format!("earn-rules:{}", u.id), 80)?;
    let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(RULE);
    query
        .push(" WHERE r.seq<")
        .push_bind(q.before.unwrap_or(i64::MAX));
    if let Some(id) = uid {
        query.push(" AND r.uid=").push_bind(id);
    }
    if let Some(id) = &q.product {
        query.push(" AND r.product=").push_bind(id);
    }
    let rows = query
        .push(" ORDER BY r.seq DESC LIMIT 21")
        .build()
        .fetch_all(&mut *tx)
        .await?;
    let items: Vec<_> = rows
        .iter()
        .take(20)
        .map(|r| {
            let mut value = receipt(r);
            value["used"] = json!(fmt(r.get("used")));
            value
        })
        .collect();
    let next = (rows.len() > 20).then(|| items[19]["seq"].clone());
    Ok(Json(
        json!({"owner":u.id,"scope":scope,"items":items,"next":next}),
    ))
}
