use super::*;
use rusqlite::{Connection, Row as Record};
use std::collections::HashMap;

const TABLES: &str = "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN ('earn_products','earn_positions','earn_events')";
const USED:&str="SELECT EXISTS(SELECT 1 FROM wallets WHERE wallet IN ('earn','earn_budget'))
   OR EXISTS(SELECT 1 FROM audit WHERE action GLOB 'earn_*')
   OR EXISTS(SELECT 1 FROM movements WHERE reason GLOB '活期*' OR wallet IN ('earn','earn_budget'))";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let count: i64 = sqlx::query_scalar(TABLES).fetch_one(&mut *c).await?;
    ensure(
        count == 3
            || (count == 0
                && !sqlx::query_scalar::<_, bool>(USED)
                    .fetch_one(&mut *c)
                    .await?),
        "活期账本不完整，请恢复原账本",
    )?;
    sqlx::raw_sql(include_str!("../../earn.sql"))
        .execute(&mut *c)
        .await?;
    reinvest::install(c).await
}
fn product(r: &Record) -> rusqlite::Result<Product> {
    Ok(Product {
        id: r.get("id")?,
        asset: r.get("asset")?,
        admin: r.get("admin")?,
        cap: r.get("cap")?,
        personal: r.get("personal")?,
        bps: r.get("bps")?,
        start: r.get("start")?,
        ends: r.get("ends")?,
        budget: r.get("budget")?,
        enabled: r.get("enabled")?,
        revision: r.get("revision")?,
        principal: r.get("principal")?,
        paid: r.get("paid")?,
        updated: r.get("updated")?,
        closed: r.get("closed")?,
    })
}
const DIFFERENCES:&str="SELECT
 EXISTS(SELECT 1 FROM earn_events e LEFT JOIN earn_products p ON p.id=e.product WHERE p.id IS NULL)
 OR EXISTS(SELECT 1 FROM earn_positions x LEFT JOIN earn_products p ON p.id=x.product WHERE p.id IS NULL)
 OR EXISTS(SELECT 1 FROM earn_events e LEFT JOIN commands c ON c.uid=e.uid AND c.nonce=e.nonce WHERE e.nonce IS NOT NULL AND
    (json_extract(c.result,'$.id') IS NOT e.id OR json_extract(c.result,'$.product') IS NOT e.product OR json_extract(c.result,'$.owner') IS NOT e.uid
     OR json_extract(c.result,'$.state') IS NOT e.op OR json_extract(c.result,'$.created') IS NOT e.created OR json_extract(c.result,'$.account') IS NOT e.account))
 OR EXISTS(SELECT 1 FROM audit a LEFT JOIN earn_events e ON e.id=a.target WHERE a.action GLOB 'earn_*'
    AND (a.action IS NOT 'earn_'||e.op OR a.reason IS NOT e.product OR a.actor IS NOT e.uid OR a.created<e.created))
 OR (SELECT count(DISTINCT target) FROM audit WHERE action GLOB 'earn_*') != (SELECT count(*) FROM earn_events)
 OR (SELECT count(*) FROM audit WHERE action GLOB 'earn_*') != (SELECT count(*) FROM earn_events)
 OR EXISTS(SELECT 1 FROM movements m LEFT JOIN earn_events e ON e.id=m.ref WHERE (m.wallet IN ('earn','earn_budget') OR m.reason GLOB '活期*' OR e.id IS NOT NULL)
    AND m.seq IS NOT e.debit AND m.seq IS NOT e.credit AND m.seq IS NOT e.reward_debit AND m.seq IS NOT e.reward_credit)
 OR EXISTS(WITH expected(uid,wallet,asset,amount) AS (
    SELECT x.uid,'earn',p.asset,x.principal FROM earn_positions x JOIN earn_products p ON p.id=x.product WHERE p.closed IS NULL
    UNION ALL SELECT admin,'earn_budget',asset,budget-paid FROM earn_products WHERE closed IS NULL
    UNION ALL SELECT uid,wallet,asset,-free FROM wallets WHERE wallet IN ('earn','earn_budget'))
    SELECT 1 FROM expected GROUP BY uid,wallet,asset HAVING sum(amount)<>0)
 OR EXISTS(SELECT 1 FROM wallets WHERE wallet IN ('earn','earn_budget') AND held<>0)
 OR EXISTS(SELECT 1 FROM earn_products a JOIN earn_products b ON a.asset=b.asset AND a.id<>b.id
    WHERE a.start<coalesce(b.closed,9223372036854775807) AND b.start<coalesce(a.closed,9223372036854775807))";
