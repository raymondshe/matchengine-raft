//! Replay the two accrued debts and both post-movement balances with integer
//! arithmetic. Wallet and isolated-loan audits read the same proof rows.
use super::*;
use futures_util::TryStreamExt;
const SCHEMA:&str="SELECT COUNT(*) FROM sqlite_schema WHERE
 (type='table' AND name IN('margin_limits','margin_limit_checks','margin_limit_debts')) OR
 (type='trigger' AND name IN('ml_new','ml_enforce','ml_update_0','ml_update_1','ml_update_2','ml_delete_0','ml_delete_1','ml_delete_2'))";
const USED: &str = "SELECT EXISTS(SELECT 1 FROM audit WHERE action='margin_limit') OR EXISTS(SELECT 1 FROM commands WHERE json_valid(result) AND json_type(result,'$.marginLimit.id')='text')";
const COMPLETE: i64 = 11;
const BAD: &str = include_str!("checks.sql");
const COUNT: &str = "SELECT (SELECT COUNT(*) FROM margin_limits),COUNT(*) FROM margin_limit_checks";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    if n == 0 {
        ensure(
            !sqlx::query_scalar::<_, bool>(USED)
                .fetch_one(&mut *c)
                .await?,
            "逐仓杠杆限制历史缺失，请恢复完整账本",
        )?;
        sqlx::raw_sql(include_str!("../../../margin_limits.sql"))
            .execute(c)
            .await?;
    } else {
        ensure(n == COMPLETE, "逐仓杠杆限制或流水约束不完整")?;
    }
    Ok(())
}

const REPLAY:&str="SELECT r.factor,x.mark,x.delta,CAST(x.asset='USDT' AS INTEGER),x.checked_ms/1000,
 COALESCE(q.free_after,0),COALESCE(q.held_after,0),d.principal,d.interest,d.carry,d.updated,
 COALESCE(b.free_after,0),COALESCE(b.held_after,0),e.principal,e.interest,e.carry,e.updated
 FROM margin_limit_checks x JOIN margin_limits r ON r.seq=x.rule
 JOIN margin_limit_debts d ON d.event=x.seq AND d.asset='USDT'
 JOIN margin_limit_debts e ON e.event=x.seq AND e.asset=r.symbol
 LEFT JOIN movements q ON q.seq=(SELECT max(m.seq) FROM movements m WHERE m.uid=r.uid AND m.wallet='margin:'||r.symbol AND m.asset='USDT' AND m.seq<=x.movement)
 LEFT JOIN movements b ON b.seq=(SELECT max(m.seq) FROM movements m WHERE m.uid=r.uid AND m.wallet='margin:'||r.symbol AND m.asset=r.symbol AND m.seq<=x.movement)";
fn replay(v: [i64; 17]) -> bool {
    let [k, mark, delta, quote, at, ..] = v;
    if !(2..6).contains(&k)
        || !(0..=MAX_FIXED).contains(&mark)
        || delta == 0
        || v[5..].iter().any(|n| *n < 0)
    {
        return false;
    }
    let mut a = 0i128;
    let mut d = 0i128;
    for (offset, unit, increase) in [(5, SCALE, quote == 1), (11, mark, quote == 0)] {
        let loan = Loan {
            principal: v[offset + 2],
            interest: v[offset + 3],
            carry: v[offset + 4],
            updated: v[offset + 5],
        };
        let Ok(loan) = loan.accrue(at) else {
            return false;
        };
        let Some(owed) = loan
            .owed()
            .checked_add(if increase { delta.max(0) } else { 0 })
        else {
            return false;
        };
        if mark == 0 && owed > 0 {
            return false;
        }
        a += (i128::from(v[offset]) + i128::from(v[offset + 1])) * i128::from(unit);
        d += i128::from(owed) * i128::from(unit);
    }
    // Verify independently of the online headroom calculation.
    2 * a <= i128::from(k) * (a - d)
}
pub(crate) async fn inspect(c: &mut SqliteConnection) -> Result<(i64, i64, bool)> {
    let n: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    if n != COMPLETE {
        return Ok((
            0,
            0,
            n == 0 && !sqlx::query_scalar::<_, bool>(USED).fetch_one(c).await?,
        ));
    }
    let (rules, checks): (i64, i64) = sqlx::query_as(COUNT).fetch_one(&mut *c).await?;
    let bad = sqlx::query_scalar::<_, bool>(BAD)
        .fetch_one(&mut *c)
        .await?;
    if bad {
        return Ok((rules, checks, false));
    }
    let mut rows = sqlx::query(REPLAY).fetch(c);
    let mut count = 0;
    while let Some(r) = rows.try_next().await? {
        let mut values = [0; 17];
        for (i, item) in values.iter_mut().enumerate() {
            *item = r.try_get(i)?
        }
        if !replay(values) {
            return Ok((rules, checks, false));
        }
        count += 1;
    }
    Ok((rules, checks, count == checks))
}
pub fn ledger(db: &rusqlite::Connection) -> Result<(i64, i64, bool)> {
    let n: i64 = db.query_row(SCHEMA, [], |r| r.get(0))?;
    if n != COMPLETE {
        return Ok((
            0,
            0,
            n == 0 && !db.query_row(USED, [], |r| r.get::<_, bool>(0))?,
        ));
    }
    let (rules, checks) = db.query_row(COUNT, [], |r| Ok((r.get(0)?, r.get(1)?)))?;
    if db.query_row(BAD, [], |r| r.get::<_, bool>(0))? {
        return Ok((rules, checks, false));
    }
    let mut stmt = db.prepare(REPLAY)?;
    let mut rows = stmt.query([])?;
    let mut count = 0;
    while let Some(r) = rows.next()? {
        let mut values = [0; 17];
        for (i, item) in values.iter_mut().enumerate() {
            *item = r.get(i)?
        }
        if !replay(values) {
            return Ok((rules, checks, false));
        }
        count += 1;
    }
    Ok((rules, checks, count == checks))
}
