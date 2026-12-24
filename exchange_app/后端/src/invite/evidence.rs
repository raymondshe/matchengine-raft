//! Independent replay for both the read-only wallet report and the fee ledger.
use super::*;
use futures_util::TryStreamExt;
use std::collections::BTreeMap;
const TABLES: i64 = 7;
const PROTECTIONS: i64 = 22;
const SCHEMA: &str = "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN ('invite_programs','invite_links','invite_retired','invite_members','invite_risk','invite_awards','invite_due')";
const USED:&str="SELECT EXISTS(SELECT 1 FROM audit WHERE action IN('invite_create','invite_retire','invite_register','set_invite_program'))
 OR EXISTS(SELECT 1 FROM movements WHERE reason IN('邀请成交返佣','好友交易返费','平台划出邀请分成'))";
const GUARDS:&str="SELECT count(*) FROM sqlite_schema WHERE (type='trigger' AND name IN ('invite_require_paid','invite_require_bnb','invite_wait_bnb','invite_require_result',
 'invite_first_link','invite_joined','invite_access','invite_installation',
 'invite_programs_keep','invite_programs_fixed','invite_links_keep','invite_links_fixed','invite_retired_keep','invite_retired_fixed','invite_members_keep','invite_members_fixed','invite_risk_keep','invite_risk_fixed','invite_awards_keep','invite_awards_fixed')) OR (type='view' AND name IN ('invite_conditions','invite_credits'))";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    ensure(
        if n == 0 {
            !sqlx::query_scalar::<_, bool>(USED)
                .fetch_one(&mut *c)
                .await?
        } else {
            n == TABLES
                && sqlx::query_scalar::<_, i64>(GUARDS)
                    .fetch_one(&mut *c)
                    .await?
                    == PROTECTIONS
        },
        "邀请返佣数据不完整，请核对账本",
    )?;
    sqlx::raw_sql(include_str!("../../invite.sql"))
        .execute(c)
        .await?;
    Ok(())
}
const ACTIONS:&str="SELECT json_array('set_invite_program',p.actor,p.seq,p.active,p.after_fill,p.created_ms,k.fingerprint,k.result)
 FROM invite_programs p LEFT JOIN commands k ON k.uid=p.actor AND k.nonce=p.nonce
 UNION ALL SELECT json_array('invite_create',l.owner,l.code,l.spot,l.perp,l.policy,l.created_ms,k.fingerprint,k.result)
 FROM invite_links l LEFT JOIN commands k ON k.uid=l.owner AND k.nonce=l.nonce
 UNION ALL SELECT json_array('invite_retire',l.owner,t.code,t.created_ms,k.fingerprint,k.result)
 FROM invite_retired t JOIN invite_links l ON l.code=t.code LEFT JOIN commands k ON k.uid=l.owner AND k.nonce=t.nonce";
const CHECK: &str = include_str!("invite_check.sql");
fn verified(s: &str) -> bool {
    let Ok(v) = serde_json::from_str::<Value>(s) else {
        return false;
    };
    let Some(kind) = v[0].as_str() else {
        return false;
    };
    let Some(uid) = v[1].as_str() else {
        return false;
    };
    let code = v[2].as_str().unwrap_or_default();
    let (n, body, reply) = match kind {
        POLICY => {
            let (Some(seq), Some(after), Some(at)) = (v[2].as_i64(), v[4].as_i64(), v[5].as_i64())
            else {
                return false;
            };
            if seq < 1 {
                return false;
            }
            (
                6,
                json!({"kind":kind,"active":v[3]==1,"expected":(seq-1).to_string(),"version":1}),
                status(v[3] == 1, seq, after, at),
            )
        }
        CREATE => (
            7,
            json!({"kind":kind,"spot":v[3],"perp":v[4],"expected":v[5].to_string()}),
            ack(uid, kind, code, v[6].as_i64().unwrap_or_default()),
        ),
        STOP => (
            4,
            json!({"kind":kind,"code":code}),
            ack(uid, kind, code, v[3].as_i64().unwrap_or_default()),
        ),
        _ => return false,
    };
    v[n] == digest(body.to_string().as_bytes()) && v[n + 1] == reply.to_string().as_str()
}
pub fn ledger(db: &rusqlite::Connection) -> Result<(i64, bool)> {
    let n: i64 = db.query_row(SCHEMA, [], |r| r.get(0))?;
    if n != TABLES {
        return Ok((
            0,
            n == 0 && !db.query_row::<bool, _, _>(USED, [], |r| r.get(0))?,
        ));
    }
    let total = db.query_row("SELECT count(*) FROM invite_awards", [], |r| {
        r.get::<_, i64>(0)
    })?;
    let mut ok = db.query_row::<i64, _, _>(GUARDS, [], |r| r.get(0))? == PROTECTIONS
        && !db.query_row::<bool, _, _>(CHECK, [], |r| r.get(0))?;
    let mut q = db.prepare(ACTIONS)?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        ok &= verified(&r.get::<_, String>(0)?);
    }
    Ok((total, ok))
}
pub async fn inspect(
    c: &mut SqliteConnection,
    treasury: &mut BTreeMap<String, i128>,
) -> Result<(Value, bool)> {
    let n: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    if n != TABLES {
        return Ok((
            Value::Null,
            n == 0 && !sqlx::query_scalar::<_, bool>(USED).fetch_one(c).await?,
        ));
    }
    let mut ok = sqlx::query_scalar::<_, i64>(GUARDS)
        .fetch_one(&mut *c)
        .await?
        == PROTECTIONS
        && !sqlx::query_scalar::<_, bool>(CHECK)
            .fetch_one(&mut *c)
            .await?;
    {
        let mut rows = sqlx::query_scalar::<_, String>(ACTIONS).fetch(&mut *c);
        while let Some(s) = rows.try_next().await? {
            ok &= verified(&s);
        }
    }
    let mut totals = BTreeMap::<String, i128>::new();
    let mut count = 0i64;
    let mut rows =
        sqlx::query_as::<_, (String, i64)>("SELECT asset,inviter+friend FROM invite_awards")
            .fetch(c);
    while let Some((coin, n)) = rows.try_next().await? {
        count += 1;
        *totals.entry(coin.clone()).or_default() += i128::from(n);
        *treasury.entry(coin).or_default() -= i128::from(n);
    }
    Ok((
        json!({"entries":count,"amounts":totals.iter().map(|(asset,n)|json!({"asset":asset,"amount":fmt_wide(*n)})).collect::<Vec<_>>()}),
        ok,
    ))
}
