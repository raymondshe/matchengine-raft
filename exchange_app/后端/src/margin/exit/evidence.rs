use super::*;
use rusqlite::{Connection as Db, Row as Record, params};
const TABLE: &str =
    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='margin_exits')";
const USED: &str = "SELECT EXISTS(SELECT 1 FROM audit WHERE action='margin_exit') OR EXISTS(SELECT 1 FROM movements WHERE reason IN('逐仓结算转出','逐仓结算转入'))";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    if !sqlx::query_scalar::<_, bool>(TABLE)
        .fetch_one(&mut *c)
        .await?
    {
        ensure(
            !sqlx::query_scalar::<_, bool>(USED)
                .fetch_one(&mut *c)
                .await?
                && !sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM margin_loan_events WHERE source='exit')",
                )
                .fetch_one(&mut *c)
                .await?,
            "逐仓结算记录缺失，请恢复原账本",
        )?;
    }
    sqlx::raw_sql(include_str!("../../../margin_exits.sql"))
        .execute(c)
        .await?;
    Ok(())
}
const BAD:&str="SELECT EXISTS(SELECT 1 FROM audit a LEFT JOIN margin_exits e ON e.id=a.target
 WHERE a.action='margin_exit' AND (e.uid IS NOT a.actor OR a.reason IS NOT json_extract(e.receipt,'$.mode')))
 OR EXISTS(SELECT 1 FROM margin_loan_events l WHERE l.source='exit'
 AND NOT EXISTS(SELECT 1 FROM margin_exits e WHERE e.quote_loan=l.reference OR e.base_loan=l.reference))
 OR EXISTS(SELECT 1 FROM movements m LEFT JOIN margin_exits e ON m.ref=e.id
 WHERE (m.reason IN('逐仓结算转出','逐仓结算转入') OR e.id IS NOT NULL) AND (e.id IS NULL OR
 (CAST(m.seq AS TEXT) IS NOT json_extract(e.receipt,'$.legs[0].debit') AND CAST(m.seq AS TEXT) IS NOT json_extract(e.receipt,'$.legs[0].credit')
 AND CAST(m.seq AS TEXT) IS NOT json_extract(e.receipt,'$.legs[1].debit') AND CAST(m.seq AS TEXT) IS NOT json_extract(e.receipt,'$.legs[1].credit'))))
 OR EXISTS(SELECT 1 FROM commands c WHERE json_valid(c.result) AND json_extract(c.result,'$.mode') IN('repay','close')
 AND json_type(c.result,'$.legs')='array' AND NOT EXISTS(SELECT 1 FROM margin_exits e WHERE e.uid=c.uid AND e.nonce=c.nonce))";

