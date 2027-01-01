use super::*;
const COUNT: &str = "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN ('perp_guard_rules','perp_guard_watch','perp_guard_events','perp_guard_heads')";
const PRIOR: &str =
    "SELECT EXISTS(SELECT 1 FROM audit WHERE action IN ('position_guard','position_guard_event'))
 OR EXISTS(SELECT 1 FROM movements WHERE reason='合约自动追加保证金')
 OR EXISTS(SELECT 1 FROM position_margin_changes WHERE quote_tag GLOB 'guard/*')";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(COUNT).fetch_one(&mut *c).await?;
    ensure(
        n == 4
            || (n == 0
                && !sqlx::query_scalar::<_, bool>(PRIOR)
                    .fetch_one(&mut *c)
                    .await?),
        "合约保护授权或追加记录不完整，请恢复原账本",
    )?;
    sqlx::raw_sql(include_str!("../../../perp_guard.sql"))
        .execute(c)
        .await?;
    Ok(())
}
const INCONSISTENT:&str="SELECT
 EXISTS(SELECT 1 FROM perp_guard_rules p LEFT JOIN contracts c ON c.id=p.contract
   LEFT JOIN commands k ON k.uid=p.uid AND k.nonce=p.nonce
   LEFT JOIN accepted_perp_quotes q ON q.symbol=p.symbol AND q.observed_ms=p.observed_ms
   WHERE p.uid IS NOT CASE WHEN p.side='long' THEN c.buyer ELSE c.seller END
   OR p.entry IS NOT c.entry OR p.symbol IS NOT c.symbol OR p.quantity<c.quantity
   OR p.cap>100000000000000000 OR p.keep_free>100000000000000000
   OR (p.mode!='off' AND (q.price IS NOT p.mark OR p.created_ms-p.observed_ms NOT BETWEEN 0 AND 90000))
   OR p.previous<>COALESCE((SELECT MAX(x.seq) FROM perp_guard_rules x WHERE x.uid=p.uid AND x.contract=p.contract AND x.seq<p.seq),0)
   OR p.used<>COALESCE((SELECT used+amount FROM perp_guard_events x WHERE x.uid=p.uid AND x.contract=p.contract AND x.rule<p.seq ORDER BY seq DESC LIMIT 1),0)
   OR json_extract(k.result,'$.id') IS NOT p.id OR json_extract(k.result,'$.owner') IS NOT p.uid
   OR json_extract(k.result,'$.contract') IS NOT p.contract OR json_extract(k.result,'$.mode') IS NOT p.mode
   OR json_extract(k.result,'$.revision') IS NOT CAST(p.seq AS TEXT) OR json_extract(k.result,'$.createdMs') IS NOT p.created_ms
   OR (p.revoked_ms IS NOT NULL AND p.revoked_ms<p.created_ms)
   OR (EXISTS(SELECT 1 FROM perp_guard_watch w WHERE w.rule=p.seq))<>(
       p.mode!='off' AND p.revoked_ms IS NULL AND c.state='open' AND NOT EXISTS(SELECT 1 FROM perp_guard_rules y WHERE y.uid=p.uid AND y.contract=p.contract AND y.seq>p.seq)))
 OR EXISTS(SELECT 1 FROM perp_guard_watch w LEFT JOIN perp_guard_rules p ON w.rule=p.seq JOIN users u ON u.id=w.uid
       WHERE w.uid IS NOT p.uid OR w.contract IS NOT p.contract OR w.side IS NOT p.side OR w.symbol IS NOT p.symbol
        OR u.frozen=1 OR u.banned=1 OR w.dirty NOT IN(0,1) OR w.warned NOT IN(0,1) OR (w.dirty=1 AND w.edge IS NOT NULL))
 OR EXISTS(SELECT 1 FROM perp_guard_events e LEFT JOIN perp_guard_rules p ON p.seq=e.rule
     LEFT JOIN accepted_perp_quotes q ON q.symbol=e.symbol AND q.observed_ms=e.observed_ms
     LEFT JOIN position_margin_changes c ON c.seq=e.adjustment LEFT JOIN movements m ON m.seq=e.movement
     WHERE p.contract IS NOT e.contract OR p.uid IS NOT e.uid OR p.side IS NOT e.side OR p.symbol IS NOT e.symbol
       OR p.entry IS NOT e.entry OR p.quantity<e.quantity OR p.mode='off' OR q.price IS NOT e.mark
       OR p.created_ms>e.created_ms OR p.observed_ms>=e.observed_ms OR e.created_ms>p.revoked_ms OR e.read_ms<e.created_ms
       OR EXISTS(SELECT 1 FROM perp_guard_rules y WHERE y.contract=e.contract AND y.uid=e.uid AND y.seq>p.seq AND y.created_ms<e.created_ms)
       OR e.free<0 OR e.held<0 OR e.used<0 OR e.used>100000000000000000 OR e.amount>100000000000000000
       OR e.used<>COALESCE((SELECT z.used+z.amount FROM perp_guard_events z WHERE z.uid=e.uid AND z.contract=e.contract AND z.seq<e.seq ORDER BY z.seq DESC LIMIT 1),0)
       OR (e.state='added' AND (m.ref IS NOT e.id OR m.uid IS NOT e.uid OR m.reason IS NOT '合约自动追加保证金'
            OR m.asset IS NOT 'USDT' OR m.wallet IS NOT 'futures' OR m.free_delta<>-e.amount OR m.held_delta<>e.amount
            OR m.free_after<>e.free-e.amount OR m.held_after<>e.held+e.amount OR p.cap<e.used+e.amount OR p.keep_free>m.free_after
            OR c.ref IS NOT e.id OR c.contract_id IS NOT e.contract OR c.quote_tag IS NOT 'guard/'||e.id
            OR c.uid<>e.uid OR c.symbol<>e.symbol OR c.side<>e.side OR c.direction<>'add' OR c.amount<>e.amount
            OR c.free_after<>m.free_after OR c.mark<>e.mark OR c.marked_ms<>e.observed_ms OR c.lot_quantity<>e.quantity
            OR c.margin_before<>e.margin OR c.margin_after<>e.margin+e.amount)))
 OR EXISTS(SELECT 1 FROM movements m LEFT JOIN perp_guard_events e ON e.movement=m.seq
    WHERE m.reason='合约自动追加保证金' AND e.seq IS NULL)
 OR EXISTS(SELECT 1 FROM position_margin_changes c LEFT JOIN perp_guard_events e ON e.adjustment=c.seq
    WHERE c.quote_tag GLOB 'guard/*' AND e.seq IS NULL)
 OR EXISTS(SELECT 1 FROM audit a LEFT JOIN perp_guard_rules p ON p.id=a.target WHERE a.action='position_guard' AND (p.uid IS NOT a.actor OR p.contract IS NOT a.reason))
 OR EXISTS(SELECT 1 FROM audit a LEFT JOIN perp_guard_events e ON e.id=a.target WHERE a.action='position_guard_event' AND (e.uid IS NOT a.actor OR e.state IS NOT a.reason))
 OR (SELECT count(DISTINCT target) FROM audit WHERE action='position_guard_event')<>(SELECT count(*) FROM perp_guard_events)
 OR (SELECT count(DISTINCT target) FROM audit WHERE action='position_guard')<>(SELECT count(*) FROM perp_guard_rules)
 OR EXISTS(SELECT 1 FROM perp_guard_events e LEFT JOIN perp_guard_heads h ON h.uid=e.uid GROUP BY e.uid HAVING h.revision IS NOT count(*)+count(e.read_ms))";

