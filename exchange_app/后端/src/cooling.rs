use crate::{auth, core::*};
use axum::{
    Json,
    extract::{Query, State, rejection::QueryRejection},
    http::HeaderMap,
};
use ring::hmac;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

mod evidence;
pub use evidence::{install, ledger};
const KIND: &str = "trade_cooling";
const DAY: i64 = 86_400_000;
const PREVIEW: i64 = 60_000;
const REASON: &str = "合约冷静期撤回开仓委托";
type Reply = Result<Json<Value>>;

fn customer(u: &User) -> Result<()> {
    if u.role != "customer" {
        return Err(denied("仅顾客本人可设置交易冷静期"));
    }
    u.active()
}
fn check_market(m: &str) -> Result<()> {
    ensure(matches!(m, "futures" | "margin"), "选择合约开仓或杠杆借款")
}
fn check_days(d: i64) -> Result<()> {
    ensure(matches!(d, 1 | 3 | 7 | 30), "请选择 1、3、7 或 30 天")
}
pub async fn paused(c: &mut SqliteConnection, uid: &str, market: &str) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM trade_cooling WHERE uid=? AND market=? AND until_ms>?)",
    )
    .bind(uid)
    .bind(market)
    .bind(now_ms())
    .fetch_one(c)
    .await?)
}
pub async fn allow(c: &mut SqliteConnection, uid: &str, market: &str) -> Result<()> {
    let until:Option<i64>=sqlx::query_scalar("SELECT until_ms FROM trade_cooling WHERE uid=? AND market=? ORDER BY until_ms DESC LIMIT 1")
 .bind(uid).bind(market).fetch_optional(c).await?;
    if let Some(at) = until.filter(|n| *n > now_ms()) {
        let time = chrono::DateTime::from_timestamp_millis(at + 8 * 3_600_000)
            .map(|v| v.format("%Y-%m-%d %H:%M:%S").to_string())
            .unwrap_or_default();
        let what = if market == "futures" {
            "合约开仓冷静期内仅可减仓、保护持仓或降低杠杆"
        } else {
            "杠杆借款冷静期内暂停新增借款，仍可还款和使用自有余额交易"
        };
        return Err(denied(&format!("{what}，北京时间 {time} 结束")));
    }
    Ok(())
}

pub async fn status(c: &mut SqliteConnection, uid: &str) -> Result<Value> {
    let at = now_ms();
    let mut value = json!({"serverMs":at,"futures":null,"margin":null});
    for m in ["futures", "margin"] {
        if let Some(r)=sqlx::query("SELECT id,days,started_ms,until_ms FROM trade_cooling WHERE uid=? AND market=? AND until_ms>? ORDER BY until_ms DESC LIMIT 1")
    .bind(uid).bind(m).bind(at).fetch_optional(&mut *c).await?{
    value[m]=json!({"id":r.get::<&str,_>("id"),"market":m,"days":r.get::<i64,_>("days"),"startedMs":r.get::<i64,_>("started_ms"),"untilMs":r.get::<i64,_>("until_ms")})
  }
    }
    Ok(value)
}

// A digest pins every remaining quantity and collateral amount. Changes between
// preview and commit always invalidate the entire approval, even for equal totals.
const SUBJECTS: &str =
    "SELECT seq,'order' kind,id subject,symbol,side,remaining quantity,price,reserve,state prior
 FROM orders WHERE uid=?1 AND wallet='futures' AND venue='perp' AND intent='open' AND state='open'
 UNION ALL SELECT seq,'conditional',id,symbol,side,quantity,trigger_price,0,state
 FROM perp_conditional_orders WHERE uid=?1 AND state IN ('armed','queued') ORDER BY kind,seq";
