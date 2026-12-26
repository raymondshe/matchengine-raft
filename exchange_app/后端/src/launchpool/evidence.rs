//! Read-only audit. Replay every subscription and redemption, including
//! members who exited early. Rebuild the denominator and all credits.
use super::*;
use rusqlite::{Connection as Db, Row as Record, params};
use std::collections::BTreeMap;
const SCHEMA: &str = "SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN ('launch_pools','launch_members','launch_events')";
const USED:&str="SELECT EXISTS(SELECT 1 FROM audit WHERE action GLOB 'launch_*')
 OR EXISTS(SELECT 1 FROM movements WHERE wallet='launch_pool' OR reason GLOB '奖励池*' OR (asset='XLAN' AND held_delta<>0))
 OR EXISTS(SELECT 1 FROM wallets WHERE wallet='launch_pool' OR (asset='XLAN' AND held<>0))";
pub const BAD_LOCKS:&str="SELECT EXISTS(SELECT 1 FROM wallets w WHERE w.asset='XLAN'
 AND w.held<>COALESCE((SELECT SUM(j.amount) FROM launch_members j WHERE j.uid=w.uid AND j.settled=0),0))
 OR EXISTS(SELECT 1 FROM launch_members j WHERE j.amount>0 AND NOT EXISTS(SELECT 1 FROM wallets w WHERE w.uid=j.uid AND w.asset='XLAN' AND w.wallet='funding'))
 OR EXISTS(SELECT 1 FROM launch_events e LEFT JOIN movements m ON m.seq=e.lock_move
 WHERE (e.after_fill<>0 AND NOT EXISTS(SELECT 1 FROM fills WHERE seq=e.after_fill))
 OR (e.delta<>0 AND (m.uid IS NOT e.uid OR m.asset IS NOT 'XLAN' OR m.wallet IS NOT 'funding' OR m.ref IS NOT e.id
  OR m.held_delta IS NOT e.delta OR m.free_delta IS NOT -e.delta OR m.reason IS NOT CASE e.action WHEN 'stake' THEN '奖励池投入' WHEN 'redeem' THEN '奖励池赎回' ELSE '奖励池到期解锁' END)))
 OR EXISTS(SELECT 1 FROM movements m WHERE m.asset='XLAN' AND m.held_delta<>0
  AND NOT EXISTS(SELECT 1 FROM launch_events e WHERE e.lock_move=m.seq AND e.delta=m.held_delta AND e.uid=m.uid))
 OR EXISTS(SELECT 1 FROM (SELECT after_fill,LAG(after_fill) OVER (ORDER BY seq) prev FROM launch_events) WHERE prev>after_fill)";