fn reconcile(db: &Connection, original: Product, extended: bool) -> Result<bool> {
    let mut p = Product {
        enabled: true,
        revision: 1,
        principal: 0,
        paid: 0,
        closed: None,
        updated: original.start,
        ..original.clone()
    };
    if p.required().ok() != Some(p.budget) || !COINS.contains(&p.asset.as_str()) {
        return Ok(false);
    }
    let mut stmt = db.prepare(
        "SELECT e.*,u.role,c.result FROM earn_events e JOIN users u ON u.id=e.uid
        LEFT JOIN commands c ON e.uid=c.uid AND e.nonce=c.nonce WHERE product=? ORDER BY e.seq",
    )?;
    let mut movements=db.prepare("SELECT count(*) FROM movements WHERE seq=? AND ref=? AND uid=? AND wallet=? AND asset=? AND free_delta=? AND held_delta=0 AND reason=? AND created>=?")?;
    let mut rows = stmt.query([&p.id])?;
    let mut positions = HashMap::<String, Position>::new();
    let mut first = true;
    let mut usage = HashMap::<i64, i64>::new();
    while let Some(r) = rows.next()? {
        let t: i64 = r.get("created")?;
        let uid: String = r.get("uid")?;
        let op: String = r.get("op")?;
        let role: String = r.get("role")?;
        let account: String = r.get("account")?;
        let amount: i64 = r.get("amount")?;
        let reward: i64 = r.get("reward")?;
        let reference: String = r.get("id")?;
        let at = t.min(p.ends);
        let automatic = matches!(op.as_str(), "reward" | "mature" | "close");
        if first != (op == "publish")
            || p.closed.is_some()
            || uid == POOL
            || t < p.updated
            || at != r.get::<_, i64>("through")?
            || !(0..=p.cap.max(p.budget)).contains(&amount)
            || !(0..=p.budget - p.paid).contains(&reward)
            || (t >= p.ends) != matches!(op.as_str(), "mature" | "close")
            || automatic != r.get::<_, Option<String>>("nonce")?.is_none()
            || !matches!(account.as_str(), "spot" | "funding")
        {
            return Ok(false);
        }
        first = false;
        let mut post = Position::default();
        let mut roll = None;
        if matches!(op.as_str(), "publish" | "pause" | "resume" | "close") {
            if role != "admin" || account != "funding" || reward != 0 {
                return Ok(false);
            }
            match op.as_str() {
                "publish" if uid == p.admin && t == p.start && amount == p.budget => (),
                "pause" | "resume" if amount == 0 && p.enabled == (op == "pause") => {
                    p.revision += 1;
                    p.enabled = op == "resume";
                }
                "close" if uid == p.admin && p.principal == 0 && p.budget - p.paid == amount => {
                    p.closed = Some(t);
                    p.enabled = false;
                }
                _ => return Ok(false),
            }
        } else {
            if role != "customer" {
                return Ok(false);
            }
            let x = positions.entry(uid.clone()).or_default();
            let n =
                x.principal as i128 * p.bps as i128 * (at - x.updated) as i128 + x.carry as i128;
            if n / DEN != reward as i128 {
                return Ok(false);
            }
            let delta = match op.as_str() {
                "subscribe"
                    if p.enabled
                        && amount > 0
                        && amount <= p.cap - p.principal
                        && amount <= p.personal - x.principal =>
                {
                    amount
                }
                "redeem" if amount > 0 && amount <= x.principal => -amount,
                "mature" if amount == x.principal && amount > 0 && account == "spot" => -amount,
                "collect" | "reward"
                    if amount <= reward
                        && reward > 0
                        && account == "spot"
                        && (op == "collect" || x.due.is_some_and(|d| d <= t)) =>
                {
                    if extended {
                        if !super::roll_audit::posting(db, r, &p, x, &mut usage, &mut roll)? {
                            return Ok(false);
                        }
                    } else if amount != 0 {
                        return Ok(false);
                    }
                    amount
                }
                _ => return Ok(false),
            };
            x.principal += delta;
            x.paid += reward;
            x.carry = (n % DEN) as i64;
            x.updated = at;
            x.due = x.next(&p);
            p.principal += delta;
            p.paid += reward;
            post = x.clone();
        }
        p.updated = t;
        if post.principal != r.get::<_, i64>("principal")?
            || post.paid != r.get::<_, i64>("paid")?
            || post.carry != r.get::<_, i64>("carry")?
        {
            return Ok(false);
        }
        if !automatic {
            let receipt: Value =
                serde_json::from_str(&r.get::<_, String>("result")?).unwrap_or_default();
            if receipt["asset"] != p.asset
                || receipt["bps"] != p.bps
                || receipt["start"] != p.start
                || receipt["ends"] != p.ends
                || receipt["reward"] != fmt(reward)
                || receipt["amount"] != fmt(if op == "collect" { reward } else { amount })
                || receipt.get("roll") != roll.as_ref()
                || receipt["principalAfter"] != fmt(post.principal)
                || receipt["paidAfter"] != fmt(post.paid)
                || (role == "admin"
                    && (receipt["cap"] != fmt(p.cap)
                        || receipt["budget"] != fmt(p.budget)
                        || receipt["personal"] != fmt(p.personal)))
            {
                return Ok(false);
            }
        }
        let (from, to, reason) = legs(&op, &account)?;
        for (column, owner, wallet, n, reason) in [
            ("debit", &uid, from, -amount, reason),
            ("credit", &uid, to, amount, reason),
            (
                "reward_debit",
                &p.admin,
                "earn_budget",
                -reward,
                "活期奖励拨付",
            ),
            ("reward_credit", &uid, "spot", reward, "活期奖励到账"),
        ] {
            let seq = r.get::<_, Option<i64>>(column)?;
            if (n != 0) != seq.is_some()
                || (n != 0
                    && movements.query_row(
                        rusqlite::params![seq, reference, owner, wallet, p.asset, n, reason, t],
                        |m| m.get::<_, i64>(0),
                    )? != 1)
            {
                return Ok(false);
            }
        }
    }
    if first || p != original {
        return Ok(false);
    }
    let mut stmt = db.prepare("SELECT * FROM earn_positions WHERE product=?")?;
    let mut rows = stmt.query([&p.id])?;
    while let Some(r) = rows.next()? {
        let x = Position {
            principal: r.get("principal")?,
            paid: r.get("paid")?,
            carry: r.get("carry")?,
            updated: r.get("updated")?,
            due: r.get("due")?,
        };
        if positions.remove(&r.get::<_, String>("uid")?) != Some(x) {
            return Ok(false);
        }
    }
    Ok(positions.is_empty())
}
pub fn ledger(db: &Connection) -> Result<(i64, bool)> {
    let n: i64 = db.query_row(TABLES, [], |r| r.get(0))?;
    if n != 3 {
        return Ok((
            0,
            n == 0 && !db.query_row(USED, [], |r| r.get::<_, bool>(0))?,
        ));
    }
    let count = db.query_row("SELECT count(*) FROM earn_events", [], |r| r.get(0))?;
    let extension: i64 = db.query_row(reinvest::TABLES, [], |r| r.get(0))?;
    let valid = match extension {
        0 => !db.query_row(reinvest::USED, [], |r| r.get::<_, bool>(0))?,
        2 => super::roll_audit::rules(db)?,
        _ => false,
    };
    if !valid || db.query_row(DIFFERENCES, [], |r| r.get::<_, bool>(0))? {
        return Ok((count, false));
    }
    let mut stmt = db.prepare("SELECT * FROM earn_products")?;
    for p in stmt.query_map([], product)? {
        if !reconcile(db, p?, extension == 2)? {
            return Ok((count, false));
        }
    }
    Ok((count, true))
}
