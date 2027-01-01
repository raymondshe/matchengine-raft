use super::*;
use rusqlite::{Connection, Row as Record};
use std::collections::HashMap;
const TABLES: &str = "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN ('xlan_drops','xlan_drop_receipts')";
const USED:&str="SELECT EXISTS(SELECT 1 FROM wallets WHERE wallet='xlan_pool') OR EXISTS(SELECT 1 FROM audit WHERE action GLOB 'xlan_drop_*')
 OR EXISTS(SELECT 1 FROM movements WHERE wallet='xlan_pool' OR reason GLOB '持币空投*')";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(TABLES).fetch_one(&mut *c).await?;
    ensure(
        n == 2
            || (n == 0
                && !sqlx::query_scalar::<_, bool>(USED)
                    .fetch_one(&mut *c)
                    .await?),
        "持币空投记录不完整，请恢复原账本",
    )?;
    sqlx::raw_sql(include_str!("../../xlan_drop.sql"))
        .execute(c)
        .await?;
    Ok(())
}
// Check for omitted/extra flows in both directions, including zero-share
// receipts, unfinished batches, unused subaccounts and all sponsor returns.
const BAD:&str="SELECT
 EXISTS(SELECT 1 FROM xlan_drops d LEFT JOIN users u ON u.id=d.sponsor
    LEFT JOIN commands c ON c.uid=d.sponsor AND c.nonce=d.nonce
    LEFT JOIN movements a ON a.seq=d.debit LEFT JOIN movements b ON b.seq=d.reserve
    LEFT JOIN movements g ON g.seq=d.giveback LEFT JOIN movements r ON r.seq=d.returned
    WHERE u.role IS NOT 'admin' OR c.result IS NULL
    OR a.uid IS NOT d.sponsor OR a.ref IS NOT d.id OR a.wallet<>'funding' OR a.asset<>d.asset
    OR a.free_delta<>-d.budget OR a.held_delta<>0 OR a.reason<>'持币空投备付'
    OR b.uid IS NOT d.sponsor OR b.ref IS NOT d.id OR b.wallet<>'xlan_pool' OR b.asset<>d.asset
    OR b.free_delta<>d.budget OR b.held_delta<>0 OR b.free_after<>d.budget OR b.reason<>'持币空投备付' OR a.seq>=b.seq
    OR (d.giveback IS NOT NULL AND
    (g.uid IS NOT d.sponsor OR g.ref IS NOT d.id OR g.wallet<>'xlan_pool' OR g.asset<>d.asset
    OR g.free_delta<>d.paid-d.budget OR g.held_delta<>0 OR g.free_after<>0 OR g.reason<>'持币空投余数退回'
    OR r.uid IS NOT d.sponsor OR r.ref IS NOT d.id OR r.wallet<>'funding' OR r.asset<>d.asset
    OR r.free_delta<>d.budget-d.paid OR r.held_delta<>0 OR r.reason<>'持币空投余数退回' OR g.seq>=r.seq)))
 OR EXISTS(SELECT 1 FROM xlan_drop_receipts r LEFT JOIN xlan_drops d ON d.id=r.campaign
   LEFT JOIN movements a ON a.seq=r.debit LEFT JOIN movements b ON b.seq=r.credit
   WHERE d.id IS NULL OR r.created_ms<d.created_ms OR r.created_ms>d.completed_ms OR (r.amount>0 AND
   (a.ref IS NOT r.id OR a.uid IS NOT d.sponsor OR a.wallet<>'xlan_pool' OR a.asset<>d.asset OR a.reason<>'持币空投奖励'
    OR a.held_delta<>0 OR a.free_delta<>-r.amount OR a.seq<=d.reserve OR a.seq>=b.seq OR b.seq>=d.giveback
    OR b.ref IS NOT r.id OR b.uid IS NOT r.uid OR b.wallet<>'spot' OR b.asset<>d.asset OR b.reason<>'持币空投奖励'
    OR b.held_delta<>0 OR b.free_delta<>r.amount)))
 OR EXISTS(SELECT 1 FROM movements m LEFT JOIN xlan_drops d ON d.id=m.ref LEFT JOIN xlan_drop_receipts r ON r.id=m.ref
   WHERE (m.wallet='xlan_pool' OR m.reason GLOB '持币空投*' OR d.id IS NOT NULL OR r.id IS NOT NULL)
   AND m.seq IS NOT d.debit AND m.seq IS NOT d.reserve AND m.seq IS NOT d.giveback AND m.seq IS NOT d.returned
   AND m.seq IS NOT r.debit AND m.seq IS NOT r.credit)
 OR EXISTS(SELECT 1 FROM wallets w LEFT JOIN xlan_drops d ON w.uid=d.sponsor AND w.asset=d.asset AND d.completed_ms IS NULL
   WHERE w.wallet='xlan_pool' AND (w.held<>0 OR w.free<>COALESCE(d.budget-d.paid,0)))
 OR EXISTS(SELECT 1 FROM xlan_drops d LEFT JOIN wallets w ON w.uid=d.sponsor AND w.asset=d.asset AND w.wallet='xlan_pool' WHERE w.uid IS NULL)
 OR EXISTS(SELECT 1 FROM audit a LEFT JOIN xlan_drops d ON d.id=a.target WHERE a.action GLOB 'xlan_drop_*' AND
   (d.sponsor IS NOT a.actor OR a.reason IS NOT json_extract(d.terms,'$.commitment')
    OR a.action NOT IN('xlan_drop_publish','xlan_drop_complete') OR (a.action='xlan_drop_complete' AND d.completed_ms IS NULL)))
 OR EXISTS(SELECT 1 FROM xlan_drops d WHERE (SELECT count(*) FROM audit a WHERE a.target=d.id AND a.action='xlan_drop_publish')<>1
   OR (SELECT count(*) FROM audit a WHERE a.target=d.id AND a.action='xlan_drop_complete')<>(d.completed_ms IS NOT NULL))";

