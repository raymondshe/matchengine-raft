use super::*;
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::Deserialize;

const READ: &str = "SELECT p.*,json_array(p.order_id,p.uid,p.symbol,p.is_long,p.quantity,p.working,p.reference,p.take_price,p.stop_price,p.fee_revision,p.stp,p.created_ms) approval,f.price first_price,f.created*1000+COALESCE(f.subsecond_ms,0) first_ms FROM perp_entry_exits p LEFT JOIN fills f ON f.seq=p.first_fill";

async fn describe(c: &mut SqliteConnection, p: &SqliteRow) -> Result<Value> {
    let attempts=sqlx::query("SELECT a.*, (SELECT count(*) FROM perp_entry_lots l WHERE l.attempt=a.seq AND l.child IS NOT NULL) children
            FROM perp_entry_attempts a WHERE a.parent=? ORDER BY a.seq").bind(p.get::<i64,_>("seq")).fetch_all(&mut *c).await?;
    let attempts:Vec<_>=attempts.iter().map(|a| json!({"leg":a.get::<&str,_>("leg"),"price":fmt(a.get("price")),"atMs":a.get::<i64,_>("observed_ms"),
        "fillSeq":a.get::<Option<i64>,_>("fill_seq").map(|n|n.to_string()),"bound":a.get::<Option<i64>,_>("bound").map(fmt),
        "state":a.get::<&str,_>("state"),"filled":fmt(a.get("filled")),"children":a.get::<i64,_>("children"),"reason":a.get::<&str,_>("reason")})).collect();
    let protection: Option<(i64, Option<i64>)> =
        sqlx::query_as("SELECT bps,revision FROM exit_spread_terms WHERE entry=?")
            .bind(p.get::<i64, _>("seq"))
            .fetch_optional(&mut *c)
            .await?;
    let rule = match protection {
        Some((bps, revision)) => {
            super::super::spread::report(c, p.get("order_id"), Some(bps), revision).await?
        }
        None => Value::Null,
    };
    Ok(
        json!({"exitProtection":rule,"id":p.get::<&str,_>("order_id"),"owner":p.get::<&str,_>("uid"),"symbol":p.get::<&str,_>("symbol"),"side":if p.get::<bool,_>("is_long"){"long"}else{"short"},
        "quantity":fmt(p.get("quantity")),"workingType":p.get::<&str,_>("working"),"reference":fmt(p.get("reference")),
        "takeProfit":p.get::<Option<i64>,_>("take_price").map(fmt),"stopLoss":p.get::<Option<i64>,_>("stop_price").map(fmt),
        "takeLive":p.get::<bool,_>("take_live"),"stopLive":p.get::<bool,_>("stop_live"),
        "termsDigest":digest(p.get::<&str,_>("approval").as_bytes()),"feeRevision":p.get::<i64,_>("fee_revision").to_string(),"selfTradePreventionMode":p.get::<&str,_>("stp"),
        "state":p.get::<&str,_>("state"),"reason":p.get::<&str,_>("reason"),"createdMs":p.get::<i64,_>("created_ms"),
        "activation":p.get::<Option<i64>,_>("first_fill").map(|n|json!({"fillSeq":n.to_string(),"price":fmt(p.get("first_price")),"atMs":p.get::<i64,_>("first_ms")})),
        "attempts":attempts}),
    )
}
pub async fn detail(c: &mut SqliteConnection, order: &str) -> Result<Option<Value>> {
    let row = sqlx::query(&format!("{READ} WHERE p.order_id=?"))
        .bind(order)
        .fetch_optional(&mut *c)
        .await?;
    match row {
        Some(p) => Ok(Some(describe(c, &p).await?)),
        None => Ok(None),
    }
}
pub async fn cancel(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    let order = text(v, "id", 64)?;
    let changed=sqlx::query("UPDATE perp_entry_exits SET state='cancelled',reason='顾客撤销开仓保护',take_live=0,stop_live=0 WHERE order_id=? AND uid=? AND state IN ('waiting','armed')")
        .bind(order).bind(&u.id).execute(c).await?.rows_affected();
    ensure(changed == 1, "没有可撤销的开仓保护")?;
    Ok(json!({"id":order,"owner":u.id,"state":"cancelled"}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    scope: Option<String>,
    id: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
    leg: Option<String>,
}

pub async fn history(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let platform = super::super::platform_scope(&u, q.scope.as_deref())?;
    let limit = q.limit.unwrap_or(20);
    ensure(
        (1..=100).contains(&limit) && q.before.is_none_or(|v| v > 0),
        "页码或每页数量无效",
    )?;
    if let Some(id) = q.id.as_deref() {
        ensure(uuid::Uuid::parse_str(id).is_ok(), "主单号无效")?;
    }
    let (items, next) = if let Some(leg) = q.leg.as_deref() {
        ensure(
            q.id.is_some() && matches!(leg, "takeProfit" | "stopLoss"),
            "须选择主单和保护方向",
        )?;
        let rows=sqlx::query("SELECT l.*,o.quantity size,o.remaining,o.stp_prevented,o.state FROM perp_entry_exits p JOIN perp_entry_attempts a ON a.parent=p.seq
            JOIN perp_entry_lots l ON l.attempt=a.seq LEFT JOIN orders o ON o.id=l.child WHERE p.order_id=? AND (p.uid=? OR ?) AND a.leg=? AND l.quantity>0 AND l.seq<? ORDER BY l.seq DESC LIMIT ?")
            .bind(&q.id).bind(&u.id).bind(platform).bind(leg).bind(q.before.unwrap_or(i64::MAX)).bind(limit as i64+1).fetch_all(&mut *tx).await?;
        let next = cursor(&rows, limit);
        let items=rows.iter().take(limit).map(|r|json!({"contract":r.get::<&str,_>("contract"),"quantity":fmt(r.get("quantity")),"order":r.get::<Option<&str>,_>("child"),
            "state":r.get::<Option<&str>,_>("state"),"filled":fmt(r.get::<Option<i64>,_>("size").unwrap_or(0)-r.get::<Option<i64>,_>("remaining").unwrap_or(0)-r.get::<Option<i64>,_>("stp_prevented").unwrap_or(0)),
            "reason":r.get::<&str,_>("reason")})).collect();
        (items, next)
    } else {
        let mut sql = sqlx::QueryBuilder::<sqlx::Sqlite>::new(READ);
        sql.push(" WHERE p.seq<")
            .push_bind(q.before.unwrap_or(i64::MAX));
        if !platform {
            sql.push(" AND p.uid=").push_bind(&u.id);
        }
        if let Some(id) = &q.id {
            sql.push(" AND p.order_id=").push_bind(id);
        }
        sql.push(" ORDER BY p.seq DESC LIMIT ")
            .push_bind(limit as i64 + 1);
        let rows = sql.build().fetch_all(&mut *tx).await?;
        let next = cursor(&rows, limit);
        let mut items = Vec::new();
        for p in rows.iter().take(limit) {
            items.push(describe(&mut tx, p).await?);
        }
        (items, next)
    };
    Ok(Json(
        json!({"owner":u.id,"scope":if platform{"platform"}else{"mine"},"items":items,"next":next}),
    ))
}

fn cursor(rows: &[SqliteRow], limit: usize) -> Option<String> {
    (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string())
}

async fn inspect(c: &mut SqliteConnection) -> Result<Value> {
    use futures_util::TryStreamExt;
    let tables:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN('perp_entry_exits','perp_entry_attempts','perp_entry_lots','perp_entry_rechecks')").fetch_one(&mut *c).await?;
    if tables != 4 {
        let evidence:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.entryExit')='object') OR EXISTS(SELECT 1 FROM sqlite_schema WHERE name='entry_exit_activate')").fetch_one(c).await?;
        return Ok(
            json!({"plans":0,"attempts":0,"children":0,"legacy":tables==0 && !evidence,"mismatches":i64::from(tables!=0 || evidence)}),
        );
    }
    let mut issues: i64 = sqlx::query_scalar(include_str!("checks.sql"))
        .fetch_one(&mut *c)
        .await?;
    let (plans,attempts,children):(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM perp_entry_exits),(SELECT count(*) FROM perp_entry_attempts),(SELECT count(*) FROM perp_entry_lots WHERE child IS NOT NULL)").fetch_one(&mut *c).await?;
    let sql = format!(
        "SELECT p.approval,json_extract(c.result,'$.entryExit.termsDigest') receipt FROM ({READ}) p LEFT JOIN commands c ON c.uid=p.uid AND json_type(c.result,'$.entryExit')='object' AND json_extract(c.result,'$.entryExit.id')=p.order_id"
    );
    let mut rows = sqlx::query(&sql).fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        if r.get::<Option<&str>, _>("receipt")
            != Some(digest(r.get::<&str, _>("approval").as_bytes()).as_str())
        {
            issues += 1;
        }
    }
    Ok(json!({"plans":plans,"attempts":attempts,"children":children,"mismatches":issues}))
}
pub async fn audit(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    static REPORT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let mut tx = a.db.begin().await?;
    auth::user(&mut tx, &h).await?.admin()?;
    let _permit = REPORT
        .try_acquire()
        .map_err(|_| unavailable("正在核对开仓保护记录"))?;
    Ok(Json(inspect(&mut tx).await?))
}
pub async fn cli(path: &std::path::Path) -> Result<()> {
    let opts = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .read_only(true);
    let mut c = SqliteConnection::connect_with(&opts).await?;
    let mut tx = c.begin().await?;
    let r = inspect(&mut tx).await?;
    println!("{r}");
    ensure(r["mismatches"] == 0, "开仓保护授权、行情或平仓记录有差异")
}
