//! The time integral is evaluated over the immutable prefix sealed in the quote.
//! Do not multiply a 30-day atomic balance by a budget in i128.
use super::*;
use futures_util::TryStreamExt;
use num_bigint::BigUint;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
pub(super) const SOURCE:&str="SELECT s.seq,s.uid,s.id,s.before_amount,s.delta,s.at_ms,
  (m.uid IS s.uid AND m.ref IS s.id AND m.asset='XLAN' AND m.wallet='funding' AND m.free_delta=s.delta
   AND m.free_after+m.held_after=s.before_amount+s.delta AND m.held_delta=0
   AND m.reason=CASE WHEN s.delta>0 THEN '星澜币手续费奖励' ELSE '星澜币抵扣销毁' END
   AND f.created*1000+f.subsecond_ms=s.at_ms AND u.role='customer' AND s.uid<>'@reserve') AS valid
  FROM xlan_settlements s LEFT JOIN movements m ON m.seq=s.token_move
  LEFT JOIN fills f ON f.seq=s.fill_seq LEFT JOIN users u ON u.id=s.uid
  WHERE s.delta<>0 AND s.seq<=?1";
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Share {
    pub uid: String,
    pub weight: i128,
    pub opening: i64,
    pub closing: i64,
    pub changes: i64,
    pub amount: i64,
    pub prefix: i64,
    last: i64,
}
pub(super) struct Point {
    pub seq: i64,
    pub uid: String,
    pub id: String,
    pub before: i64,
    pub delta: i64,
    pub at: i64,
    pub valid: bool,
}
impl Point {
    pub fn row(r: &SqliteRow) -> Self {
        Self {
            seq: r.get(0),
            uid: r.get(1),
            id: r.get(2),
            before: r.get(3),
            delta: r.get(4),
            at: r.get(5),
            valid: r.get::<Option<bool>, _>(6) == Some(true),
        }
    }
}
impl Share {
    pub fn new(uid: String, w: &Window) -> Self {
        Self {
            uid,
            last: w.start,
            ..Default::default()
        }
    }
    // A clock correction cannot create an interval twice or move an earlier
    // balance to a time before the preceding journal entry.
    pub fn push(&mut self, p: &Point, w: &Window) -> Result<Span> {
        ensure(
            p.valid && p.uid == self.uid && p.at > 0 && self.closing == p.before && p.delta != 0,
            "持币流水与成交不符",
        )?;
        let span = self.extend(p.at.clamp(w.start, w.end).max(self.last), w)?;
        self.closing = p
            .before
            .checked_add(p.delta)
            .ok_or_else(|| bad("持币金额过大"))?;
        ensure((0..=SUPPLY).contains(&self.closing), "持币余额不符")?;
        if self.last == w.start {
            self.opening = self.closing
        } else {
            self.changes += 1
        }
        Ok(span)
    }
    pub fn extend(&mut self, to: i64, w: &Window) -> Result<Span> {
        ensure(self.last <= to && to <= w.end, "持币时间不符")?;
        let held = self.closing.min(w.cap);
        let weight = i128::from(held) * i128::from(to - self.last);
        let span = Span {
            start: self.last,
            end: to,
            balance: self.closing,
            held,
            weight,
        };
        self.last = to;
        self.weight += weight;
        Ok(span)
    }
}
pub(super) struct Span {
    pub start: i64,
    pub end: i64,
    pub balance: i64,
    pub held: i64,
    pub weight: i128,
}
#[derive(Clone, Copy)]
pub(super) struct Window {
    pub start: i64,
    pub end: i64,
    pub cap: i64,
    pub budget: i64,
    pub through: i64,
}
impl Window {
    pub fn check(&self) -> Result<()> {
        ensure(
            self.start > 0
                && self.end > self.start
                && matches!(
                    self.end - self.start,
                    3600000 | 86400000 | 604800000 | 2592000000
                )
                && self.through > 0
                && (1..=SUPPLY).contains(&self.cap)
                && (1..=MAX_FIXED).contains(&self.budget),
            "请核对持币期间、计入上限和预算",
        )
    }
}
pub(super) struct Book {
    w: Window,
    accounts: BTreeMap<String, Share>,
    hash: Sha256,
    last: i64,
    supply: i64,
}
pub(super) struct Plan {
    pub rows: Vec<Share>,
    pub total: i128,
    pub pay: i64,
    pub recipients: i64,
    pub largest: i64,
    pub hash: String,
}
impl Book {
    pub fn new(w: Window) -> Result<Self> {
        w.check()?;
        Ok(Self {
            w,
            accounts: BTreeMap::new(),
            hash: Sha256::new(),
            last: 0,
            supply: 0,
        })
    }
    pub fn add(&mut self, p: Point) -> Result<()> {
        ensure(
            self.last < p.seq && p.seq <= self.w.through,
            "持币变动顺序不符",
        )?;
        self.last = p.seq;
        self.supply = self
            .supply
            .checked_add(p.delta)
            .ok_or_else(|| bad("发行数量过大"))?;
        ensure((0..=SUPPLY).contains(&self.supply), "星澜币发行总量不符")?;
        self.hash
            .update(json!([p.seq, p.uid, p.id, p.at, p.before, p.delta]).to_string());
        self.accounts
            .entry(p.uid.clone())
            .or_insert_with(|| Share::new(p.uid.clone(), &self.w))
            .push(&p, &self.w)?;
        Ok(())
    }
    pub fn finish(mut self) -> Result<Plan> {
        let mut rows = Vec::new();
        let mut total = 0;
        ensure(self.last == self.w.through, "持币快照末笔不符")?;
        for (_, mut x) in self.accounts {
            x.extend(self.w.end, &self.w)?;
            if x.weight > 0 {
                total += x.weight;
                rows.push(x)
            }
        }
        ensure(
            total > 0 && total <= i128::from(SUPPLY) * i128::from(self.w.end - self.w.start),
            "选定时段内没有有效持仓",
        )?;
        let mut pay = 0;
        let mut recipients = 0;
        let mut largest = 0;
        for x in &mut rows {
            x.amount = portion(self.w.budget, x.weight, total)?;
            x.prefix = pay;
            pay += x.amount;
            largest = largest.max(x.amount);
            if x.amount > 0 {
                recipients += 1
            }
            self.hash.update(
                json!([
                    x.uid,
                    x.weight.to_string(),
                    x.opening,
                    x.closing,
                    x.changes,
                    x.amount
                ])
                .to_string(),
            );
        }
        ensure(
            pay > 0 && pay <= self.w.budget,
            "单户分配均不足最小记账单位，请提高预算",
        )?;
        Ok(Plan {
            rows,
            total,
            pay,
            recipients,
            largest,
            hash: hex::encode(self.hash.finalize()),
        })
    }
}
fn portion(budget: i64, weight: i128, total: i128) -> Result<i64> {
    ensure(
        weight >= 0 && weight <= total && total > 0 && budget > 0,
        "持币权重异常",
    )?;
    let part =
        BigUint::from(budget as u64) * BigUint::from(weight as u128) / BigUint::from(total as u128);
    i64::try_from(part).map_err(|_| bad("奖励金额过大"))
}
pub(super) async fn read(c: &mut SqliteConnection, w: Window) -> Result<Plan> {
    let mut book = Book::new(w)?;
    let sql = format!("{SOURCE} ORDER BY s.seq");
    let mut rows = sqlx::query(&sql).bind(w.through).fetch(c);
    while let Some(row) = rows.try_next().await? {
        book.add(Point::row(&row))?
    }
    book.finish()
}
#[cfg(test)]
mod tests {
    use super::*;
    const START: i64 = 1700000000000;
    fn w() -> Window {
        Window {
            start: START,
            end: START + 3600000,
            budget: 11,
            cap: 4,
            through: 4,
        }
    }
    fn entry(seq: i64, uid: &str, at: i64, before: i64, delta: i64) -> Point {
        Point {
            seq,
            uid: uid.into(),
            id: seq.to_string(),
            at: START + at,
            before,
            delta,
            valid: true,
        }
    }
    #[test]
    fn interval_boundaries_burn_and_cap() {
        let mut b = Book::new(w()).unwrap();
        b.add(entry(1, "A", -100, 0, 8)).unwrap();
        b.add(entry(2, "B", 0, 0, 2)).unwrap();
        b.add(entry(3, "A", 1800000, 8, -8)).unwrap();
        b.add(entry(4, "C", 3600000, 0, 3)).unwrap();
        let p = b.finish().unwrap();
        assert_eq!(
            (p.rows.len(), p.total, p.pay, p.largest),
            (2, 14400000, 10, 5)
        );
        assert_eq!(
            (p.rows[0].opening, p.rows[0].closing, p.rows[0].changes),
            (8, 0, 1)
        );
        assert_eq!(p.rows[1].prefix, 5);
    }
    #[test]
    fn full_supply_and_large_budget_never_use_floats() {
        let total = i128::from(SUPPLY) * 2592000000;
        assert_eq!(portion(MAX_FIXED, total, total).unwrap(), MAX_FIXED);
        assert_eq!(portion(MAX_FIXED, total - 1, total).unwrap(), MAX_FIXED - 1);
        assert_eq!(portion(1, 1, total).unwrap(), 0);
    }
    #[test]
    fn clock_regression_and_invalid_evidence() {
        let mut b = Book::new(w()).unwrap();
        b.add(entry(1, "A", 2000, 0, 3)).unwrap();
        b.add(entry(2, "A", 1000, 3, -3)).unwrap();
        b.add(entry(3, "B", 3000, 0, 1)).unwrap();
        b.add(entry(4, "A", 3000, 0, 1)).unwrap();
        assert_eq!(b.finish().unwrap().total, 7194000);
        let mut b = Book::new(w()).unwrap();
        assert!(b.add(entry(1, "A", 0, 1, 2)).is_err());
    }
}
