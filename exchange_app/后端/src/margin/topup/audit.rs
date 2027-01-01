use super::*;
use futures_util::TryStreamExt;
use sqlx::{Connection, sqlite::SqliteConnectOptions};
use std::path::Path;
use tokio::sync::Semaphore;
static ACTIVE: Semaphore = Semaphore::const_new(1);

async fn inspect(c: &mut SqliteConnection) -> Result<Value> {
    let tables:i64=sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN('margin_topups','margin_topup_policies','margin_topup_debt_checks')").fetch_one(&mut *c).await?;
    if tables != 3 {
        let evidence:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM movements WHERE reason IN('逐仓自动补仓划出','逐仓自动补仓划入')) OR EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.topUpPolicy') IS NOT NULL)").fetch_one(&mut *c).await?;
        let broken = evidence || tables != 0;
        return Ok(
            json!({"historical":!broken,"policies":0,"applied":0,"insufficient":0,"mismatches":i64::from(broken),"issues":if broken{vec![json!({"check":"missing_schema","id":"margin_topups"})]}else{vec![]}}),
        );
    }
    let mut issues = Vec::new();
    let mut count = 0;
    let mut issue = |check: &str, id: &str| {
        count += 1;
        if issues.len() < 60 {
            issues.push(json!({"check":check,"id":id}));
        }
    };
    let mut rows = sqlx::query(include_str!("checks.sql")).fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        issue(r.get("issue"), r.get("id"))
    }
    drop(rows);
    let mut rows=sqlx::query("SELECT p.*,k.result FROM margin_topup_policies p LEFT JOIN commands k ON k.uid=p.uid AND k.nonce=p.nonce").fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        let symbol: &str = r.get("symbol");
        let receipt = r
            .get::<Option<&str>, _>("result")
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        let expected = json!({"owner":r.get::<&str,_>("uid"),"symbol":symbol,"wallet":format!("margin:{symbol}"),"topUpPolicy":policy_json(r.get("revision"),r.get("enabled"))});
        if receipt.as_ref() != Some(&expected) {
            issue("policy_receipt", r.get("nonce"));
        }
    }
    drop(rows);
    let mut rows = sqlx::query("SELECT * FROM margin_topups").fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        let snap = Snapshot::from_row(&r);
        if !(1..=MAX_FIXED).contains(&snap.mark) {
            issue("mark_range", r.get("id"));
            continue;
        }
        let (assets, debt) = snap.values();
        let ceiling = (debt / 100) * i128::from(CALL) + (debt % 100) * i128::from(CALL) / 100;
        let paid = [r.get::<i64, _>("quote_paid"), r.get("base_paid")];
        if debt == 0
            || assets > ceiling
            || match snap.allocation() {
                Some(q) => q != paid || r.get::<&str, _>("status") != "applied",
                None => paid != [0, 0] || r.get::<&str, _>("status") != "insufficient",
            }
        {
            issue("risk_allocation", r.get("id"));
        }
    }
    drop(rows);
    let mut debts = sqlx::query(
        "SELECT c.*,t.id,CASE WHEN c.asset='USDT' THEN t.quote_owed ELSE t.base_owed END owed
        FROM margin_topup_debt_checks c JOIN margin_topups t ON t.seq=c.event",
    )
    .fetch(&mut *c);
    while let Some(r) = debts.try_next().await? {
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
    drop(debts);
    let (policies,applied,insufficient):(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM margin_topup_policies),count(*) FILTER(WHERE status='applied'),count(*) FILTER(WHERE status='insufficient') FROM margin_topups").fetch_one(c).await?;
    Ok(
        json!({"historical":false,"policies":policies,"applied":applied,"insufficient":insufficient,"mismatches":count,"issues":issues}),
    )
}
pub async fn report(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    crate::auth::user(&mut tx, &h).await?.admin()?;
    let _permit = ACTIVE
        .try_acquire()
        .map_err(|_| unavailable("自动补仓对账正在运行"))?;
    Ok(Json(inspect(&mut tx).await?))
}
pub async fn cli(path: &Path) -> Result<()> {
    let mut c =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path).read_only(true))
            .await?;
    let mut tx = c.begin().await?;
    let r = inspect(&mut tx).await?;
    println!("{r}");
    ensure(r["mismatches"] == 0, "自动补仓对账存在差异")
}