fn check(db: &Connection, d: &Record, previous: i64) -> Result<bool> {
    let t = read_terms(&d.get::<_, String>("terms")?)?;
    let w = t.window()?;
    let key = d.get::<_, String>("id")?;
    let at = d.get::<_, i64>("created_ms")?;
    let seq = d.get::<_, i64>("seq")?;
    let stamp = d.get::<_, String>("stamp")?;
    let original = json!({"kind":POST,"terms":t,"stamp":stamp});
    if t.previous != previous.to_string()
        || t.owner != d.get::<_, String>("sponsor")?
        || t.asset != d.get::<_, String>("asset")?
        || !(w.end..t.expires_ms).contains(&at)
        || w.budget != d.get::<_, i64>("budget")?
        || ack(&key, seq, &t, at, d.get("debit")?, d.get("reserve")?)
            .to_string()
            .as_str()
            != d.get::<_, String>("result")?
        || digest(original.to_string().as_bytes()) != d.get::<_, String>("fingerprint")?
    {
        return Ok(false);
    }
    let mut book = weights::Book::new(w)?;
    let mut st = db.prepare(&format!("{} ORDER BY s.seq", weights::SOURCE))?;
    let mut inputs = st.query([w.through])?;
    while let Some(r) = inputs.next()? {
        let p = weights::Point {
            seq: r.get(0)?,
            uid: r.get(1)?,
            id: r.get(2)?,
            before: r.get(3)?,
            delta: r.get(4)?,
            at: r.get(5)?,
            valid: r.get::<_, Option<bool>>(6)? == Some(true),
        };
        if book.add(p).is_err() {
            return Ok(false);
        }
    }
    let Ok(plan) = book.finish() else {
        return Ok(false);
    };
    if t.verify(w, &plan).is_err() {
        return Ok(false);
    }
    let mut st=db.prepare("SELECT r.*,m.free_after FROM xlan_drop_receipts r LEFT JOIN movements m ON m.seq=r.debit WHERE campaign=? ORDER BY ordinal")?;
    let mut rows = st.query([&key])?;
    let (mut n, mut paid) = (0usize, 0i64);
    while let Some(r) = rows.next()? {
        let Some(x) = plan.rows.get(n) else {
            return Ok(false);
        };
        n += 1;
        paid += x.amount;
        if r.get::<_, i64>("ordinal")? != n as i64
            || r.get::<_, String>("uid")? != x.uid
            || r.get::<_, String>("weight")? != x.weight.to_string()
            || r.get::<_, i64>("opening")? != x.opening
            || r.get::<_, i64>("closing")? != x.closing
            || r.get::<_, i64>("changes")? != x.changes
            || r.get::<_, i64>("amount")? != x.amount
            || (x.amount > 0 && r.get::<_, Option<i64>>("free_after")? != Some(w.budget - paid))
        {
            return Ok(false);
        }
    }
    let closed = d.get::<_, Option<i64>>("completed_ms")?.is_some();
    Ok(n as i64 == d.get::<_, i64>("done")?
        && paid == d.get::<_, i64>("paid")?
        && closed == (n == plan.rows.len())
        && d.get::<_, Option<i64>>("returned")?.is_some() == (closed && w.budget > paid))
}
pub fn ledger(db: &Connection) -> Result<(i64, bool)> {
    let n = db.query_row(TABLES, [], |r| r.get::<_, i64>(0))?;
    if n != 2 {
        return Ok((
            0,
            n == 0 && !db.query_row(USED, [], |r| r.get::<_, bool>(0))?,
        ));
    }
    let count = db.query_row("SELECT count(*) FROM xlan_drop_receipts", [], |r| {
        r.get::<_, i64>(0)
    })?;
    if db.query_row(BAD, [], |r| r.get::<_, bool>(0))? {
        return Ok((count, false));
    }
    let mut st=db.prepare("SELECT d.*,c.result,c.fingerprint FROM xlan_drops d JOIN commands c ON c.uid=d.sponsor AND c.nonce=d.nonce ORDER BY d.seq")?;
    let mut rows = st.query([])?;
    let mut cursors = HashMap::new();
    while let Some(d) = rows.next()? {
        let prev = cursors.entry(d.get::<_, String>("asset")?).or_insert(0i64);
        if !check(db, d, *prev).unwrap_or(false) {
            return Ok((count, false));
        }
        *prev = d.get("seq")?;
    }
    Ok((count, true))
}
