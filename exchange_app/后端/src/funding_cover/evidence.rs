//! Rebuild decisions from signed instructions, opening wallet balances and
//! independently audited per-contract bills. Previous ledgers have neither table.
use super::*;
use rusqlite::{Connection as Db, Row as Record, params};
const TABLES: &str = "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN('funding_covers','funding_cover_results')";
const USED:&str="SELECT EXISTS(SELECT 1 FROM audit WHERE action IN ('funding_cover','stop_funding_cover'))
 OR EXISTS(SELECT 1 FROM movements WHERE reason IN ('资金费补足划出','资金费补足划入'))
 OR EXISTS(SELECT 1 FROM commands WHERE json_valid(result) AND json_extract(result,'$.operation') IN('funding_cover','stop_funding_cover'))";
const BAD:&str="SELECT EXISTS(SELECT 1 FROM funding_cover_results r LEFT JOIN funding_covers g ON g.id=r.cover WHERE g.id IS NULL)
 OR EXISTS(SELECT 1 FROM movements m LEFT JOIN funding_covers g ON g.id=m.ref WHERE m.reason IN('资金费补足划出','资金费补足划入') AND m.uid IS NOT g.uid)
 OR EXISTS(SELECT 1 FROM audit a LEFT JOIN funding_covers g ON g.id=a.target WHERE a.action IN('funding_cover','stop_funding_cover') AND (g.uid IS NOT a.actor OR g.symbol IS NOT a.reason))
 OR EXISTS(SELECT 1 FROM commands c LEFT JOIN funding_covers g ON g.id=json_extract(c.result,'$.cover')
 LEFT JOIN funding_cover_results r ON r.cover=g.id WHERE json_extract(c.result,'$.operation') IN('funding_cover','stop_funding_cover')
 AND (g.uid IS NOT c.uid OR c.nonce IS NOT CASE json_extract(c.result,'$.operation') WHEN 'funding_cover' THEN g.nonce ELSE r.stop_nonce END))";

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(TABLES).fetch_one(&mut *c).await?;
    if n != 2 {
        ensure(
            n == 0
                && !sqlx::query_scalar::<_, bool>(USED)
                    .fetch_one(&mut *c)
                    .await?,
            "资金费补足记录缺失，请恢复完整账本",
        )?;
    }
    sqlx::raw_sql(include_str!("../../funding_cover.sql"))
        .execute(c)
        .await?;
    Ok(())
}

fn free(db: &Db, owner: &str, wallet: &str, seq: i64) -> Result<i64> {
    Ok(db.query_row("SELECT COALESCE((SELECT free_after FROM movements WHERE uid=? AND wallet=? AND asset='USDT'
      AND seq<=? ORDER BY seq DESC LIMIT 1),0)",params![owner,wallet,seq],|r|r.get(0))?)
}

