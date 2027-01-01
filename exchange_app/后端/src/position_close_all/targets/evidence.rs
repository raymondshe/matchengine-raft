use super::*;
use rusqlite::{Connection as Db, params};
const TABLES: &str = "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN('pnl_targets','pnl_scopes','pnl_ticks','pnl_watch')";
const GUARDS:&str="SELECT count(*) FROM sqlite_schema WHERE type='trigger' AND name IN
 ('pnl_tick_mark','pnl_tick_trade','pnl_finish','pnl_immutable','pnl_keep','pnl_scope_fixed','pnl_scope_keep','pnl_restrict','pnl_open','pnl_change','pnl_collateral','pnl_fee_change')";
const USED:&str="SELECT EXISTS(SELECT 1 FROM audit WHERE action IN ('pnl_target','pnl_target_cancel','pnl_target_end')) OR
 EXISTS(SELECT 1 FROM close_batches WHERE nonce LIKE 'pnl/%') OR EXISTS(SELECT 1 FROM commands WHERE json_extract(result,'$.kind') IN('pnl_target','pnl_target_cancel'))";
const WARN: &str = "总盈亏全平记录不完整，请核对原始账本";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(TABLES).fetch_one(&mut *c).await?;
    ensure(
        (n == 0
            && !sqlx::query_scalar::<_, bool>(USED)
                .fetch_one(&mut *c)
                .await?)
            || (n == 4
                && sqlx::query_scalar::<_, i64>(GUARDS)
                    .fetch_one(&mut *c)
                    .await?
                    == 12),
        WARN,
    )?;
    sqlx::raw_sql(include_str!("../../../pnl_targets.sql"))
        .execute(c)
        .await?;
    Ok(())
}
fn frame(db: &Db, s: &Spec, raw: &Value, scope: &Value, hit: Option<&str>) -> Result<Vec<Lot>> {
    let lots = serde_json::from_value::<Vec<Lot>>(raw["lots"].clone()).map_err(|_| bad(WARN))?;
    let tape = serde_json::from_value::<Tape>(raw["tape"].clone()).map_err(|_| bad(WARN))?;
    let when = raw["frame"]["atMs"].as_i64().ok_or_else(|| bad(WARN))?;
    let (total, view) = measure(&lots, &tape, &s.source, when)?;
    ensure(
        !lots.is_empty()
            && scope == &fingerprint(&lots)?
            && raw["frame"] == view
            && s.hit(total)? == hit,
        WARN,
    )?;
    for (symbol, m) in tape {
        let tick = m.mark.ok_or_else(|| bad(WARN))?;
        ensure(db.query_row("SELECT EXISTS(SELECT 1 FROM mark_samples m JOIN perp_reference_quotes q ON q.symbol=m.symbol AND q.observed_ms=m.observed_ms AND q.mark_price=m.price WHERE m.symbol=? AND m.observed_ms=? AND m.price=?)",params![symbol,tick.at,tick.price],|r|r.get(0))?,WARN)?;
        if let Some(t) = m.last {
            ensure(s.source=="contract"&&db.query_row("SELECT EXISTS(SELECT 1 FROM fills WHERE seq=? AND symbol=? AND venue='perp' AND price=? AND created*1000+COALESCE(subsecond_ms,0)=?)",params![t.fill,symbol,t.price,t.at],|r|r.get(0))?,WARN)?;
        }
    }
    Ok(lots)
}
fn posted(
    db: &Db,
    uid: &str,
    id: &str,
    kind: &str,
    nonce: &str,
    request: &str,
    at: i64,
) -> Result<()> {
    ensure(db.query_row("SELECT EXISTS(SELECT 1 FROM commands WHERE uid=?1 AND nonce=?2 AND fingerprint=?3 AND result=?4)
 AND EXISTS(SELECT 1 FROM audit WHERE actor=?1 AND action=?5 AND target=?6)",params![uid,nonce,digest(request.as_bytes()),ack(id,uid,kind,at).to_string(),kind,id],|r|r.get(0))?,WARN)
}
fn inspect(db: &Db) -> Result<()> {
    ensure(
        db.query_row::<i64, _, _>(GUARDS, [], |r| r.get(0))? == 12,
        WARN,
    )?;
    let consistent:bool=db.query_row("SELECT
 (SELECT COUNT(*) FROM pnl_targets WHERE state='armed')=(SELECT COUNT(*) FROM pnl_watch)
 AND (SELECT COUNT(*) FROM pnl_targets WHERE state!='armed')=(SELECT COUNT(*) FROM audit WHERE action='pnl_target_end')
 AND (SELECT COUNT(*) FROM pnl_targets WHERE batch IS NOT NULL)=(SELECT COUNT(*) FROM close_batches WHERE nonce LIKE 'pnl/%')
 AND (SELECT COUNT(*) FROM pnl_targets)+(SELECT COUNT(*) FROM pnl_targets WHERE state='cancelled')=(SELECT COUNT(*) FROM commands WHERE json_extract(result,'$.kind') IN('pnl_target','pnl_target_cancel'))
 AND NOT EXISTS(SELECT 1 FROM pnl_targets p WHERE (p.state='armed')<>EXISTS(SELECT 1 FROM pnl_watch w WHERE w.plan=p.id AND w.uid=p.uid AND w.source=p.source)
 OR (p.state!='armed' AND NOT EXISTS(SELECT 1 FROM audit a WHERE a.target=p.id AND a.actor=p.uid AND a.action='pnl_target_end' AND a.reason=p.state))
 OR (p.state='replaced')<>EXISTS(SELECT 1 FROM pnl_targets r WHERE r.previous=p.id AND r.uid=p.uid AND r.created_ms=p.finished_ms)
 OR (p.batch IS NOT NULL AND NOT EXISTS(SELECT 1 FROM close_batches b WHERE b.id=p.batch AND b.uid=p.uid AND b.nonce='pnl/'||p.id AND b.created_ms=p.finished_ms)))
 AND NOT EXISTS(SELECT 1 FROM pnl_scopes s JOIN pnl_targets p ON p.id=s.plan WHERE s.revision>0 AND NOT EXISTS(
 SELECT 1 FROM trade_fee_schedules f WHERE f.seq=s.revision AND f.symbol=s.symbol AND f.venue='perp'))
 AND NOT EXISTS(SELECT 1 FROM pnl_ticks t WHERE CASE WHEN t.fill IS NULL THEN NOT EXISTS(SELECT 1 FROM mark_samples m JOIN perp_reference_quotes q ON q.symbol=m.symbol AND q.observed_ms=m.observed_ms AND q.mark_price=m.price WHERE m.symbol=t.symbol AND m.observed_ms=t.observed AND m.price=t.price)
 ELSE NOT EXISTS(SELECT 1 FROM fills WHERE seq=t.fill AND venue='perp' AND symbol=t.symbol AND price=t.price AND created*1000+COALESCE(subsecond_ms,0)=t.observed) END)",[],|r|r.get(0))?;
    ensure(consistent, WARN)?;
    let secret: Vec<u8> = db.query_row(
        "SELECT secret FROM market_cursor_key WHERE singleton=1",
        [],
        |r| r.get(0),
    )?;
    let key = hmac::Key::new(hmac::HMAC_SHA256, &secret);
    let mut q = db.prepare("SELECT * FROM pnl_targets")?;
    let mut all = q.query([])?;
    while let Some(r) = all.next()? {
        let uid: String = r.get("uid")?;
        let id: String = r.get("id")?;
        let raw: String = r.get("request")?;
        let nonce: String = r.get("nonce")?;
        let created: i64 = r.get("created_ms")?;
        let state: String = r.get("state")?;
        let request: Value = serde_json::from_str(&raw).map_err(|_| bad(WARN))?;
        let terms = &request["terms"];
        let scope = &terms["snapshot"]["positions"];
        let spec = parse(&terms["spec"])?;
        let expires: i64 = r.get("expires_ms")?;
        ensure(
            terms["owner"] == uid
                && terms["id"] == id
                && spec.source == r.get::<_, String>("source")?
                && spec.previous == r.get::<_, Option<String>>("previous")?
                && created.checked_add(spec.days * 86_400_000) == Some(expires)
                && spec.loss == r.get::<_, Option<i64>>("loss")?.map(fmt)
                && spec.profit == r.get::<_, Option<i64>>("profit")?.map(fmt),
            WARN,
        )?;
        posted(db, &uid, &id, CREATE, &nonce, &raw, created)?;
        let start = unpack(
            &key,
            &id,
            "start",
            serde_json::from_str(&r.get::<_, String>("initial")?).map_err(|_| bad(WARN))?,
        )?;
        ensure(
            start["request"] == digest(raw.as_bytes())
                && start["nonce"] == nonce
                && start["created"] == created,
            WARN,
        )?;
        let original = frame(db, &spec, &start, scope, None)?;
        let mut revisions = db.prepare("SELECT symbol,revision FROM pnl_scopes WHERE plan=?")?;
        let context = &terms["snapshot"]["fees"];
        let fees = revisions
            .query_map([&id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<std::result::Result<BTreeMap<_, _>, _>>()?;
        ensure(
            context.as_object().is_some_and(|o| o.len() == fees.len())
                && fees
                    .iter()
                    .all(|(sym, n)| context[sym]["revision"] == n.to_string().as_str()),
            WARN,
        )?;
        if state == "armed" {
            let (cursor, samples): (i64, String) = db.query_row(
                "SELECT cursor,samples FROM pnl_watch WHERE plan=?",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let tape = watch::resume(&key, &id, &samples, cursor)?;
            ensure(tape.keys().eq(fees.keys()), WARN)?;
            let count: i64 = db.query_row(
                "SELECT COUNT(*) FROM contracts WHERE state='open' AND (buyer=?1 OR seller=?1)",
                [&uid],
                |r| r.get(0),
            )?;
            ensure(count == original.len() as i64, WARN)?;
            for l in original {
                ensure(db.query_row("SELECT EXISTS(SELECT 1 FROM contracts WHERE id=? AND state='open' AND symbol=? AND quantity=? AND entry=? AND (CASE WHEN ? THEN buyer ELSE seller END)=?)",params![l.id,l.symbol,l.quantity,l.entry,l.long,uid],|r|r.get(0))?,WARN)?;
            }
        } else {
            let finished: i64 = r.get("finished_ms")?;
            if state == "cancelled" {
                posted(
                    db,
                    &uid,
                    &id,
                    CANCEL,
                    &r.get::<_, String>("cancel_nonce")?,
                    &json!({"kind":CANCEL,"id":id}).to_string(),
                    finished,
                )?;
            }
            if state == "expired" {
                ensure(finished >= expires, WARN)?;
            }
            if let Some(batch) = r.get::<_, Option<String>>("batch")? {
                let decision = unpack(
                    &key,
                    &id,
                    "end",
                    serde_json::from_str(&r.get::<_, String>("decision")?)
                        .map_err(|_| bad(WARN))?,
                )?;
                ensure(
                    finished < expires
                        && decision["created"] == finished
                        && decision["batch"] == batch
                        && decision["state"] == state,
                    WARN,
                )?;
                let book = frame(db, &spec, &decision, scope, Some(&state))?;
                let mut legs=db.prepare("SELECT l.root,l.requested,l.symbol,l.is_long,l.bound,COALESCE(f.revision,0) FROM close_batches b JOIN close_legs l ON l.batch=b.seq
        LEFT JOIN trade_batch_fees f ON f.batch=l.batch AND f.symbol=l.symbol WHERE b.id=? AND l.root=l.contract ORDER BY l.root")?;
                let mut rows = legs.query([&batch])?;
                for l in book {
                    let leg = rows.next()?.ok_or_else(|| bad(WARN))?;
                    let price = decision["tape"][&l.symbol]["mark"]["price"]
                        .as_i64()
                        .ok_or_else(|| bad(WARN))?;
                    ensure(
                        leg.get::<_, String>(0)? == l.id
                            && leg.get::<_, i64>(1)? == l.quantity
                            && leg.get::<_, String>(2)? == l.symbol
                            && leg.get::<_, bool>(3)? == l.long
                            && leg.get::<_, i64>(4)? == protected_market_price(price, l.long)?
                            && fees.get(&l.symbol) == Some(&leg.get::<_, i64>(5)?),
                        WARN,
                    )?;
                }
                ensure(rows.next()?.is_none(), WARN)?;
            }
        }
    }
    Ok(())
}
pub fn ledger(db: &Db) -> Result<(i64, i64, bool)> {
    let n: i64 = db.query_row(TABLES, [], |r| r.get(0))?;
    if n != 4 {
        return Ok((
            0,
            0,
            n == 0 && !db.query_row::<bool, _, _>(USED, [], |r| r.get(0))?,
        ));
    }
    let (plans, hits) = db.query_row("SELECT count(*),count(batch) FROM pnl_targets", [], |r| {
        Ok((r.get(0)?, r.get(1)?))
    })?;
    Ok((plans, hits, inspect(db).is_ok()))
}
