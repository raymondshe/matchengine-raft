use super::*;
use futures_util::TryStreamExt;
use sqlx::{Connection, sqlite::SqliteConnectOptions};
use std::{collections::BTreeMap, path::Path};
use tokio::sync::Semaphore;
static ACTIVE: Semaphore = Semaphore::const_new(1);

async fn inspect(c: &mut SqliteConnection) -> Result<Value> {
    // Restored ledgers from before per-currency loans contain aggregate opening balances only.
    let detailed: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='margin_loan_events')")
        .fetch_one(&mut *c).await?;
    if !detailed {
        let modern: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pragma_table_info('loans') WHERE name='asset') OR EXISTS(SELECT 1 FROM pragma_table_info('orders') WHERE name='borrow_reserve')").fetch_one(&mut *c).await?;
        let issues = if modern {
            vec![json!({"check":"missing_loan_events","id":"margin_loan_events"})]
        } else {
            Vec::new()
        };
        return Ok(
            json!({"historical":!modern,"events":0,"markets":[],"mismatches":issues.len(),"issues":issues}),
        );
    }
    let mut differences = 0u64;
    let mut issues = Vec::new();
    let mut checks = sqlx::query(include_str!("audit.sql")).fetch(&mut *c);
    while let Some(row) = checks.try_next().await? {
        differences += 1;
        if issues.len() < 60 {
            issues.push(json!({"check":row.get::<&str,_>("issue"),"id":row.get::<&str,_>("id")}));
        }
    }
    drop(checks);
    let (clocks, consistent) = days::inspect(c).await?;
    if !consistent {
        differences += 1;
        if issues.len() < 60 {
            issues.push(json!({"check":"interest_clock","id":"margin_interest_clocks"}));
        }
    }
    let (caps, guarded, valid) = limits::inspect(c).await?;
    if !valid {
        differences += 1;
        if issues.len() < 60 {
            issues.push(json!({"check":"margin_leverage","id":"margin_limits"}));
        }
    }
    let mut totals = BTreeMap::<(String, String), (u64, i128)>::new();
    let mut loans =
        sqlx::query("SELECT symbol,asset,principal FROM loans WHERE principal>0 OR interest>0")
            .fetch(&mut *c);
    while let Some(r) = loans.try_next().await? {
        let v = totals.entry((r.get("symbol"), r.get("asset"))).or_default();
        v.0 += 1;
        v.1 += i128::from(r.get::<i64, _>("principal"));
    }
    drop(loans);
    let mut markets = Vec::new();
    for market in MARKETS {
        for coin in market.coins() {
            let (accounts, principal) = totals
                .remove(&(market.symbol.into(), coin.into()))
                .unwrap_or_default();
            markets.push(json!({"symbol":market.symbol,"asset":coin,"accounts":accounts,"principal":fmt_wide(principal)}));
        }
    }
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM margin_loan_events")
        .fetch_one(c)
        .await?;
    Ok(
        json!({"historical":false,"interestClocks":clocks,"leverageLimits":caps,"limitChecks":guarded,"markets":markets,"events":events,"mismatches":differences,"issues":issues}),
    )
}
pub async fn cli(path: &Path) -> Result<()> {
    let mut c =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path).read_only(true))
            .await?;
    let mut tx = c.begin().await?;
    let report = inspect(&mut tx).await?;
    println!("{report}");
    ensure(report["mismatches"] == 0, "逐仓借贷对账存在差异")
}
pub async fn report(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    crate::auth::user(&mut tx, &h).await?.admin()?;
    let _permit = ACTIVE
        .try_acquire()
        .map_err(|_| unavailable("逐仓借贷对账正在运行"))?;
    Ok(Json(inspect(&mut tx).await?))
}