fn command_ok(db: &Db, owner: &str, nonce: &str, raw: &str, expected: &Value) -> Result<bool> {
    let (fingerprint, body): (String, String) = db.query_row(
        "SELECT fingerprint,result FROM commands WHERE uid=? AND nonce=?",
        params![owner, nonce],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(fingerprint == digest(raw.as_bytes())
        && serde_json::from_str::<Value>(&body).ok().as_ref() == Some(expected))
}
fn check(db: &Db, r: &Record) -> Result<bool> {
    let id: String = r.get("id")?;
    let owner: String = r.get("uid")?;
    let symbol: String = r.get("symbol")?;
    let wallet: String = r.get("source")?;
    let end: i64 = r.get("ends_ms")?;
    let at: i64 = r.get("armed_ms")?;
    let raw: String = r.get("intent")?;
    let body: Value = serde_json::from_str(&raw).map_err(|_| bad("补足指令无效"))?;
    let t: Terms =
        serde_json::from_value(body["terms"].clone()).map_err(|_| bad("授权数据缺失"))?;
    let (cap, keep) = t.spec.check()?;
    if body["kind"] != ARM
        || body["stamp"].as_str().is_none_or(|k| k.len() != 64)
        || t.id != id
        || t.owner != owner
        || t.spec.ends_ms != end
        || t.spec.symbol != symbol
        || t.spec.source != wallet
        || t.generation != r.get::<_, i64>("generation")?
        || cap != r.get::<_, i64>("cap")?
        || keep != r.get::<_, i64>("keep_free")?
        || t.spec.previous != r.get::<_, String>("previous")?
        || !t.valid_at(at)
        || r.get::<_, i64>("arms")? != 1
        || !command_ok(
            db,
            &owner,
            &r.get::<_, String>("nonce")?,
            &raw,
            &acknowledgement(&owner, &id, &symbol, end, ARM, at),
        )?
    {
        return Ok(false);
    }
    let state: Option<String> = r.get("state")?;
    let stop = state.as_deref() == Some("stopped");
    let moves: i64 = r.get("moves")?;
    if r.get::<_, i64>("stops")? != i64::from(stop) {
        return Ok(false);
    }
    let Some(state) = state else {
        return Ok(moves==0 && db.query_row("SELECT EXISTS(SELECT 1 FROM perp_funding_windows WHERE ends_ms=? AND symbol=?) AND NOT EXISTS(
          SELECT 1 FROM funding_covers WHERE uid=? AND symbol=? AND seq>?)",params![end,symbol,owner,symbol,r.get::<_,i64>("seq")?],|row|row.get(0))?);
    };
    let closed: i64 = r.get("closed_ms")?;
    if closed < at {
        return Ok(false);
    }
    if stop {
        let stop_body = json!({"kind":STOP,"owner":owner,"cover":id});
        return Ok(closed < end
            && moves == 0
            && r.get::<_, i64>("amount")? == 0
            && command_ok(
                db,
                &owner,
                &r.get::<_, String>("stop_nonce")?,
                &stop_body.to_string(),
                &acknowledgement(&owner, &id, &symbol, end, STOP, closed),
            )?);
    }
    let period: i64 = r.get("period")?;
    if closed < end || r.get::<_, String>("market")? != symbol || r.get::<_, i64>("cutoff")? != end
    {
        return Ok(false);
    }
    let through: i64 = r.get("through_seq")?;
    let mut bills = db.prepare(
        "SELECT expected,from_free FROM perp_funding_payments WHERE period=? AND payer=?",
    )?;
    let mut payments = bills.query(params![period, owner])?;
    let mut expected = 0i128;
    let mut paid = 0i128;
    while let Some(p) = payments.next()? {
        expected += i128::from(p.get::<_, i64>(0)?);
        paid += i128::from(p.get::<_, i64>(1)?);
    }
    let source = free(db, &owner, &wallet, through)?;
    let futures = free(db, &owner, "futures", through)?;
    let basis = Basis {
        waived: r.get::<_, String>("period_state")? != "settled",
        restricted: r.get("restricted")?,
        changed: r.get::<_, i64>("final_generation")? != t.generation,
        expected,
        source,
        futures,
        keep,
        cap,
    };
    let (outcome, n) = basis.draw();
    if state != outcome
        || expected.to_string() != r.get::<_, String>("expected")?
        || n != r.get::<_, i64>("amount")?
        || source != r.get::<_, i64>("source_before")?
        || futures != r.get::<_, i64>("futures_before")?
        || paid != expected.min(i128::from(futures) + i128::from(n))
        || moves != if n > 0 { 2 } else { 0 }
    {
        return Ok(false);
    }
    if n == 0 {
        return Ok(true);
    }
    let debit: i64 = r.get("debit")?;
    let credit: i64 = r.get("credit")?;
    Ok(debit==through+1 && credit==debit+1 && db.query_row(
        "SELECT EXISTS(SELECT 1 FROM movements m JOIN movements p ON p.uid=m.uid AND p.asset=m.asset AND p.ref=m.ref
        WHERE m.seq=? AND p.seq=? AND m.ref=? AND m.uid=? AND m.wallet=? AND m.asset='USDT' AND p.wallet='futures'
        AND m.free_delta=? AND p.free_delta=? AND m.held_delta=0 AND p.held_delta=0 AND m.reason=? AND p.reason=?
        AND m.free_after=? AND p.free_after=?)",
        params![debit,credit,id,owner,wallet,-n,n,OUT,IN,source-n,futures+n],|row|row.get(0))?)
}
pub fn ledger(db: &Db) -> Result<(i64, i64, bool)> {
    let n: i64 = db.query_row(TABLES, [], |r| r.get(0))?;
    if n != 2 {
        return Ok((
            0,
            0,
            n == 0 && !db.query_row(USED, [], |r| r.get::<_, bool>(0))?,
        ));
    }
    let count: i64 = db.query_row("SELECT count(*) FROM funding_covers", [], |r| r.get(0))?;
    let draws: i64 = db.query_row(
        "SELECT count(*) FROM funding_cover_results WHERE amount>0",
        [],
        |r| r.get(0),
    )?;
    if db.query_row(BAD, [], |r| r.get::<_, bool>(0))? {
        return Ok((count, draws, false));
    }
    let mut stmt=db.prepare("SELECT g.*,r.state,r.closed_ms,r.stop_nonce,r.period,r.through_seq,r.source_before,r.futures_before,r.expected,
       r.restricted,r.generation final_generation,r.amount,r.debit,r.credit,p.symbol market,p.ends_ms cutoff,p.state period_state,
       COALESCE((SELECT id FROM funding_covers WHERE uid=g.uid AND symbol=g.symbol AND seq<g.seq ORDER BY seq DESC LIMIT 1),'') previous,
       (SELECT count(*) FROM audit WHERE action='funding_cover' AND actor=g.uid AND target=g.id) arms,
       (SELECT count(*) FROM audit WHERE action='stop_funding_cover' AND actor=g.uid AND target=g.id) stops,
       (SELECT count(*) FROM movements WHERE reason IN('资金费补足划出','资金费补足划入') AND ref=g.id) moves
       FROM funding_covers g LEFT JOIN funding_cover_results r ON r.cover=g.id LEFT JOIN perp_funding_periods p ON p.seq=r.period")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        if !matches!(check(db, r), Ok(true)) {
            return Ok((count, draws, false));
        }
    }
    Ok((count, draws, true))
}