fn money(s: &str) -> Result<i64> {
    nonnegative_fixed(s)
}
fn seq(s: &str) -> Result<i64> {
    s.parse::<i64>()
        .ok()
        .filter(|v| *v >= 0)
        .ok_or_else(|| bad("流水编号无效"))
}
fn check(db: &Db, d: &Record) -> Result<bool> {
    let raw = d.get::<_, String>("receipt")?;
    let original = d.get::<_, String>("request")?;
    let r: Receipt = serde_json::from_str(&raw).map_err(|_| bad("回执格式异常"))?;
    let v: Value = serde_json::from_str(&original).map_err(|_| bad("确认格式异常"))?;
    let t: Review = serde_json::from_value(v["terms"].clone()).map_err(|_| bad("试算格式异常"))?;
    let m = t.request.market()?;
    if v["kind"] != KIND
        || r.id != t.id
        || r.id != d.get::<_, String>("id")?
        || r.owner != t.owner
        || r.owner != d.get::<_, String>("uid")?
        || r.symbol != m.symbol
        || r.symbol != d.get::<_, String>("symbol")?
        || r.mode != t.request.mode
        || r.sweep != t.request.sweep
        || r.settle != t.request.settle
        || r.created_ms != d.get::<_, i64>("created_ms")?
        || !(t.quoted_ms..t.expires_ms).contains(&r.created_ms)
        || t.quoted_ms.checked_add(LIFE) != Some(t.expires_ms)
        || raw != d.get::<_, Option<String>>("result")?.unwrap_or_default()
        || Some(digest(original.as_bytes())) != d.get::<_, Option<String>>("fingerprint")?
        || d.get::<_, i64>("actions")? != 1
        || reconcile(&r).is_err()
    {
        return Ok(false);
    }
    match (&r.trade, &t.trade, d.get::<_, Option<String>>("order_id")?) {
        (Some(e), Some(q), Some(order)) => {
            let buy = e.side == "buy";
            let price = fixed(&e.price)?;
            let amount = fixed(&e.quantity)?;
            let cash = fixed(&e.cash)?;
            let rate = e.rate;
            let (low, high) = t.request.band(fixed(&q.mark)?)?;
            let best = fixed(&q.best)?;
            if !(low..=high).contains(&best)
                || !(low..=high).contains(&price)
                || (if buy { best > price } else { best < price })
                || check_change(&t, m, q, fixed(&q.cash)?).is_err()
                || check_change(&t, m, q, cash).is_err()
                || e.order != order
                || e.side != q.side
                || !matches!(e.side.as_str(), "buy" | "sell")
                || price != fixed(&q.price)?
                || e.quantity != q.quantity
                || e.revision != q.revision
                || rate != q.rate
                || !(0..=commissions::DEN).contains(&rate)
                || e.fee_asset != if buy { m.symbol } else { "USDT" }
                || money(&e.fee)? != mul(if buy { amount } else { cash }, rate, commissions::DEN)?
                || (if buy {
                    cash > fixed(&q.cash)?
                } else {
                    cash < fixed(&q.cash)?
                })
            {
                return Ok(false);
            }
            let order_valid:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM orders o LEFT JOIN trade_order_fees f ON f.order_id=o.id
               LEFT JOIN trade_fee_schedules s ON s.seq=f.revision WHERE o.id=? AND o.uid=? AND o.wallet=? AND o.venue='spot' AND o.symbol=? AND o.side=?
               AND o.price=? AND o.quantity=? AND o.kind='market' AND o.state='filled' AND o.remaining=0 AND o.reserve=0
               AND o.borrow_reserve=0 AND o.margin_effect='NO_SIDE_EFFECT' AND COALESCE(f.revision,0)=? AND COALESCE(s.taker_ppm,0)=?)",
               params![order,r.owner,m.wallet,m.symbol,e.side,price,amount,seq(&e.revision)?,rate],|row|row.get(0))?;
            if !order_valid {
                return Ok(false);
            }
            let mut st=db.prepare("SELECT seq,price,quantity,buy,sell,taker_side FROM fills WHERE buy=?1 OR sell=?1 ORDER BY seq")?;
            let mut rows = st.query([&order])?;
            let (mut n, mut total, mut quote, mut first, mut last) = (0, 0i128, 0i128, 0, 0);
            while let Some(f) = rows.next()? {
                let p = f.get::<_, i64>(1)?;
                let qty = f.get::<_, i64>(2)?;
                if f.get::<_, String>(if buy { 3 } else { 4 })? != order
                    || f.get::<_, Option<String>>(5)?.as_ref() != Some(&e.side)
                    || !(low..=high).contains(&p)
                    || (if buy { p > price } else { p < price })
                {
                    return Ok(false);
                }
                n += 1;
                last = f.get::<_, i64>(0)?;
                if n == 1 {
                    first = last
                }
                total += i128::from(qty);
                quote += i128::from(notional(qty, p)?);
            }
            if n != e.fills
                || total != i128::from(amount)
                || quote != i128::from(cash)
                || first.to_string() != e.first
                || last.to_string() != e.last
            {
                return Ok(false);
            }
        }
        (None, None, None) => {}
        _ => return Ok(false),
    }
    for (i, x) in r.legs.iter().enumerate() {
        let l = &t.legs[i];
        let paid = money(&x.paid)?;
        if x.asset != m.coins()[i]
            || l.asset != x.asset
            || l.free != x.opening
            || l.principal != x.principal
            || paid > money(&l.ceiling)?
            || money(&x.interest)? < money(&l.interest)?
            || x.repayment
                != d.get::<_, Option<String>>(if i == 0 { "quote_loan" } else { "base_loan" })?
        {
            return Ok(false);
        }
        if let Some(ref key) = x.repayment {
            let ok:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM margin_loan_events WHERE reference=? AND uid=? AND symbol=? AND asset=?
             AND source='exit' AND action='repay' AND amount=? AND principal_part=? AND interest_part=? AND principal_after=0 AND interest_after=0 AND order_id IS NULL)",
             params![key,r.owner,r.symbol,x.asset,paid,money(&x.principal)?,money(&x.interest)?],|row|row.get(0))?;
            if !ok {
                return Ok(false);
            }
        } else if paid != 0 {
            return Ok(false);
        }
        if seq(&l.tip)? > seq(&x.tip)? {
            return Ok(false);
        }
        for (tip, amount) in [(&l.tip, &l.free), (&x.tip, &x.remaining)] {
            if tip == "0" {
                if amount != "0" {
                    return Ok(false);
                }
                continue;
            }
            let ok:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM movements WHERE seq=? AND uid=? AND wallet=? AND asset=? AND free_after=? AND held_after=0)",
                 params![seq(tip)?,r.owner,m.wallet,x.asset,money(amount)?],|row|row.get(0))?;
            if !ok {
                return Ok(false);
            }
        }
        let moved = money(&x.transferred)?;
        if r.sweep && x.remaining != "0" {
            return Ok(false);
        }
        match (&x.debit, &x.credit) {
            (Some(a), Some(b)) if moved > 0 && r.sweep && a == &x.tip => {
                let ok:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM movements a JOIN movements b ON b.ref=a.ref AND b.uid=a.uid AND b.asset=a.asset
                  WHERE a.seq=? AND b.seq=? AND a.seq<b.seq AND a.uid=? AND a.wallet=? AND a.asset=? AND a.ref=? AND a.reason=? AND b.reason=?
                  AND a.free_delta=-b.free_delta AND b.free_delta=? AND a.held_delta=0 AND b.held_delta=0 AND b.wallet='spot')",
                  params![seq(a)?,seq(b)?,r.owner,m.wallet,x.asset,r.id,OUT,IN,moved],|row|row.get(0))?;
                if !ok {
                    return Ok(false);
                }
            }
            (None, None) if moved == 0 => {}
            _ => return Ok(false),
        }
    }
    Ok(true)
}

pub fn ledger(db: &Db) -> Result<(i64, bool)> {
    if !db.query_row(TABLE, [], |row| row.get::<_, bool>(0))? {
        return Ok((0, !db.query_row(USED, [], |row| row.get::<_, bool>(0))?));
    }
    let count = db.query_row("SELECT COUNT(*) FROM margin_exits", [], |row| {
        row.get::<_, i64>(0)
    })?;
    if db.query_row(BAD, [], |row| row.get::<_, bool>(0))? {
        return Ok((count, false));
    }
    let mut st=db.prepare("SELECT e.*,c.fingerprint,c.result,(SELECT count(*) FROM audit WHERE target=e.id AND actor=e.uid AND action='margin_exit') actions
       FROM margin_exits e LEFT JOIN commands c ON c.uid=e.uid AND c.nonce=e.nonce ORDER BY e.seq")?;
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        if !matches!(check(db, r), Ok(true)) {
            return Ok((count, false));
        }
    }
    Ok((count, true))
}
