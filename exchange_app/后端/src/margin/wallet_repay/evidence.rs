//! Reconstruct all draws from the signed instructions and the balances immediately
//! before the batch. Each transfer must precede the loan and lending-pool entries.
use super::*;
use rusqlite::{Connection as Db, Row as Record, params};
const TABLES: &str = "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN('margin_repay_batches','margin_repay_lines')";
const USED: &str = "SELECT EXISTS(SELECT 1 FROM audit WHERE action='wallet_repay')
 OR EXISTS(SELECT 1 FROM movements WHERE reason IN ('多账户还款划出','多账户还款划入'))";
const LINES: &str = "SELECT EXISTS(SELECT 1 FROM margin_loan_events WHERE source='wallet_repay')";
const BAD:&str="SELECT EXISTS(SELECT 1 FROM margin_loan_events e LEFT JOIN margin_repay_lines l ON e.reference=l.repayment WHERE e.source='wallet_repay' AND l.batch IS NULL)
 OR EXISTS(SELECT 1 FROM margin_repay_lines l LEFT JOIN margin_repay_batches b ON b.id=l.batch WHERE b.id IS NULL)
 OR EXISTS(SELECT 1 FROM audit a LEFT JOIN margin_repay_batches b ON a.target=b.id WHERE a.action='wallet_repay' AND (b.uid IS NOT a.actor OR a.reason IS NOT CAST(b.size AS TEXT)))
 OR EXISTS(SELECT 1 FROM movements m LEFT JOIN margin_repay_batches b ON b.id=m.ref
 WHERE m.reason IN ('多账户还款划出','多账户还款划入') AND m.uid IS NOT b.uid)
 OR EXISTS(SELECT 1 FROM commands c WHERE json_valid(c.result) AND json_type(c.result,'$.items[0].repayment')='text'
 AND json_type(c.result,'$.sources')='array' AND NOT EXISTS(SELECT 1 FROM margin_repay_batches b WHERE b.uid=c.uid AND b.nonce=c.nonce))";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(TABLES).fetch_one(&mut *c).await?;
    if n != 2 {
        ensure(
            n == 0
                && !sqlx::query_scalar::<_, bool>(USED)
                    .fetch_one(&mut *c)
                    .await?
                && !sqlx::query_scalar::<_, bool>(LINES)
                    .fetch_one(&mut *c)
                    .await?,
            "多账户还款明细缺失，请恢复原账本",
        )?;
    }
    sqlx::raw_sql(include_str!("../../../margin_repay.sql"))
        .execute(c)
        .await?;
    Ok(())
}
fn posting(
    db: &Db,
    at: i64,
    reference: &str,
    uid: &str,
    wallet: &str,
    asset: &str,
    n: i64,
    reason: &str,
) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM movements WHERE seq=? AND ref=? AND uid=? AND wallet=? AND asset=? AND free_delta=? AND held_delta=0 AND reason=?)",
  params![at,reference,uid,wallet,asset,n,reason],|r|r.get(0))?)
}
fn seq(s: &str) -> Result<i64> {
    s.parse()
        .ok()
        .filter(|i: &i64| *i > 0 && i.to_string() == s)
        .ok_or_else(|| bad("流水号异常"))
}
fn check(db: &Db, r: &Record) -> Result<bool> {
    let uid: String = r.get("uid")?;
    let key: String = r.get("id")?;
    let at: i64 = r.get("at_ms")?;
    let raw: String = r.get("intent")?;
    let intent: Value = serde_json::from_str(&raw).map_err(|_| bad("确认记录异常"))?;
    let t: Terms =
        serde_json::from_value(intent["terms"].clone()).map_err(|_| bad("试算记录异常"))?;
    let basis: Basis =
        serde_json::from_str(&r.get::<_, String>("basis")?).map_err(|_| bad("计息记录异常"))?;
    let receipt: String = r.get("receipt")?;
    let out: Receipt = serde_json::from_str(&receipt).map_err(|_| bad("还款记录异常"))?;
    let size = r.get::<_, i64>("size")?;
    if t.owner != uid
        || t.id != key
        || !t.covered
        || !(t.quoted_ms..t.expires_ms).contains(&at)
        || intent != json!({"kind":KIND,"terms":t,"stamp":intent["stamp"]})
        || intent["stamp"].as_str().is_none_or(|s| s.len() != 64)
        || Terms::plan(
            key.clone(),
            uid.clone(),
            t.quoted_ms,
            t.spec.clone(),
            &basis,
        )? != t
        || out.id != key
        || out.owner != uid
        || out.at_ms != at
        || out.quoted_ms != t.quoted_ms
        || out.sources != t.spec.sources
        || out.items.len() != t.rows.len()
        || size != out.items.len() as i64
        || out.cleared != out.items.iter().filter(|p| p.clear()).count()
        || seq(&out.seq)? != r.get::<_, i64>("seq")?
        || r.get::<_, i64>("actions")? != 1
        || r.get::<_, i64>("line_count")? != size
        || r.get::<_, String>("fingerprint")? != digest(raw.as_bytes())
        || r.get::<_, String>("result")? != receipt
        || out.json().to_string().as_str() != receipt
    {
        return Ok(false);
    }
    let first = out.items.first().ok_or_else(|| bad("还款记录为空"))?;
    let mut next = seq(first
        .parts
        .iter()
        .find_map(|p| p.debit.as_deref())
        .unwrap_or(&first.movement))?;
    for (pair, free) in &basis.free {
        let (w, asset) = pair.split_once('/').ok_or_else(|| bad("钱包异常"))?;
        let before:i64=db.query_row("SELECT COALESCE((SELECT free_after FROM movements WHERE uid=? AND wallet=? AND asset=? AND seq<? ORDER BY seq DESC LIMIT 1),0)",
       params![uid,w,asset,next],|r|r.get(0))?;
        if *free != before {
            return Ok(false);
        }
    }
    let mut moved = 0;
    for (i, paid) in out.items.iter().enumerate() {
        let s = &t.spec.items[i];
        let market = Market::get(&s.symbol)?;
        let d = &basis.debts[i];
        let raw = &d.loan;
        let loan = raw.clone().accrue(at / 1000)?;
        let mut p = Payment::calculate(&t.rows[i], s, &loan)?;
        for part in &mut p.parts {
            let n = decimal_atoms(&part.amount)?;
            if part.wallet == market.wallet || n == 0 {
                continue;
            }
            let credit = next.checked_add(1).ok_or_else(|| bad("流水超限"))?;
            if !posting(db, next, &key, &uid, &part.wallet, &s.asset, -n, OUT)?
                || !posting(db, credit, &key, &uid, market.wallet, &s.asset, n, IN)?
            {
                return Ok(false);
            }
            part.debit = Some(next.to_string());
            part.credit = Some(credit.to_string());
            next = credit.checked_add(1).ok_or_else(|| bad("流水超限"))?;
            moved += 2;
        }
        let returned = next.checked_add(1).ok_or_else(|| bad("流水超限"))?;
        let n = decimal_atoms(&p.paid)?;
        if !posting(
            db,
            next,
            &paid.repayment,
            &uid,
            market.wallet,
            &s.asset,
            -n,
            "逐仓还款",
        )? || !posting(
            db,
            returned,
            &paid.repayment,
            POOL,
            "lending",
            &s.asset,
            n,
            "收回本息",
        )? {
            return Ok(false);
        }
        let valid:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM margin_repay_lines l JOIN margin_loan_events e ON e.reference=l.repayment
      JOIN margin_loan_events prev ON prev.seq=(SELECT max(j.seq) FROM margin_loan_events j WHERE j.uid=e.uid AND j.symbol=e.symbol AND j.asset=e.asset AND j.seq<e.seq)
      WHERE l.batch=? AND l.ordinal=? AND l.symbol=? AND l.asset=? AND l.repayment=? AND e.uid=? AND e.symbol=l.symbol AND e.asset=l.asset
      AND e.source='wallet_repay' AND e.action='repay' AND e.order_id IS NULL AND e.created=? AND e.amount=? AND e.principal_part=? AND e.interest_part=?
      AND e.principal_after=? AND e.interest_after=? AND e.open_principal=0 AND prev.seq=? AND prev.principal_after=? AND prev.interest_after=?)",
      params![key,i as i64,s.symbol,s.asset,paid.repayment,uid,at/1000,n,decimal_atoms(&p.principal)?,decimal_atoms(&p.interest)?,
      decimal_atoms(&p.principal_after)?,decimal_atoms(&p.interest_after)?,d.seq,raw.principal,raw.interest],|r|r.get(0))?;
        p.repayment = paid.repayment.clone();
        p.movement = next.to_string();
        if !valid || &p != paid {
            return Ok(false);
        }
        next = returned.checked_add(1).ok_or_else(|| bad("流水超限"))?;
    }
    Ok(moved == r.get::<_, i64>("transfers")?)
}
pub fn ledger(db: &Db) -> Result<(i64, i64, bool)> {
    let tables: i64 = db.query_row(TABLES, [], |r| r.get(0))?;
    if tables != 2 {
        let has_events:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='margin_loan_events')",[],|r|r.get(0))?;
        return Ok((
            0,
            0,
            tables == 0
                && !db.query_row(USED, [], |r| r.get::<_, bool>(0))?
                && (!has_events || !db.query_row(LINES, [], |r| r.get::<_, bool>(0))?),
        ));
    }
    let count: i64 = db.query_row("SELECT COUNT(*) FROM margin_repay_batches", [], |r| {
        r.get(0)
    })?;
    let lines: i64 = db.query_row("SELECT COUNT(*) FROM margin_repay_lines", [], |r| r.get(0))?;
    if db.query_row(BAD, [], |r| r.get::<_, bool>(0))? {
        return Ok((count, lines, false));
    }
    let mut q=db.prepare("SELECT b.*,c.fingerprint,c.result,
    (SELECT count(*) FROM margin_repay_lines WHERE batch=b.id) line_count,
    (SELECT count(*) FROM audit WHERE action='wallet_repay' AND target=b.id AND actor=b.uid) actions,
    (SELECT count(*) FROM movements WHERE reason IN ('多账户还款划出','多账户还款划入') AND ref=b.id) transfers
    FROM margin_repay_batches b LEFT JOIN commands c ON c.uid=b.uid AND c.nonce=b.nonce ORDER BY b.seq")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        if !matches!(check(db, r), Ok(true)) {
            return Ok((count, lines, false));
        }
    }
    Ok((count, lines, true))
}
