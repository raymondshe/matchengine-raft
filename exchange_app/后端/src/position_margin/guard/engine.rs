use super::*;
use crate::perp_insurance::Sample;

// The same indexed predicates feed the quick check and durable FIFO. Exact
// comparisons at execution handle price rounding at one-atom boundaries.
pub const DUE:&str="SELECT contract AS id FROM perp_guard_watch WHERE symbol=?1 AND side='long' AND warned=0 AND edge>=?2
    UNION SELECT contract AS id FROM perp_guard_watch WHERE symbol=?1 AND side='short' AND warned=0 AND edge<=?2";

pub async fn prepare(c: &mut SqliteConnection, symbol: &str, price: i64) -> Result<bool> {
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM perp_guard_watch WHERE symbol=?)",
    )
    .bind(symbol)
    .fetch_one(&mut *c)
    .await?
    {
        return Ok(false);
    }
    let rows = sqlx::query(
        "SELECT c.*,w.side,w.uid FROM perp_guard_watch w JOIN contracts c ON c.id=w.contract
        WHERE w.symbol=? AND w.dirty=1",
    )
    .bind(symbol)
    .fetch_all(&mut *c)
    .await?;
    for r in rows {
        let threshold = edge(Terms::read(&r), r.get::<&str, _>("side") == "long");
        sqlx::query("UPDATE perp_guard_watch SET dirty=0,edge=? WHERE contract=? AND uid=?")
            .bind(threshold)
            .bind(r.get::<&str, _>("id"))
            .bind(r.get::<&str, _>("uid"))
            .execute(&mut *c)
            .await?;
    }
    for (side, op) in [("long", "<"), ("short", ">")] {
        sqlx::query(&format!("UPDATE perp_guard_watch SET warned=0 WHERE symbol=? AND side=? AND warned=1 AND edge{op}?"))
            .bind(symbol).bind(side).bind(price).execute(&mut *c).await?;
    }
    Ok(sqlx::query_scalar(&format!("SELECT EXISTS({DUE})"))
        .bind(symbol)
        .bind(price)
        .fetch_one(c)
        .await?)
}
#[derive(Clone, Copy)]
pub(super) struct Check {
    pub terms: Terms,
    pub long: bool,
    pub mark: i64,
    pub leverage: Option<i64>,
    pub free: i64,
    pub held: i64,
    pub cap: i64,
    pub keep: i64,
    pub used: i64,
    pub age: i64,
    pub restricted: bool,
}
impl Check {
    pub(super) fn decide(self, mode: &str) -> (&'static str, i64) {
        let (equity, maintenance, warning) = own(self.terms, self.long, self.mark);
        if equity > maintenance {
            return (if equity <= warning { "warning" } else { "safe" }, 0);
        }
        if mode != "auto" {
            return ("alert", 0);
        }
        if self.restricted || self.leverage.is_none() {
            return ("restricted", 0);
        }
        if !(0..=FRESH).contains(&self.age) {
            return ("stale", 0);
        }
        if equity <= 0 {
            return ("depleted", 0);
        }
        let v = self.terms.at(self.mark);
        if (if self.long {
            v.short_equity
        } else {
            v.long_equity
        }) <= maintenance
        {
            return ("paired", 0);
        }
        let target =
            initial_at(self.terms.quantity, self.mark, self.leverage.unwrap()).max(maintenance + 1);
        let room = (self.cap - self.used).max(0);
        let margin = if self.long {
            self.terms.long_margin
        } else {
            self.terms.short_margin
        };
        let cash = (self.free - self.keep)
            .max(0)
            .min(i64::MAX - self.held)
            .min(i64::MAX - margin);
        // Never take a partial amount that would still trigger forced settlement.
        let need = maintenance - equity + 1;
        if i128::from(room) < need {
            return ("limit", 0);
        }
        if i128::from(cash) < need {
            return ("balance", 0);
        }
        (
            "added",
            (target - equity).min(i128::from(room.min(cash))) as i64,
        )
    }
}
pub async fn warn(c: &mut SqliteConnection, r: &SqliteRow, mark: i64, at: i64) -> Result<()> {
    let terms = Terms::read(r);
    for long in [true, false] {
        let (eq, maintenance, warning) = own(terms, long, mark);
        if eq > maintenance && eq <= warning {
            evaluate(c, r, Sample { mark, at, long }, true).await?;
        }
    }
    Ok(())
}
pub async fn rescue(c: &mut SqliteConnection, r: &SqliteRow, sample: Sample) -> Result<bool> {
    evaluate(c, r, sample, false).await
}
async fn evaluate(
    c: &mut SqliteConnection,
    r: &SqliteRow,
    sample: Sample,
    warning: bool,
) -> Result<bool> {
    let Sample { long, mark, at } = sample;
    let cid = r.get::<&str, _>("id");
    let uid = r.get::<&str, _>(if long { "buyer" } else { "seller" });
    let rule=sqlx::query("SELECT p.*,w.warned,u.role,u.frozen,u.banned FROM perp_guard_watch w
        JOIN perp_guard_rules p ON p.seq=w.rule JOIN users u ON u.id=w.uid
        WHERE w.contract=?1 AND w.uid=?2 AND p.contract=?1 AND p.uid=?2 AND p.observed_ms<?3
          AND p.revoked_ms IS NULL AND p.mode!='off' AND p.side=w.side AND p.symbol=w.symbol
          AND NOT EXISTS(SELECT 1 FROM perp_guard_events WHERE contract=?1 AND uid=?2 AND observed_ms=?3)")
        .bind(cid).bind(uid).bind(at).fetch_optional(&mut *c).await?;
    let Some(rule) = rule else { return Ok(false) };
    if warning && (rule.get::<bool, _>("warned") || !trade::fresh_mark(at)) {
        return Ok(false);
    }
    let user = User {
        id: uid.into(),
        role: rule.get("role"),
        frozen: rule.get("frozen"),
        banned: rule.get("banned"),
        merchant: String::new(),
    };
    let s = Snapshot::load(c, &user, cid).await?;
    if s.long != long
        || s.mark != Some((mark, at))
        || s.side() != rule.get::<&str, _>("side")
        || s.symbol != rule.get::<&str, _>("symbol")
        || s.terms.entry != rule.get::<i64, _>("entry")
    {
        return Ok(false);
    }
    let used = spent(c, uid, cid).await?;
    let now = now_ms();
    let q = Check {
        terms: s.terms,
        long,
        mark,
        leverage: s.rule().leverage,
        free: s.free,
        held: s.held,
        cap: rule.get("cap"),
        keep: rule.get("keep_free"),
        used,
        age: now.saturating_sub(at),
        restricted: user.frozen || user.banned || user.role != "customer",
    };
    let (state, amount) = q.decide(rule.get("mode"));
    if state == "safe" || (state == "warning") != warning {
        return Ok(false);
    }
    let reference = id();
    let (change, movement) = if amount > 0 {
        let mut terms = s.terms;
        if long {
            terms.long_margin += amount
        } else {
            terms.short_margin += amount
        }
        ensure(!terms.triggered(mark), "合约追加后仍处于强平状态")?;
        let proposal = Proposal {
            direction: "add".into(),
            amount,
            delta: amount,
            after: s.margin() + amount,
            free: s.free - amount,
            mark,
            marked_ms: at,
            bounds: terms.bounds(),
            tag: format!("guard/{reference}"),
        };
        let (seq, m) = apply_margin(c, &user, &s, &proposal, &reference, Origin::Automatic).await?;
        (Some(seq), Some(m))
    } else {
        (None, None)
    };
    if warning {
        sqlx::query("UPDATE perp_guard_watch SET warned=1 WHERE contract=? AND uid=?")
            .bind(cid)
            .bind(uid)
            .execute(&mut *c)
            .await?;
    }
    let peer = if long {
        s.terms.short_margin
    } else {
        s.terms.long_margin
    };
    sqlx::query("INSERT INTO perp_guard_events(id,rule,uid,contract,symbol,side,state,quantity,entry,leverage,margin,peer_margin,mark,observed_ms,created_ms,free,held,used,amount,adjustment,movement)
       VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)").bind(&reference).bind(rule.get::<i64,_>("seq")).bind(uid).bind(cid)
       .bind(&s.symbol).bind(s.side()).bind(state).bind(s.terms.quantity).bind(s.terms.entry).bind(q.leverage).bind(s.margin())
       .bind(peer).bind(mark).bind(at).bind(now).bind(s.free).bind(s.held).bind(used).bind(amount).bind(change).bind(movement)
       .execute(&mut *c).await?;
    audit(c, uid, "position_guard_event", &reference, state).await?;
    Ok(amount > 0)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn q() -> Check {
        Check {
            terms: Terms {
                quantity: SCALE,
                entry: 100 * SCALE,
                long_margin: 10 * SCALE,
                short_margin: 20 * SCALE,
            },
            long: true,
            mark: 9_030_000_000,
            leverage: Some(10),
            free: 100 * SCALE,
            held: 10 * SCALE,
            cap: 12 * SCALE,
            keep: 0,
            used: 0,
            age: 1,
            restricted: false,
        }
    }
    #[test]
    fn warn_limit_free_balance_and_no_spending_after_gap() {
        let mut c = q();
        assert_eq!(c.decide("alert"), ("alert", 0));
        assert_eq!(c.decide("auto"), ("added", 873000000));
        c.mark = 91 * SCALE;
        assert_eq!(c.decide("auto"), ("safe", 0));
        c.mark = 9_075_000_000;
        assert_eq!(c.decide("auto"), ("warning", 0));
        c.mark = 90 * SCALE;
        assert_eq!(c.decide("auto"), ("depleted", 0));
        let mut c = q();
        c.keep = c.free - 15150000;
        assert_eq!(c.decide("auto"), ("balance", 0));
        c.keep -= 1;
        assert_eq!(c.decide("auto"), ("added", 15150001));
        c.used = c.cap - 15150000;
        assert_eq!(c.decide("auto"), ("limit", 0));
        c.age = 90001;
        assert_eq!(c.decide("auto"), ("stale", 0));
    }
    #[test]
    fn exact_short_and_partial_position_boundaries() {
        let mut c = q();
        c.long = false;
        c.mark = 11_970_000_000;
        assert_eq!(c.decide("auto"), ("added", 1167000000));
        c.terms.quantity = SCALE / 2;
        c.terms.short_margin = 10 * SCALE;
        assert_eq!(c.decide("auto"), ("added", 583500000));
        c.free = SCALE;
        c.keep = SCALE / 2;
        assert_eq!(c.decide("auto"), ("added", SCALE / 2));
        c.restricted = true;
        assert_eq!(c.decide("auto"), ("restricted", 0));
    }
}
