use super::*;
use std::collections::{BTreeMap, HashMap};

const TABLES: &str = "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN ('outbound_rules','outbound_void','outbound_events','outbound_migration')";
const PRIOR: &str = "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name GLOB 'outbound_*') OR EXISTS(SELECT 1 FROM audit WHERE action='outbound_rule')";
const SOURCE: &str = include_str!("../../outbound_sources.sql");
const SCHEMA: &str = include_str!("../../outbound.sql");
const MARKER: &str = "SELECT last_legacy FROM outbound_migration WHERE id=1";
const WARNING: &str = "转出保护账本不完整，请从核验过的备份恢复";
// A dropped or substituted enforcement trigger must not silently become
// a fresh installation on the next start.
fn definitions() -> impl Iterator<Item = (&'static str, &'static str)> {
    SCHEMA.split("\nCREATE ").filter_map(|s| {
        let (kind, body) = s.split_once(" IF NOT EXISTS ")?;
        if !matches!(kind, "TRIGGER" | "VIEW") {
            return None;
        }
        Some((
            body.split_ascii_whitespace().next()?,
            body.split(";\n--").next()?.trim_end().trim_end_matches(';'),
        ))
    })
}
fn matches_definition(stored: &str, expected: &str) -> bool {
    stored
        .strip_prefix("CREATE TRIGGER ")
        .or_else(|| stored.strip_prefix("CREATE VIEW "))
        == Some(expected)
}
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(TABLES).fetch_one(&mut *c).await?;
    if n == 0 {
        ensure(
            !sqlx::query_scalar::<_, bool>(PRIOR)
                .fetch_one(&mut *c)
                .await?,
            WARNING,
        )?;
        sqlx::raw_sql(SCHEMA).execute(&mut *c).await?;
        // All previous holds precede their terminal events, including orders
        // still open during upgrade. Do not reinsert history on a second start.
        sqlx::query(&format!(
            "INSERT INTO outbound_events(uid,asset,quantity,kind,ref,phase,at,legacy)
  SELECT s.*,1 FROM ({SOURCE}) s ORDER BY phase<>'hold',at,kind,ref"
        ))
        .execute(&mut *c)
        .await?;
        sqlx::query(
            "INSERT INTO outbound_migration SELECT 1,COALESCE(MAX(seq),0) FROM outbound_events",
        )
        .execute(&mut *c)
        .await?;
    } else {
        ensure(n == 4, WARNING)?
    }
    let last: Option<i64> = sqlx::query_scalar(MARKER).fetch_optional(&mut *c).await?;
    ensure(last.is_some(), WARNING)?;
    for (name, expected) in definitions() {
        let body: Option<String> = sqlx::query_scalar("SELECT sql FROM sqlite_schema WHERE name=?")
            .bind(name)
            .fetch_optional(&mut *c)
            .await?;
        ensure(
            body.is_some_and(|s| matches_definition(&s, expected)),
            WARNING,
        )?;
    }
    Ok(())
}
#[derive(Default)]
struct Usage {
    held: i128,
    settled: i128,
    recent: BTreeMap<i64, i128>,
}
impl Usage {
    fn record(
        &mut self,
        kind: &str,
        phase: &str,
        t: i64,
        quantity: i128,
        check: Option<Rule>,
        locked: i64,
    ) -> bool {
        while self
            .recent
            .first_key_value()
            .is_some_and(|(at, _)| *at <= t - DAY)
        {
            self.settled -= self.recent.pop_first().unwrap().1;
        }
        if (phase == "hold" || kind == "pay")
            && (locked > t
                || check
                    .and_then(|r| r.cap(t))
                    .is_some_and(|v| self.held + self.settled + quantity > i128::from(v)))
        {
            return false;
        }
        if phase == "hold" {
            self.held += quantity
        } else {
            if kind != "pay" {
                self.held -= quantity
            }
            if phase == "settled" {
                self.settled += quantity;
                *self.recent.entry(t).or_default() += quantity;
            }
        }
        self.held >= 0
    }
}
pub fn ledger(db: &rusqlite::Connection) -> Result<(i64, i64, bool)> {
    let n: i64 = db.query_row(TABLES, [], |r| r.get(0))?;
    if n != 4 {
        return Ok((
            0,
            0,
            n == 0 && !db.query_row(PRIOR, [], |r| r.get::<_, bool>(0))?,
        ));
    }
    let (rules, events): (i64, i64) = db.query_row(
        "SELECT (SELECT COUNT(*) FROM outbound_rules),(SELECT COUNT(*) FROM outbound_events)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let bad = (rules, events, false);
    for (name, expected) in definitions() {
        let body: String = db.query_row(
            "SELECT COALESCE((SELECT sql FROM sqlite_schema WHERE name=?),'')",
            [name],
            |r| r.get(0),
        )?;
        if !matches_definition(&body, expected) {
            return Ok(bad);
        }
    }
    let boundary: i64 =
        db.query_row(&format!("SELECT COALESCE(({MARKER}),-1)"), [], |r| r.get(0))?;
    if boundary < 0 || boundary > events {
        return Ok(bad);
    }
    let mismatch:bool=db.query_row(&format!("WITH source AS ({SOURCE})
 SELECT (SELECT COUNT(*) FROM source)<>?1 OR EXISTS(
 SELECT 1 FROM source s LEFT JOIN outbound_events e ON s.kind=e.kind AND s.ref=e.ref AND s.phase=e.phase
 WHERE e.seq IS NULL OR s.uid<>e.uid OR s.asset<>e.asset OR s.quantity<>e.quantity OR s.at<>e.at OR e.legacy<>(e.seq<=?2))
 OR EXISTS(SELECT 1 FROM outbound_events e LEFT JOIN outbound_events h ON h.kind=e.kind AND h.ref=e.ref AND h.phase='hold'
 WHERE e.kind<>'pay' AND e.phase<>'hold' AND (h.seq IS NULL OR e.seq<=h.seq))
 OR (SELECT COUNT(*) FROM audit WHERE action='outbound_rule')<>?3 OR EXISTS(
 SELECT 1 FROM outbound_rules r LEFT JOIN email_challenges m ON m.id=r.challenge
 LEFT JOIN outbound_void v ON v.uid=r.uid AND v.nonce=r.nonce
 WHERE v.nonce IS NOT NULL OR NOT EXISTS(SELECT 1 FROM audit a WHERE a.actor=r.uid AND a.action='outbound_rule' AND a.target=r.id)
 OR (m.id IS NOT NULL AND (m.purpose<>'outbound_rule' OR m.status<>'used' OR m.uid IS NOT r.uid OR m.generation<>r.generation OR m.created>r.created OR m.expires<r.created)))"),[events,boundary,rules],|r|r.get(0))?;
    if mismatch {
        return Ok(bad);
    }
    let mut policies = HashMap::new();
    let mut revisions = HashMap::new();
    let mut usage = HashMap::<_, Usage>::new();
    let mut flows = db.prepare("SELECT * FROM outbound_events ORDER BY seq")?;
    let mut flows = flows.query([])?;
    let mut changes = db.prepare("SELECT * FROM outbound_rules ORDER BY seq")?;
    let mut changes = changes.query([])?;
    let mut done = 0;
    loop {
        let next = changes.next()?;
        let high = match next {
            Some(r) => r.get("after_event")?,
            None => events,
        };
        if high < done || high < boundary || high > events {
            return Ok(bad);
        }
        while done < high {
            let Some(r) = flows.next()? else {
                return Ok(bad);
            };
            done += 1;
            if r.get::<_, i64>("seq")? != done {
                return Ok(bad);
            }
            let uid: String = r.get("uid")?;
            let key = (uid.clone(), r.get::<_, String>("asset")?);
            let lock = policies
                .get(&(uid, "ALL".to_string()))
                .map_or(0, |r: &Rule| r.ends);
            let check = policies.get(&key).copied();
            if !usage.entry(key).or_default().record(
                &r.get::<_, String>("kind")?,
                &r.get::<_, String>("phase")?,
                r.get("at")?,
                r.get::<_, i64>("quantity")?.into(),
                check,
                lock,
            ) {
                return Ok(bad);
            }
        }
        let Some(r) = next else { break };
        let uid: String = r.get("uid")?;
        let rev = revisions.entry(uid.clone()).or_insert(0);
        let Ok(q) = serde_json::from_str::<Terms>(&r.get::<_, String>("request")?) else {
            return Ok(bad);
        };
        let key = (uid, q.asset.clone());
        let last = policies.get(&key).copied().unwrap_or_default();
        let created: i64 = r.get("created")?;
        if !(0..i64::MAX - 7 * DAY).contains(&created) {
            return Ok(bad);
        }
        let Ok(plan) = q.plan(*rev, last, created) else {
            return Ok(bad);
        };
        *rev += 1;
        if r.get::<_, i64>("revision")? != *rev
            || q.fingerprint() != r.get::<_, String>("fingerprint")?
            || r.get::<_, String>("asset")? != q.asset
            || r.get::<_, String>("action")? != q.action
            || plan
                != (Rule {
                    prior: r.get("prior")?,
                    amount: r.get("amount")?,
                    starts: r.get("starts")?,
                    ends: r.get("ends")?,
                })
        {
            return Ok(bad);
        }
        policies.insert(key, plan);
    }
    Ok((rules, events, true))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn holds_do_not_expire_and_settlement_only_counts_once() {
        let mut u = Usage::default();
        let r = Some(Rule {
            amount: Some(8),
            ..Default::default()
        });
        assert!(u.record("c2c", "hold", 1, 7, r, 0));
        assert!(!u.record("pay", "settled", DAY + 1, 2, r, 0));
        assert!(u.record("c2c", "settled", DAY + 2, 7, r, DAY + 3));
        assert!(!u.record("pay", "settled", DAY + 2, 1, r, DAY + 3));
        assert!(u.record("pay", "settled", DAY + 3, 1, r, DAY + 3));
        assert!(!u.record("pay", "settled", DAY * 2 + 1, 1, r, 0));
        assert!(u.record("pay", "settled", DAY * 2 + 2, 7, r, 0));
    }
}