pub fn ledger(db: &rusqlite::Connection) -> Result<(i64, bool)> {
    let n: i64 = db.query_row(COUNT, [], |r| r.get(0))?;
    if n != 4 {
        // Older archives may also predate the manual margin adjustment table.
        if n != 0 {
            return Ok((0, false));
        }
        let present: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='position_margin_changes')",
            [],
            |r| r.get(0),
        )?;
        let sql = if present {
            PRIOR
        } else {
            "SELECT EXISTS(SELECT 1 FROM audit WHERE action IN ('position_guard','position_guard_event')) OR EXISTS(SELECT 1 FROM movements WHERE reason='合约自动追加保证金')"
        };
        return Ok((0, !db.query_row(sql, [], |r| r.get::<_, bool>(0))?));
    }
    let mut valid = !db.query_row(INCONSISTENT, [], |r| r.get::<_, bool>(0))?;
    let mut stmt=db.prepare("SELECT p.cap,p.keep_free,p.used,k.result FROM perp_guard_rules p JOIN commands k ON k.uid=p.uid AND k.nonce=p.nonce")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let v: Value = serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default();
        valid &= v["cap"] == fmt(r.get(0)?)
            && v["keepFree"] == fmt(r.get(1)?)
            && v["spent"] == fmt(r.get(2)?);
    }
    let mut stmt=db.prepare("SELECT w.side,w.edge,c.quantity,c.entry,c.long_margin,c.short_margin FROM perp_guard_watch w JOIN contracts c ON c.id=w.contract WHERE w.dirty=0")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let t = Terms {
            quantity: r.get(2)?,
            entry: r.get(3)?,
            long_margin: r.get(4)?,
            short_margin: r.get(5)?,
        };
        valid &= edge(t, r.get::<_, String>(0)? == "long") == r.get(1)?;
    }
    let mut stmt=db.prepare("SELECT e.*,p.cap,p.mode,p.keep_free,c.trigger_before,c.trigger_after FROM perp_guard_events e JOIN perp_guard_rules p ON e.rule=p.seq LEFT JOIN position_margin_changes c ON c.seq=e.adjustment")?;
    let mut rows = stmt.query([])?;
    let mut count = 0;
    while let Some(r) = rows.next()? {
        count += 1;
        let long = r.get::<_, String>("side")? == "long";
        let own = r.get("margin")?;
        let peer = r.get("peer_margin")?;
        let mut terms = Terms {
            quantity: r.get("quantity")?,
            entry: r.get("entry")?,
            long_margin: if long { own } else { peer },
            short_margin: if long { peer } else { own },
        };
        let state: String = r.get("state")?;
        let q = engine::Check {
            terms,
            long,
            mark: r.get("mark")?,
            leverage: r.get("leverage")?,
            free: r.get("free")?,
            held: r.get("held")?,
            keep: r.get("keep_free")?,
            cap: r.get("cap")?,
            used: r.get("used")?,
            age: r
                .get::<_, i64>("created_ms")?
                .saturating_sub(r.get("observed_ms")?),
            restricted: false,
        };
        if !valid || q.leverage.is_some_and(|l| !matches!(l, 1 | 2 | 3 | 5 | 10)) {
            return Ok((count, false));
        }
        let (reason, amount) = q.decide(&r.get::<_, String>("mode")?);
        valid &= state == reason && amount == r.get::<_, i64>("amount")?;
        if amount > 0 {
            let bound = |t: Terms| if long { t.bounds().0 } else { t.bounds().1 };
            valid &= bound(terms) == r.get("trigger_before")?;
            if long {
                terms.long_margin += amount
            } else {
                terms.short_margin += amount
            }
            valid &= !terms.triggered(q.mark) && bound(terms) == r.get("trigger_after")?;
        }
    }
    Ok((count, valid))
}
