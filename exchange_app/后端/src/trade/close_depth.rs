// A read-only walk of the same price/FIFO book used by a reduce order. Simulate
// each margin split separately so that fixed-point rounding matches settlement.
use super::{OppositeBook, commissions, prevention::Mode};
use crate::{core::*, order_policy::Policy, position_risk::Terms};
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use std::collections::HashMap;
const MAX_MAKERS: i64 = 4096;
const DISPLAY_LEVELS: usize = 20;

#[derive(Default)]
struct Reservations {
    ids: HashMap<String, usize>,
    sizes: Vec<i64>,
    total: i128,
}
impl Reservations {
    async fn read(
        c: &mut SqliteConnection,
        cid: &str,
        peer: &str,
        at: i64,
    ) -> Result<Option<Self>> {
        let rows=sqlx::query("SELECT id,remaining FROM deadline_orders WHERE contract_id=? AND uid=? AND intent='close' AND state='open' AND (good_till_ms IS NULL OR good_till_ms>?) ORDER BY COALESCE(queue_anchor,seq),amend_seq LIMIT ?")
        .bind(cid).bind(peer).bind(at).bind(MAX_MAKERS+1).fetch_all(c).await?;
        if rows.len() > MAX_MAKERS as usize {
            return Ok(None);
        }
        let mut queue = Self::default();
        for r in rows {
            let q = r.get::<i64, _>("remaining");
            queue.ids.insert(r.get("id"), queue.sizes.len());
            queue.total += i128::from(q);
            queue.sizes.push(q)
        }
        Ok(Some(queue))
    }
    fn remaining(&self, id: &str) -> i64 {
        self.ids
            .get(id)
            .and_then(|i| self.sizes.get(*i))
            .copied()
            .unwrap_or(0)
    }
    fn fill(&mut self, id: &str, quantity: i64) {
        if let Some(n) = self.ids.get(id) {
            self.sizes[*n] -= quantity;
            self.total -= i128::from(quantity)
        }
    }
    fn trim(&mut self, size: i64) {
        while self.total > i128::from(size) {
            let Some(tail) = self.sizes.pop() else { break };
            self.total -= i128::from(tail)
        }
    }
}
#[derive(Default)]
struct Projection {
    quantity: i64,
    weighted: i128,
    quote: i128,
    margin: i128,
    pnl: i128,
    levels: Vec<(i64, i64)>,
    last: Option<i64>,
    level_count: usize,
}
impl Projection {
    fn add(&mut self, price: i64, size: i64, margin: i64, pnl: i64) {
        let weighted = i128::from(price) * i128::from(size);
        self.quantity += size;
        self.weighted += weighted;
        self.quote += weighted / i128::from(SCALE);
        self.margin += i128::from(margin);
        self.pnl += i128::from(pnl);
        if self.last != Some(price) {
            self.last = Some(price);
            self.level_count += 1;
            if self.levels.len() < DISPLAY_LEVELS {
                self.levels.push((price, 0))
            }
        }
        if self.level_count <= DISPLAY_LEVELS {
            self.levels.last_mut().unwrap().1 += size
        }
    }
    fn report(
        &self,
        request: i64,
        outcome: &str,
        revision: i64,
        at: i64,
        rates: commissions::Rates,
    ) -> Value {
        let size = i128::from(self.quantity);
        let fee = self.quote * i128::from(rates.taker) / i128::from(commissions::DEN);
        json!({"outcome":outcome,"atMs":at,"bookRevision":revision.to_string(),"quantity":fmt(self.quantity),"unfilled":fmt(request-self.quantity),
            "averagePrice":(size>0).then(||fmt_wide((self.weighted+size/2)/size)),"quoteAmount":fmt_wide(self.quote),"margin":fmt_wide(self.margin),
            "realizedPnl":fmt_wide(self.pnl),"feeDue":fmt_wide(fee),"netAtQuotedFee":fmt_wide(self.margin+self.pnl-fee),"feeSchedule":rates.json(),
            "levelCount":self.level_count,"levels":self.levels.iter().map(|(p,q)|json!({"price":fmt(*p),"quantity":fmt(*q)})).collect::<Vec<_>>(),"scanLimit":MAX_MAKERS})
    }
}
pub struct Request<'a> {
    pub price: i64,
    pub qty: i64,
    pub mark: i64,
    pub at: i64,
    pub kind: &'a str,
    pub policy: Policy,
    pub mode: Mode,
}
pub async fn preview(
    c: &mut SqliteConnection,
    u: &User,
    r: &SqliteRow,
    q: Request<'_>,
) -> Result<Value> {
    let cid = r.get::<&str, _>("id");
    let symbol = r.get::<&str, _>("symbol");
    let long = r.get::<&str, _>("buyer") == u.id;
    let peer = r.get::<&str, _>(if long { "seller" } else { "buyer" });
    let book = OppositeBook::new(if long { "sell" } else { "buy" }, q.price, Some(q.mark));
    let rates = commissions::current(c, "perp", symbol).await?;
    let rev =
        sqlx::query_scalar("SELECT revision FROM depth_books WHERE venue='perp' AND symbol=?")
            .bind(symbol)
            .fetch_optional(&mut *c)
            .await?
            .unwrap_or(0);
    let mut projection = Projection::default();
    let Some(mut reservations) = Reservations::read(c, cid, peer, q.at).await? else {
        return Ok(projection.report(q.qty, "scan_limit", rev, q.at, rates));
    };
    let sort = if long { "DESC" } else { "ASC" };
    let sql=format!("SELECT o.id,o.uid,o.price,o.remaining,o.contract_id,o.intent,k.quantity,k.entry,k.long_margin,k.short_margin,k.state lot_state FROM orders o
       JOIN users u ON u.id=o.uid LEFT JOIN order_deadlines d ON d.order_id=o.id LEFT JOIN contracts k ON o.intent='close' AND k.id=o.contract_id
       WHERE o.venue='perp' AND o.symbol=? AND o.side=? AND o.state='open' AND o.price BETWEEN ? AND ? AND u.banned=0 AND u.frozen=0
         AND (d.good_till_ms IS NULL OR d.good_till_ms>?) ORDER BY o.price {sort},COALESCE(o.queue_anchor,o.seq),o.amend_seq LIMIT ?");
    let mut rows = sqlx::query(&sql)
        .bind(symbol)
        .bind(book.side)
        .bind(book.low)
        .bind(book.high)
        .bind(q.at)
        .bind(MAX_MAKERS + 1)
        .fetch(c);
    let mut lot = Terms::read(r);
    let mut remote = HashMap::<String, Terms>::new();
    let mut outcome = None;
    let mut scanned = 0;
    let mut expired_own_maker = false;
    while let Some(m) = rows.try_next().await? {
        scanned += 1;
        if scanned > MAX_MAKERS {
            outcome = Some("scan_limit");
            break;
        }
        let id = m.get::<&str, _>("id");
        let origin = m.get::<&str, _>("contract_id");
        let reduce = m.get::<&str, _>("intent") == "close";
        let mut available = m.get::<i64, _>("remaining");
        let mut opposite = None;
        if reduce {
            if m.get::<Option<&str>, _>("lot_state") != Some("open") {
                continue;
            }
            let terms = if origin == cid {
                available = available.min(reservations.remaining(id));
                lot
            } else {
                remote
                    .get(origin)
                    .copied()
                    .unwrap_or_else(|| Terms::read(&m))
            };
            if terms.quantity <= 0 || terms.triggered(q.mark) {
                continue;
            }
            available = available.min(terms.quantity);
            opposite = Some(terms);
        }
        if available <= 0 {
            continue;
        }
        if q.policy == Policy::Maker {
            outcome = Some("maker_rejected");
            break;
        }
        if m.get::<&str, _>("uid") == u.id {
            if q.policy == Policy::Full {
                continue;
            }
            if matches!(q.mode, Mode::Maker) {
                expired_own_maker = true;
                continue;
            }
            outcome = Some("self_prevented");
            break;
        }
        if lot.triggered(q.mark) {
            projection = Projection::default();
            outcome = Some("risk_rejected");
            break;
        }
        let price = m.get::<i64, _>("price");
        let size = available.min(q.qty - projection.quantity);
        let (lm, sm, pnl) = lot.close_amounts(size, price)?;
        lot.quantity -= size;
        lot.long_margin -= lm;
        lot.short_margin -= sm;
        if reduce && origin == cid {
            reservations.fill(id, size)
        } else {
            reservations.trim(lot.quantity);
            if let Some(mut peer_lot) = opposite {
                let (a, b, _) = peer_lot.close_amounts(size, price)?;
                peer_lot.quantity -= size;
                peer_lot.long_margin -= a;
                peer_lot.short_margin -= b;
                remote.insert(origin.to_owned(), peer_lot);
            }
        }
        projection.add(
            price,
            size,
            if long { lm } else { sm },
            if long { pnl } else { -pnl },
        );
        if projection.quantity == q.qty {
            outcome = Some("filled");
            break;
        }
    }
    if q.policy == Policy::Full && projection.quantity < q.qty {
        projection = Projection::default();
        if outcome.is_none() {
            outcome = Some("fok_expired")
        }
    }
    let outcome = outcome.unwrap_or(
        if q.kind == "market" && projection.quantity == 0 && !expired_own_maker {
            "no_liquidity"
        } else if q.kind == "market" || q.policy == Policy::Immediate {
            "cancel_remainder"
        } else {
            "rest_remainder"
        },
    );
    Ok(projection.report(q.qty, outcome, rev, q.at, rates))
}