const BAD_VAULT:&str="SELECT EXISTS(SELECT 1 FROM launch_events e LEFT JOIN launch_pools p ON p.id=e.pool
 LEFT JOIN movements d ON d.seq=e.debit LEFT JOIN movements m ON m.seq=e.credit LEFT JOIN users u ON u.id=e.uid
 WHERE p.id IS NULL OR u.role IS NOT CASE WHEN e.action IN ('stake','redeem','settle') THEN 'customer' ELSE 'admin' END
 OR (e.paid>0 AND (d.seq>=m.seq OR d.uid IS NOT p.sponsor OR d.ref IS NOT e.id OR m.uid IS NOT e.uid OR m.ref IS NOT e.id OR d.asset IS NOT p.asset OR m.asset IS NOT p.asset
 OR d.wallet IS NOT CASE WHEN e.action='publish' THEN 'funding' ELSE 'launch_pool' END
 OR m.wallet IS NOT CASE e.action WHEN 'publish' THEN 'launch_pool' WHEN 'settle' THEN 'spot' ELSE 'funding' END
 OR d.free_delta IS NOT -e.paid OR m.free_delta IS NOT e.paid OR m.held_delta<>0 OR d.held_delta<>0 OR m.reason IS NOT d.reason
 OR d.reason IS NOT CASE e.action WHEN 'publish' THEN '奖励池备付' WHEN 'settle' THEN '奖励池发奖' ELSE '奖励池余款退回' END)))
 OR EXISTS(SELECT 1 FROM movements m LEFT JOIN launch_events e ON e.id=m.ref
   WHERE (m.wallet='launch_pool' OR m.reason GLOB '奖励池*' OR e.id IS NOT NULL)
     AND m.seq IS NOT e.lock_move AND m.seq IS NOT e.credit AND m.seq IS NOT e.debit)
 OR EXISTS(SELECT 1 FROM wallets w LEFT JOIN launch_pools p ON p.sponsor=w.uid AND p.asset=w.asset AND p.completed_ms IS NULL
    WHERE w.wallet='launch_pool' AND (w.held<>0 OR w.free<>COALESCE(p.budget-p.paid,0)))
 OR EXISTS(SELECT 1 FROM launch_pools p LEFT JOIN wallets w ON w.uid=p.sponsor AND w.asset=p.asset AND w.wallet='launch_pool' WHERE w.uid IS NULL)
 OR EXISTS(SELECT 1 FROM launch_members m LEFT JOIN launch_pools p ON p.id=m.pool WHERE p.id IS NULL)
 OR EXISTS(SELECT 1 FROM audit a LEFT JOIN launch_events e ON e.id=a.target WHERE a.action GLOB 'launch_*' AND
   (e.uid IS NOT a.actor OR a.action IS NOT 'launch_'||e.action OR a.reason IS NOT e.pool))
 OR (SELECT count(*) FROM audit WHERE action GLOB 'launch_*')<>(SELECT count(*) FROM launch_events)
 OR EXISTS(SELECT 1 FROM commands c WHERE json_type(result,'$.lockMove') IS NOT NULL AND json_type(result,'$.pool')='text'
   AND json_type(result,'$.position')='text' AND NOT EXISTS(SELECT 1 FROM launch_events e WHERE e.uid=c.uid AND e.nonce=c.nonce))";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    if n != 3 {
        let marker: i64 = sqlx::query_scalar("PRAGMA application_id")
            .fetch_one(&mut *c)
            .await?;
        ensure(
            n == 0
                && marker & crate::ledger::LAUNCHPOOL == 0
                && !sqlx::query_scalar::<_, bool>(USED)
                    .fetch_one(&mut *c)
                    .await?,
            "奖励池记录缺失，请恢复原账本",
        )?;
    }
    sqlx::raw_sql(include_str!("../../launchpool.sql"))
        .execute(c)
        .await?;
    Ok(())
}
fn proof(e: &settlement::Event, r: &Record, pool: &str, asset: &str) -> Result<Option<Terms>> {
    let raw: Option<String> = r.get("intent")?;
    let Some(raw) = raw else { return Ok(None) };
    let v: Value = serde_json::from_str(&raw).map_err(|_| bad("原申请格式错误"))?;
    let t: Terms = serde_json::from_value(v["terms"].clone()).map_err(|_| bad("原试算格式错误"))?;
    let result = e.receipt(
        pool,
        asset,
        r.get("seq")?,
        r.get("lock_move")?,
        r.get("debit")?,
        r.get("credit")?,
    );
    ensure(
        t.owner == e.owner
            && t.action == e.action
            && t.id == e.id
            && t.asset == asset
            && t.pool == pool
            && v == json!({"kind":kind(e.action),"terms":t,"stamp":text(&v,"stamp",64)?})
            && digest(raw.as_bytes()) == r.get::<_, String>("fingerprint")?
            && result.to_string().as_str() == r.get::<_, String>("result")?
            && (t.quoted_ms..t.expires_ms).contains(&e.at)
            && t.expires_ms
                == t.quoted_ms
                    .checked_add(TTL)
                    .ok_or_else(|| bad("无效时限"))?
                    .min(t.end_ms.unwrap_or(i64::MAX)),
        "奖励池原授权或回执不符",
    )?;
    Ok(Some(t))
}
fn check(db: &Db, p: &Record, previous: i64) -> Result<bool> {
    let key = p.get::<_, String>("id")?;
    let asset = p.get::<_, String>("asset")?;
    let sponsor = p.get::<_, String>("sponsor")?;
    let cap: i64 = p.get("cap")?;
    let budget: i64 = p.get("budget")?;
    let start: i64 = p.get("start_ms")?;
    let end: i64 = p.get("end_ms")?;
    let mut members = BTreeMap::<String, Member>::new();
    let mut policy = previous.to_string();
    let mut st = db.prepare(
        "SELECT e.*,c.result,c.fingerprint,l.held_after,l.free_after,m.free_after sponsor_after,
        (SELECT count(*) FROM audit a WHERE a.target=e.id AND a.action GLOB 'launch_*') proofs
        FROM launch_events e LEFT JOIN commands c ON c.uid=e.uid AND c.nonce=e.nonce
        LEFT JOIN movements l ON l.seq=e.lock_move LEFT JOIN movements m ON m.seq=e.debit
        WHERE e.pool=? ORDER BY e.seq",
    )?;
    let mut rows = st.query([&key])?;
    let (mut paused, mut published, mut completed) = (false, false, None);
    let (mut locked, mut total, mut since, mut paid, mut done, mut returned) =
        (0i64, 0i128, start, 0i64, 0i64, 0i64);
    while let Some(r) = rows.next()? {
        let uid = r.get::<_, String>("uid")?;
        let id = r.get::<_, String>("id")?;
        let action = r.get::<_, String>("action")?;
        let e = settlement::Event {
            id: &id,
            action: &action,
            owner: &uid,
            at: r.get("at_ms")?,
            delta: r.get("delta")?,
            left: r.get("remaining")?,
            weight: parse(&r.get::<_, String>("weight")?)?,
            paid: r.get("paid")?,
        };
        let signed = proof(&e, r, &key, &asset)?;
        if r.get::<_, i64>("proofs")? != 1
            || completed.is_some()
            || (action == "publish") == published
            || (admin_action(&action) || action == "return") != (uid == sponsor)
            || e.at < since
            || signed.is_some() != (e.at < end)
            || e.delta.unsigned_abs() > CAP as u64
        {
            return Ok(false);
        }
        if let Some(t) = &signed
            && (t.cap != fmt(cap)
                || t.budget != fmt(budget)
                || t.minutes != (end - start) / 60000
                || t.policy != policy
                || t.end_ms != (action != "publish").then_some(end)
                || t.amount != fmt(e.delta.abs()))
        {
            return Ok(false);
        }
        total = accrue(total, locked, since, e.at.min(end))?;
        since = e.at.min(end);
        match action.as_str() {
            "publish" => {
                if id != key
                    || e.at != start
                    || e.paid != budget
                    || e.weight != 0
                    || e.left != 0
                    || signed.ok_or_else(|| bad("缺少发布申请"))?.available
                        != fmt(r
                            .get::<_, i64>("sponsor_after")?
                            .checked_add(budget)
                            .ok_or_else(|| bad("发布余额异常"))?)
                {
                    return Ok(false);
                }
                policy = id.clone();
                published = true;
            }
            "pause" | "resume" => {
                if signed.is_none()
                    || paused != (action == "resume")
                    || e.weight != 0
                    || e.left != 0
                {
                    return Ok(false);
                }
                paused = !paused;
                policy = id.clone();
            }
            "stake" | "redeem" | "settle" => {
                let m = members.entry(uid.clone()).or_default();
                if m.settled
                    || (m.id.is_empty() && action != "stake")
                    || e.weight != m.value(since)?
                    || e.left != m.amount + e.delta
                    || e.left > cap
                {
                    return Ok(false);
                }
                if action == "settle" {
                    if e.at < end || e.paid != share(budget, e.weight, total)? || e.left != 0 {
                        return Ok(false);
                    }
                    m.settled = true;
                    paid = paid
                        .checked_add(e.paid)
                        .ok_or_else(|| bad("奖励发放溢出"))?;
                    done += 1;
                } else {
                    let t = signed.ok_or_else(|| bad("缺少投入或赎回授权"))?;
                    if (paused && action == "stake")
                        || t.revision != m.revision
                        || t.position != fmt(m.amount)
                        || t.remaining != fmt(e.left)
                        || t.available
                            != fmt(r
                                .get::<_, i64>("free_after")?
                                .checked_add(e.delta)
                                .ok_or_else(|| bad("可用金额非法"))?)
                        || t.locked
                            != fmt(r
                                .get::<_, i64>("held_after")?
                                .checked_sub(e.delta)
                                .ok_or_else(|| bad("冻结金额非法"))?)
                    {
                        return Ok(false);
                    }
                    if m.id.is_empty() {
                        m.id = id.clone();
                        m.created = e.at;
                    }
                }
                locked += e.delta;
                if !(0..=CAP).contains(&locked) {
                    return Ok(false);
                }
                m.amount = e.left;
                m.since = since;
                m.weight = e.weight;
                m.revision = id;
            }
            "return" => {
                if e.at < end
                    || locked != 0
                    || done != members.len() as i64
                    || e.paid != budget - paid
                    || e.weight != total
                    || e.left != 0
                {
                    return Ok(false);
                }
                completed = Some(e.at);
                returned = e.paid;
            }
            _ => return Ok(false),
        }
    }
    let mut q = db.prepare("SELECT * FROM launch_members WHERE pool=?")?;
    let count = members.len() as i64;
    let mut rows = q.query(params![key])?;
    let mut sum = 0i128;
    while let Some(r) = rows.next()? {
        let m = Member {
            id: r.get("id")?,
            amount: r.get("amount")?,
            since: r.get("since_ms")?,
            weight: parse(&r.get::<_, String>("weight")?)?,
            created: r.get("created_ms")?,
            revision: r.get("revision")?,
            settled: r.get("settled")?,
        };
        sum = sum
            .checked_add(m.value(since)?)
            .ok_or_else(|| bad("权重溢出"))?;
        if members.remove(&r.get::<_, String>("uid")?) != Some(m) {
            return Ok(false);
        }
    }
    Ok(published
        && members.is_empty()
        && count == p.get::<_, i64>("participants")?
        && completed == p.get::<_, Option<i64>>("completed_ms")?
        && done == p.get::<_, i64>("done")?
        && paid == p.get::<_, i64>("paid")?
        && returned == p.get::<_, i64>("returned")?
        && locked == p.get::<_, i64>("locked")?
        && sum == total
        && total.to_string() == p.get::<_, String>("weight")?
        && since == p.get::<_, i64>("through_ms")?
        && paused == p.get::<_, bool>("paused")?
        && policy == p.get::<_, String>("policy")?)
}
pub fn ledger(db: &Db) -> Result<(i64, i64, bool)> {
    let n: i64 = db.query_row(SCHEMA, [], |r| r.get(0))?;
    if n != 3 {
        let m: i64 = db.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        return Ok((
            0,
            0,
            n == 0
                && m & crate::ledger::LAUNCHPOOL == 0
                && !db.query_row(USED, [], |r| r.get::<_, bool>(0))?,
        ));
    }
    let events: i64 = db.query_row("SELECT COUNT(*) FROM launch_events", [], |r| r.get(0))?;
    let mut valid = !db.query_row(BAD_LOCKS, [], |r| r.get::<_, bool>(0))?
        && !db.query_row(BAD_VAULT, [], |r| r.get::<_, bool>(0))?;
    let mut st = db.prepare("SELECT * FROM launch_pools ORDER BY seq")?;
    let mut rows = st.query([])?;
    let mut previous = BTreeMap::new();
    let mut count = 0;
    while let Some(p) = rows.next()? {
        let prior = previous
            .insert(p.get::<_, String>("asset")?, p.get::<_, i64>("seq")?)
            .unwrap_or(0);
        valid &= matches!(check(db, p, prior), Ok(true));
        count += 1;
    }
    Ok((count, events, valid))
}