fn line(
    kind: &str,
    subject: &str,
    symbol: &str,
    side: &str,
    q: i64,
    price: i64,
    held: i64,
    prior: &str,
) -> Value {
    json!({"kind":kind,"id":subject,"symbol":symbol,"side":side,"quantity":fmt(q),"price":fmt(price),"held":fmt(held),"state":prior})
}
fn item(r: &SqliteRow) -> Value {
    line(
        r.get("kind"),
        r.get("subject"),
        r.get("symbol"),
        r.get("side"),
        r.get("quantity"),
        r.get("price"),
        r.get("reserve"),
        r.get("prior"),
    )
}
fn impact(items: &[Value], released: i64) -> Value {
    let orders = items.iter().filter(|v| v["kind"] == "order").count();
    json!({"orders":orders,"conditions":items.len()-orders,"release":fmt(released),"fingerprint":digest(serde_json::to_string(items).unwrap().as_bytes())})
}
async fn inspect(c: &mut SqliteConnection, uid: &str, m: &str) -> Result<(Value, Vec<Value>, i64)> {
    let mut release = 0i64;
    let mut lines = Vec::new();
    if m == "futures" {
        for r in sqlx::query(SUBJECTS).bind(uid).fetch_all(&mut *c).await? {
            let held = r.get::<i64, _>("reserve");
            ensure(held >= 0, "委托冻结异常")?;
            release = release
                .checked_add(held)
                .ok_or_else(|| bad("冻结金额超出范围"))?;
            lines.push(item(&r));
        }
    }
    let mut summary = impact(&lines, release);
    if m == "futures" {
        let plans:Vec<(String,String,String,i64)>=sqlx::query_as("SELECT id,symbol,side,json_extract(progress,'$.revision') FROM twap_plans WHERE uid=? AND wallet='futures' AND intent='open' AND state IN('running','paused') ORDER BY seq").bind(uid).fetch_all(&mut *c).await?;
        if !plans.is_empty() {
            summary["twap"] = json!(plans);
        }
    }
    Ok((summary, lines, release))
}
fn seal(a: &App, h: &HeaderMap, v: &Value) -> Result<Vec<u8>> {
    serde_json::to_vec(&("trading-cooling-v1", a.environment(), auth::secret(h)?, v))
        .map_err(|_| bad("申请无法验证"))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    market: String,
    days: i64,
}
pub async fn preview(State(app): State<App>, h: HeaderMap, Json(q): Json<Selection>) -> Reply {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    customer(&u)?;
    auth::rate(&app, format!("cooling-preview:{}", u.id), 60)?;
    check_market(&q.market)?;
    check_days(q.days)?;
    allow(&mut tx, &u.id, &q.market).await?;
    let (summary, items, _) = inspect(&mut tx, &u.id, &q.market).await?;
    let at = now_ms();
    let terms = json!({"owner":u.id,"market":q.market,"days":q.days,"previewMs":at,"expiresMs":at+PREVIEW,"impact":summary});
    let stamp = hex::encode(hmac::sign(&app.market_cursor_key, &seal(&app, &h, &terms)?).as_ref());
    Ok(Json(
        json!({"terms":terms,"stamp":stamp,"items":items,"serverMs":at}),
    ))
}
fn receipt(
    id: &str,
    uid: &str,
    market: &str,
    days: i64,
    at: i64,
    summary: Value,
    movement: Option<i64>,
) -> Value {
    json!({"id":id,"kind":KIND,"owner":uid,"days":days,"market":market,"startedMs":at,"untilMs":at+days*DAY,"impact":summary,"movement":movement.map(|n|n.to_string())})
}
pub async fn confirm(
    a: &App,
    c: &mut SqliteConnection,
    u: &User,
    h: &HeaderMap,
    v: &Value,
    nonce: &str,
) -> Result<Value> {
    customer(u)?;
    let terms = &v["terms"];
    let stamp = text(v, "stamp", 64)?;
    ensure(
        v == &json!({"kind":KIND,"terms":terms,"stamp":stamp})
            && terms["owner"] == u.id
            && hmac::verify(
                &a.market_cursor_key,
                &seal(a, h, terms)?,
                &hex::decode(stamp).unwrap_or_default(),
            )
            .is_ok(),
        "冷静期确认与当前设备或账户不符，请重新预览",
    )?;
    let market = text(terms, "market", 16)?;
    check_market(market)?;
    let days = terms["days"].as_i64().unwrap_or(0);
    check_days(days)?;
    allow(c, &u.id, market).await?;
    let (summary, lines, released) = inspect(c, &u.id, market).await?;
    ensure(
        terms["impact"] == summary,
        "开仓委托已变化，请重新核对撤单明细",
    )?;
    let at = now_ms();
    ensure(
        terms["previewMs"]
            .as_i64()
            .is_some_and(|n| n <= at && at < n + PREVIEW),
        "预览已过期，请重新核对",
    )?;
    let key = id();
    let movement = change_recorded(
        c,
        &u.id,
        "futures",
        "USDT",
        (released, -released),
        &key,
        REASON,
    )
    .await?;
    let result = receipt(&key, &u.id, market, days, at, summary, movement);
    sqlx::query("INSERT INTO trade_cooling(id,uid,market,days,started_ms,until_ms,nonce,request,receipt,released,movement,order_tip,condition_tip,loan_tip,leverage_tip,margin_tip)
 SELECT ?,?,?,?,?,?,?,?,?,?,?,COALESCE((SELECT MAX(seq) FROM orders),0),COALESCE((SELECT MAX(seq) FROM perp_conditional_orders),0),
 COALESCE((SELECT MAX(seq) FROM margin_loan_events),0),COALESCE((SELECT MAX(seq) FROM position_leverage_changes),0),COALESCE((SELECT MAX(seq) FROM position_margin_changes),0)")
 .bind(&key).bind(&u.id).bind(market).bind(days).bind(at).bind(at+days*DAY).bind(nonce).bind(v.to_string()).bind(result.to_string()).bind(released).bind(movement)
 .execute(&mut *c).await?;
    if market == "futures" {
        crate::twap::stop(
            c,
            &u.id,
            Some("futures"),
            true,
            &format!("合约开仓冷静期 {key}"),
        )
        .await?;
        let sql = format!(
            "INSERT INTO trade_cooling_items(period,kind,subject,symbol,side,quantity,price,reserve,prior) SELECT ?2,kind,subject,symbol,side,quantity,price,reserve,prior FROM ({SUBJECTS}) ORDER BY kind,seq"
        );
        let n = sqlx::query(&sql)
            .bind(&u.id)
            .bind(&key)
            .execute(&mut *c)
            .await?
            .rows_affected();
        let changed=sqlx::query("UPDATE orders SET state='cancelled',reserve=0 WHERE uid=? AND wallet='futures' AND venue='perp' AND state='open' AND intent='open'").bind(&u.id).execute(&mut *c).await?.rows_affected();
        let plans=sqlx::query("UPDATE perp_conditional_orders SET state='cancelled',reason=?,updated_ms=? WHERE uid=? AND state IN ('armed','queued')").bind(REASON).bind(at).bind(&u.id).execute(&mut *c).await?.rows_affected();
        ensure(
            n == lines.len() as u64
                && n == changed + plans
                && result["impact"]["orders"] == changed,
            "冷静期撤单核对失败",
        )?;
    }
    audit(c, &u.id, KIND, &key, &format!("{market}/{days}")).await?;
    Ok(result)
}
pub async fn resolve(State(app): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let nonce = crate::api::command_nonce(&h)?;
    ensure(v["kind"] == KIND, "仅可核对交易冷静期申请")?;
    let hash = digest(v.to_string().as_bytes());
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let s = auth::command_session(&mut *tx, &h, nonce).await?;
    ensure(s.user.role == "customer", "仅顾客本人可以核对申请")?;
    let dead = format!("cooling-abandoned/{hash}");
    let item = match s.record {
        Some((k, _)) if k == dead => None,
        Some((k, body)) => Some(crate::api::stored_result(&k, &body, &hash)?),
        None => {
            auth::rate(&app, format!("cooling-resolve:{}", s.user.id), 40)?;
            sqlx::query("INSERT INTO commands(uid,nonce,fingerprint,result) VALUES(?,?,?,'null')")
                .bind(&s.user.id)
                .bind(nonce)
                .bind(dead)
                .execute(&mut *tx)
                .await?;
            None
        }
    };
    tx.commit().await?;
    Ok(Json(
        json!({"owner":s.user.id,"operation":nonce,"status":if item.is_some(){"posted"}else{"abandoned"},"item":item}),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    scope: Option<String>,
    uid: Option<String>,
    market: Option<String>,
    reference: Option<String>,
    active: Option<bool>,
    before: Option<i64>,
    limit: Option<usize>,
}
pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    q: std::result::Result<Query<Filter>, QueryRejection>,
) -> Reply {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let Query(q) = q.map_err(|_| bad("请检查冷静期记录查询条件"))?;
    let owner = match q.scope.as_deref().unwrap_or("mine") {
        "platform" => {
            u.admin()?;
            q.uid
        }
        "mine" if u.role == "customer" && q.uid.is_none() => Some(u.id.clone()),
        _ => return Err(denied("仅可查本人记录，平台查询需要管理员权限")),
    };
    let limit = q.limit.unwrap_or(20);
    ensure(
        (1..=60).contains(&limit)
            && q.before.is_none_or(|v| v > 0)
            && [owner.as_ref(), q.reference.as_ref()]
                .into_iter()
                .flatten()
                .all(|v| !v.is_empty() && v.len() <= 96),
        "请检查记录筛选条件",
    )?;
    if let Some(m) = &q.market {
        check_market(m)?;
    }
    let at = now_ms();
    let mut sql = String::from("SELECT seq,receipt FROM trade_cooling WHERE seq<?");
    for (k, filter) in [("uid", &owner), ("market", &q.market), ("id", &q.reference)] {
        if filter.is_some() {
            sql.push_str(&format!(" AND {k}=?"));
        }
    }
    if q.active.unwrap_or(false) {
        sql.push_str(" AND until_ms>?");
    }
    sql.push_str(" ORDER BY seq DESC LIMIT ?");
    let mut stmt = sqlx::query(&sql).bind(q.before.unwrap_or(i64::MAX));
    for p in [&owner, &q.market, &q.reference].into_iter().flatten() {
        stmt = stmt.bind(p);
    }
    if q.active.unwrap_or(false) {
        stmt = stmt.bind(at);
    }
    let rows = stmt.bind((limit + 1) as i64).fetch_all(&mut *tx).await?;
    let mut items = Vec::new();
    for r in rows.iter().take(limit) {
        let mut v: Value =
            serde_json::from_str(r.get("receipt")).map_err(|_| bad("冷静期记录有误"))?;
        v["seq"] = json!(r.get::<i64, _>("seq").to_string());
        items.push(v);
    }
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    let active = match owner.as_ref() {
        Some(id) => status(&mut tx, id).await?,
        None => Value::Null,
    };
    Ok(Json(
        json!({"owner":u.id,"scope":q.scope.as_deref().unwrap_or("mine"),"serverMs":at,"active":active,"items":items,"next":next}),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Detail {
    reference: String,
    scope: Option<String>,
    after: Option<i64>,
    limit: Option<usize>,
}
pub async fn details(
    State(app): State<App>,
    h: HeaderMap,
    q: std::result::Result<Query<Detail>, QueryRejection>,
) -> Reply {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let Query(q) = q.map_err(|_| bad("请检查冷静期撤单参数"))?;
    let platform = match q.scope.as_deref().unwrap_or("mine") {
        "platform" => {
            u.admin()?;
            true
        }
        "mine" if u.role == "customer" => false,
        _ => return Err(denied("仅顾客本人或管理员可查冷静期撤单记录")),
    };
    let limit = q.limit.unwrap_or(20);
    ensure(
        (1..=60).contains(&limit) && q.after.is_none_or(|v| v > 0),
        "分页范围无效",
    )?;
    let owner: String =
        sqlx::query_scalar("SELECT uid FROM trade_cooling WHERE id=? AND (uid=? OR ?)")
            .bind(&q.reference)
            .bind(&u.id)
            .bind(platform)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| bad("未找到可查询的冷静期回执"))?;
    let rows = sqlx::query(
        "SELECT * FROM trade_cooling_items WHERE period=? AND seq>? ORDER BY seq LIMIT ?",
    )
    .bind(&q.reference)
    .bind(q.after.unwrap_or(0))
    .bind((limit + 1) as i64)
    .fetch_all(&mut *tx)
    .await?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    let items: Vec<Value> = rows.iter().take(limit).map(item).collect();
    Ok(Json(
        json!({"owner":owner,"reference":q.reference,"items":items,"next":next}),
    ))
}
pub async fn card(c: &mut SqliteConnection, uid: &str, id: &str) -> Result<Option<Value>> {
    let Some(row) = sqlx::query(
        "SELECT market,days,started_ms,until_ms,receipt FROM trade_cooling WHERE id=? AND uid=?",
    )
    .bind(id)
    .bind(uid)
    .fetch_optional(c)
    .await?
    else {
        return Ok(None);
    };
    let v: Value = serde_json::from_str(row.get("receipt")).map_err(|_| bad("冷静期凭证不可用"))?;
    let at: i64 = row.get("started_ms");
    Ok(Some(
        json!({"state":row.get::<&str,_>("market"),"asset":"天","amount":row.get::<i64,_>("days").to_string(),"created":at/1000,"startedMs":at,"untilMs":row.get::<i64,_>("until_ms"),"orders":v["impact"]["orders"],"conditions":v["impact"]["conditions"]}),
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Connection;

    #[tokio::test]
    async fn same_account_distinct_expirations_release_only_the_due_market() -> Result<()> {
        let mut c = SqliteConnection::connect("sqlite::memory:").await?;
        sqlx::raw_sql("CREATE TABLE trade_cooling(uid TEXT,id TEXT,market TEXT,days INTEGER,started_ms INTEGER,until_ms INTEGER);").execute(&mut c).await?;
        let at = now_ms();
        for (market, end) in [("futures", at), ("margin", at + 1_000)] {
            sqlx::query("INSERT INTO trade_cooling VALUES('a','id',?,1,?,?)")
                .bind(market)
                .bind(end - DAY)
                .bind(end)
                .execute(&mut c)
                .await?;
        }
        allow(&mut c, "a", "futures").await?;
        assert!(allow(&mut c, "a", "margin").await.is_err());
        allow(&mut c, "b", "margin").await?;
        let v = status(&mut c, "a").await?;
        assert!(v["futures"].is_null() && v["margin"]["days"] == 1);
        tokio::time::sleep(std::time::Duration::from_millis(1010)).await;
        allow(&mut c, "a", "margin").await?;
        assert!(!paused(&mut c, "a", "margin").await?);
        assert!(status(&mut c, "a").await?["margin"].is_null());
        Ok(())
    }
    #[test]
    fn different_subjects_with_same_totals_are_not_interchangeable() {
        let first = line("order", "x", "ETH", "buy", SCALE, SCALE, 10, "open");
        let second = line("order", "y", "ETH", "buy", SCALE, SCALE, 10, "open");
        assert_ne!(impact(&[first], 10), impact(&[second], 10));
        assert_eq!(impact(&[], 0)["fingerprint"], digest(b"[]"));
        for days in [1, 3, 7, 30] {
            assert!(check_days(days).is_ok());
        }
        for days in [-1, 0, 2, 100, i64::MAX] {
            assert!(check_days(days).is_err());
        }
    }
}
