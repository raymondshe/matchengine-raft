use super::*;
use futures_util::TryStreamExt;
use sqlx::{Connection, sqlite::SqliteConnectOptions};
use std::path::Path;
use tokio::sync::Semaphore;
static ACTIVE: Semaphore = Semaphore::const_new(1);
async fn inspect(c: &mut SqliteConnection) -> Result<Value> {
    let count:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN('margin_call_rules','margin_call_cycles','margin_call_notices','margin_call_delivery','margin_call_debt_checks','margin_call_reads','margin_call_seen','margin_call_heads')").fetch_one(&mut *c).await?;
    if count != 8 {
        let evidence:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.callSettings') IS NOT NULL) OR EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='margin_call_notices')").fetch_one(&mut *c).await?;
        let broken = evidence || count > 0;
        return Ok(
            json!({"historical":!broken,"mismatches":i64::from(broken),"rules":0,"events":0,"cycles":0,"issues":if broken{vec![json!({"check":"missing_schema","id":"margin calls"})]}else{vec![]}}),
        );
    }
    let mut mismatches = 0;
    let mut issues = Vec::new();
    let mut issue = |name: &str, id: &str| {
        mismatches += 1;
        if issues.len() < 60 {
            issues.push(json!({"check":name,"id":id}));
        }
    };
    let mut rows = sqlx::query(include_str!("checks.sql")).fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        issue(r.get("issue"), r.get("id"));
    }
    drop(rows);
    let mut rows=sqlx::query("SELECT r.*,k.result FROM margin_call_rules r LEFT JOIN commands k ON k.uid=r.uid AND k.nonce=r.nonce").fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        let expected = json!({"owner":r.get::<&str,_>("uid"),"symbol":r.get::<&str,_>("symbol"),
            "callSettings":settings_json(r.get("revision"),r.get("threshold"),r.get("hours"),Some(r.get("changed_ms")))});
        let receipt = r
            .get::<Option<&str>, _>("result")
            .and_then(|v| serde_json::from_str::<Value>(v).ok());
        if receipt.as_ref() != Some(&expected) {
            issue("rule_receipt", r.get("nonce"))
        }
    }
    drop(rows);
    let mut rows = sqlx::query("SELECT * FROM margin_call_notices").fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        let mark = r.get("mark");
        if !(1..=MAX_FIXED).contains(&mark)
            || severity(&portfolio(&r), mark, r.get("threshold")) != Some(r.get("event"))
        {
            issue("trigger", r.get("id"))
        }
    }
    drop(rows);
    let mut rows=sqlx::query("SELECT d.*,n.id,CASE d.asset WHEN 'USDT' THEN n.quote_owed ELSE n.base_owed END owed FROM margin_call_debt_checks d JOIN margin_call_notices n ON n.seq=d.event").fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        let loan = Loan {
            principal: r.get("principal"),
            interest: r.get("interest"),
            updated: r.get("updated"),
            carry: r.get("carry"),
        };
        if !loan
            .accrue(r.get("evaluated"))
            .is_ok_and(|l| l.owed() == r.get::<i64, _>("owed"))
        {
            issue("accrued_debt", r.get("id"))
        }
    }
    drop(rows);
    let (rules,cycles,events):(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM margin_call_rules),(SELECT count(*) FROM margin_call_cycles),(SELECT count(*) FROM margin_call_notices)").fetch_one(c).await?;
    Ok(
        json!({"historical":false,"mismatches":mismatches,"rules":rules,"cycles":cycles,"events":events,"issues":issues}),
    )
}
pub async fn report(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    crate::auth::user(&mut tx, &h).await?.admin()?;
    let _permit = ACTIVE
        .try_acquire()
        .map_err(|_| unavailable("风险预警核对正在运行"))?;
    Ok(Json(inspect(&mut tx).await?))
}
pub async fn cli(path: &Path) -> Result<()> {
    let mut c =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path).read_only(true))
            .await?;
    let mut tx = c.begin().await?;
    let r = inspect(&mut tx).await?;
    println!("{r}");
    ensure(r["mismatches"] == 0, "逐仓风险预警核对存在差异")
}
