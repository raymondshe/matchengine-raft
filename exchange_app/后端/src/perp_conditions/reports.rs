use super::*;
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use futures_util::TryStreamExt;
use serde::Deserialize;
use sqlx::sqlite::{SqliteConnectOptions, SqliteRow};
use std::path::Path;

const READ:&str="SELECT p.*,json_array(p.id,p.uid,p.symbol,p.side,p.working,p.above,p.trigger_price,p.reference,p.reference_ms,p.reference_seq,p.quantity,p.leverage,p.execution,p.limit_price,p.price_match,p.tif,p.deadline,p.stp,p.fee_revision,p.protect_bps,p.rule_revision,p.created_ms) approval,
 e.source as qualifying,e.mark_price,e.mark_ms,e.trade_price,e.trade_ms,e.fill_seq,
 o.state child_state,o.quantity child_quantity,o.remaining child_remaining,o.stp_prevented prevented,o.price child_price,o.time_in_force child_tif
 FROM perp_conditional_orders p LEFT JOIN perp_condition_events e ON e.seq=p.event LEFT JOIN orders o ON o.id=p.child";

fn describe(p: &SqliteRow) -> Value {
    let source: &str = p.get("working");
    let above: bool = p.get("above");
    let side: &str = p.get("side");
    let observation=p.get::<Option<&str>,_>("qualifying").map(|s|{
        json!({"source":s,"mark":p.get::<Option<i64>,_>("mark_price").map(|px|json!({"price":fmt(px),"atMs":p.get::<i64,_>("mark_ms")})),
            "contract":p.get::<Option<i64>,_>("trade_price").map(|px|json!({"price":fmt(px),"atMs":p.get::<i64,_>("trade_ms"),"fillSeq":p.get::<i64,_>("fill_seq").to_string()}))})
    });
    let child=p.get::<Option<&str>,_>("child").map(|id|json!({"id":id,"state":p.get::<&str,_>("child_state"),"price":fmt(p.get("child_price")),
        "quantity":fmt(p.get("child_quantity")),"filled":fmt(p.get::<i64,_>("child_quantity")-p.get::<i64,_>("child_remaining")-p.get::<i64,_>("prevented")),
        "remaining":fmt(p.get("child_remaining")),"prevented":fmt(p.get("prevented")),"timeInForce":if p.get::<Option<i64>,_>("deadline").is_some(){"GTD"}else{p.get("child_tif")}}));
    json!({"id":p.get::<&str,_>("id"),"owner":p.get::<&str,_>("uid"),"symbol":p.get::<&str,_>("symbol"),"side":side,"workingType":source,
        "direction":if above{"above"}else{"below"},"triggerPrice":fmt(p.get("trigger_price")),"reference":{"price":fmt(p.get("reference")),"atMs":p.get::<i64,_>("reference_ms"),"fillSeq":p.get::<Option<i64>,_>("reference_seq").map(|n|n.to_string())},
        "type":p.get::<&str,_>("execution"),"price":p.get::<Option<i64>,_>("limit_price").map(fmt),"priceMatch":p.get::<Option<&str>,_>("price_match"),"quantity":fmt(p.get("quantity")),
        "leverage":p.get::<i64,_>("leverage"),"timeInForce":p.get::<&str,_>("tif"),"goodTillDate":p.get::<Option<i64>,_>("deadline"),
        "feeRevision":p.get::<i64,_>("fee_revision").to_string(),"protectionBps":p.get::<Option<i64>,_>("protect_bps"),
        "ruleRevision":p.get::<Option<i64>,_>("protect_bps").map(|_|p.get::<Option<i64>,_>("rule_revision").unwrap_or(0).to_string()),"selfTradePreventionMode":p.get::<&str,_>("stp"),
        "state":p.get::<&str,_>("state"),"reason":p.get::<&str,_>("reason"),"createdMs":p.get::<i64,_>("created_ms"),"updatedMs":p.get::<i64,_>("updated_ms"),
        "observation":observation,"child":child,"termsDigest":digest(p.get::<&str,_>("approval").as_bytes())})
}
pub async fn detail(c: &mut SqliteConnection, id: &str) -> Result<Value> {
    let row = sqlx::query(&format!("{READ} WHERE p.id=?"))
        .bind(id)
        .fetch_one(c)
        .await?;
    Ok(describe(&row))
}
pub async fn support_card(
    c: &mut SqliteConnection,
    owner: &str,
    id: &str,
) -> Result<Option<Value>> {
    let r = sqlx::query(&format!("{READ} WHERE p.uid=? AND p.id=?"))
        .bind(owner)
        .bind(id)
        .fetch_optional(c)
        .await?;
    Ok(r.map(|r| {
        let p=describe(&r);
        let mut card=json!({"asset":p["symbol"],"amount":p["quantity"],"created":r.get::<i64,_>("created_ms")/1000,"wallet":"futures","venue":"perp"});
        for k in ["state","quantity","side","workingType","direction","triggerPrice","type","price","priceMatch","leverage","timeInForce","goodTillDate","reference","observation","child","protectionBps","feeRevision","termsDigest","reason"] {card[k]=p[k].clone();}
        card
    }))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    scope: Option<String>,
    id: Option<String>,
    symbol: Option<String>,
    state: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
}
pub async fn history(
    State(a): State<App>,
    h: HeaderMap,
    Query(f): Query<Filter>,
) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let platform = match f.scope.as_deref() {
        None | Some("mine") => false,
        Some("platform") => {
            u.admin()?;
            true
        }
        _ => return Err(bad("查询范围无效")),
    };
    let limit = f.limit.unwrap_or(20);
    ensure(
        (1..=100).contains(&limit) && f.before.is_none_or(|n| n > 0),
        "分页参数无效",
    )?;
    let mut q = sqlx::QueryBuilder::<sqlx::Sqlite>::new(READ);
    q.push(" WHERE p.seq<")
        .push_bind(f.before.unwrap_or(i64::MAX));
    if !platform {
        q.push(" AND p.uid=").push_bind(&u.id);
    }
    if let Some(id) = &f.id {
        ensure(uuid::Uuid::parse_str(id).is_ok(), "条件单号无效")?;
        q.push(" AND p.id=").push_bind(id);
    }
    if let Some(s) = &f.symbol {
        ensure(BASES.contains(&s.as_str()), "合约无效")?;
        q.push(" AND p.symbol=").push_bind(s);
    }
    if let Some(s) = &f.state {
        ensure(
            [
                "armed",
                "queued",
                "triggered",
                "rejected",
                "expired",
                "cancelled",
            ]
            .contains(&s.as_str()),
            "条件状态无效",
        )?;
        q.push(" AND p.state=").push_bind(s);
    }
    q.push(" ORDER BY p.seq DESC LIMIT ")
        .push_bind(limit as i64 + 1);
    let rows = q.build().fetch_all(&mut *tx).await?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    let items: Vec<_> = rows.iter().take(limit).map(describe).collect();
    Ok(Json(
        json!({"scope":if platform{"platform"}else{"mine"},"owner":u.id,"items":items,"next":next}),
    ))
}
pub async fn rules(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    u.admin()?;
    let mut items = Vec::new();
    for symbol in BASES {
        let (rev, bps) = rule(&mut tx, symbol).await?;
        items.push(json!({"symbol":symbol,"revision":rev.to_string(),"bps":bps}));
    }
    Ok(Json(json!({"items":items})))
}
async fn inspect(c: &mut SqliteConnection) -> Result<Value> {
    let tables: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    if tables != 3 {
        let used = sqlx::query_scalar::<_, bool>(EVIDENCE).fetch_one(c).await?;
        return Ok(
            json!({"plans":0,"events":0,"children":0,"mismatches":i64::from(tables!=0||used),"legacy":tables==0&&!used}),
        );
    }
    let mut issues: i64 = sqlx::query_scalar(include_str!("checks.sql"))
        .fetch_one(&mut *c)
        .await?;
    let (plans,events,children):(i64,i64,i64)=sqlx::query_as("SELECT (SELECT COUNT(*) FROM perp_conditional_orders),(SELECT COUNT(*) FROM perp_condition_events),(SELECT COUNT(child) FROM perp_conditional_orders)").fetch_one(&mut *c).await?;
    let query=format!("SELECT t.approval,t.protect_bps,t.mark_price,t.trade_price,t.event,json_extract(c.result,'$.conditional.termsDigest') receipt
     FROM ({READ}) t LEFT JOIN commands c ON c.uid=t.uid AND json_type(c.result,'$.conditional')='object' AND json_extract(c.result,'$.conditional.id')=t.id");
    let mut stream = sqlx::query(&query).fetch(c);
    while let Some(r) = stream.try_next().await? {
        issues += i64::from(
            r.get::<Option<&str>, _>("receipt")
                != Some(digest(r.get::<&str, _>("approval").as_bytes()).as_str()),
        );
        if r.get::<Option<i64>, _>("event").is_some()
            && let Some(bps) = r.get::<Option<i64>, _>("protect_bps")
        {
            let pair = r
                .get::<Option<i64>, _>("mark_price")
                .zip(r.get::<Option<i64>, _>("trade_price"));
            issues += i64::from(pair.is_none_or(|(m, l)| required_bps(m, l) > bps));
        }
    }
    Ok(json!({"plans":plans,"events":events,"children":children,"mismatches":issues}))
}
pub async fn audit(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    static PERMIT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let mut tx = a.db.begin().await?;
    auth::user(&mut tx, &h).await?.admin()?;
    let _permit = PERMIT
        .try_acquire()
        .map_err(|_| unavailable("正在核对合约条件开仓"))?;
    Ok(Json(inspect(&mut tx).await?))
}
pub async fn cli(path: &Path) -> Result<()> {
    let mut c =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path).read_only(true))
            .await?;
    let mut tx = c.begin().await?;
    let result = inspect(&mut tx).await?;
    println!("{result}");
    ensure(
        result["mismatches"] == 0,
        "合约条件开仓授权、行情或子单有差异",
    )
}
