//! Optional base currencies for real spot and isolated order-book exercises.
//! These entries are never recognized as deposits. They are scoped by the
//! application id, the server mode and a table installed only on that ledger.
use super::*;
use rusqlite::{Connection, params};
const TABLE: &str =
    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='sandbox_trade_grants')";
const USED: &str = "SELECT EXISTS(SELECT 1 FROM movements WHERE reason='领取隔离联调交易币') OR EXISTS(SELECT 1 FROM audit WHERE action='sandbox_trade_assets')";
const KIND: &str = "sandbox_trade_assets";
const REASON: &str = "领取隔离联调交易币";
pub const BUNDLE: [(&str, i64); 4] = [
    ("BTC", SCALE / 100),
    ("ETH", SCALE / 2),
    ("BNB", SCALE * 2),
    ("SOL", SCALE * 10),
];

async fn isolated(c: &mut SqliteConnection) -> Result<()> {
    let tag: i64 = sqlx::query_scalar("PRAGMA application_id")
        .fetch_one(&mut *c)
        .await?;
    ensure(
        crate::ledger::environment_name(tag)? == "c2c-sandbox",
        "仅限隔离联调账本",
    )
}
pub async fn install(c: &mut SqliteConnection, sandbox: bool) -> Result<()> {
    let exists = sqlx::query_scalar::<_, bool>(TABLE)
        .fetch_one(&mut *c)
        .await?;
    if !sandbox {
        ensure(!exists, "平台账本混入隔离联调资产表")?;
        return Ok(());
    }
    isolated(c).await?;
    if !exists {
        ensure(
            !sqlx::query_scalar::<_, bool>(USED)
                .fetch_one(&mut *c)
                .await?,
            "联调交易币记录不完整",
        )?;
    }
    sqlx::raw_sql(include_str!("../../sandbox_trade_assets.sql"))
        .execute(c)
        .await?;
    Ok(())
}
fn details(row: Option<(String, i64)>) -> Value {
    json!({"claimed":row.is_some(),"id":row.as_ref().map(|x|&x.0),"createdMs":row.map(|x|x.1),
        "assets":BUNDLE.map(|(coin,n)|json!({"asset":coin,"amount":fmt(n)}))})
}
pub async fn status(c: &mut SqliteConnection, uid: &str) -> Result<Value> {
    let row = sqlx::query_as("SELECT ref,created_ms FROM sandbox_trade_grants WHERE uid=?")
        .bind(uid)
        .fetch_optional(&mut *c)
        .await?;
    Ok(details(row))
}
pub async fn claim(c: &mut SqliteConnection, u: &User, v: &Value, nonce: &str) -> Result<Value> {
    u.active()?;
    if !matches!(u.role.as_str(), "customer" | "admin") {
        return Err(denied("仅供顾客或管理员在隔离库联调"));
    }
    isolated(c).await?;
    ensure(
        v == &json!({"kind":KIND}),
        "联调交易币不可修改币种、数量或接收账户",
    )?;
    let key = id();
    let added=sqlx::query("INSERT INTO sandbox_trade_grants(uid,ref,nonce,created_ms) VALUES(?,?,?,?) ON CONFLICT(uid) DO NOTHING")
     .bind(&u.id).bind(&key).bind(nonce).bind(now_ms()).execute(&mut *c).await?.rows_affected();
    if added == 1 {
        for (asset, n) in BUNDLE {
            change(c, &u.id, "funding", asset, (n, 0), &key, REASON).await?;
        }
        audit(c, &u.id, KIND, &key, "一次性隔离联调交易币").await?;
    }
    status(c, &u.id).await
}

pub fn ledger(db: &Connection, mode: &str) -> Result<(i64, bool)> {
    let exists = db.query_row(TABLE, [], |r| r.get::<_, bool>(0))?;
    if !exists {
        return Ok((0, !db.query_row(USED, [], |r| r.get::<_, bool>(0))?));
    }
    if mode != "c2c-sandbox" {
        return Ok((0, false));
    }
    let n = db.query_row("SELECT count(*) FROM sandbox_trade_grants", [], |r| {
        r.get(0)
    })?;
    let invalid:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM movements m LEFT JOIN sandbox_trade_grants g ON g.ref=m.ref
      WHERE m.reason='领取隔离联调交易币' AND (g.uid IS NOT m.uid OR m.wallet<>'funding' OR m.held_delta<>0))
      OR EXISTS(SELECT 1 FROM audit a LEFT JOIN sandbox_trade_grants g ON g.ref=a.target
      WHERE a.action='sandbox_trade_assets' AND g.uid IS NOT a.actor)
      OR EXISTS(SELECT 1 FROM sandbox_trade_grants g LEFT JOIN users u ON g.uid=u.id
      WHERE u.role IS NULL OR u.role NOT IN('customer','admin')
      OR (SELECT count(*) FROM audit a WHERE a.action='sandbox_trade_assets' AND a.target=g.ref AND a.actor=g.uid)<>1
      OR (SELECT count(*) FROM movements m WHERE m.reason='领取隔离联调交易币' AND m.ref=g.ref)<>4)",[],|r|r.get(0))?;
    if invalid {
        return Ok((n, false));
    }
    for (asset, qty) in BUNDLE {
        if db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sandbox_trade_grants g WHERE
             (SELECT COUNT(*) FROM movements m WHERE m.reason='领取隔离联调交易币'
             AND m.ref=g.ref AND m.uid=g.uid AND m.asset=? AND m.free_delta=?)<>1)",
            params![asset, qty],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok((n, false));
        }
    }
    let mut st = db.prepare(
        "SELECT g.ref,g.created_ms,c.fingerprint,c.result FROM sandbox_trade_grants g
      LEFT JOIN commands c ON c.uid=g.uid AND c.nonce=g.nonce",
    )?;
    let hash = digest(json!({"kind":KIND}).to_string().as_bytes());
    let mut rows = st.query([])?;
    while let Some(row) = rows.next()? {
        if row.get::<_, Option<String>>(2)?.as_ref() != Some(&hash)
            || row.get::<_, Option<String>>(3)?
                != Some(details(Some((row.get(0)?, row.get(1)?))).to_string())
        {
            return Ok((n, false));
        }
    }
    Ok((n, true))
}
