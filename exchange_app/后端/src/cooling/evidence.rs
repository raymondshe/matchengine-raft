use super::*;
use rusqlite::{Connection as Db, params};

const SCHEMA: &str = "SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN ('trade_cooling','trade_cooling_items')";
const USED: &str = "SELECT EXISTS(SELECT 1 FROM audit WHERE action='trade_cooling') OR EXISTS(SELECT 1 FROM commands WHERE json_extract(result,'$.kind')='trade_cooling') OR EXISTS(SELECT 1 FROM movements WHERE reason='合约冷静期撤回开仓委托')";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    ensure(
        n == 2
            || (n == 0
                && !sqlx::query_scalar::<_, bool>(USED)
                    .fetch_one(&mut *c)
                    .await?),
        "交易冷静期记录缺失，请核对原账本",
    )?;
    sqlx::raw_sql(include_str!("../../trade_cooling.sql"))
        .execute(c)
        .await?;
    Ok(())
}
const INVALID:&str="SELECT EXISTS(SELECT 1 FROM trade_cooling_items i LEFT JOIN trade_cooling p ON p.id=i.period
 LEFT JOIN orders o ON o.id=i.subject AND i.kind='order' LEFT JOIN perp_conditional_orders t ON t.id=i.subject AND i.kind='conditional'
 WHERE p.market IS NOT 'futures'
 OR (i.kind='order' AND (o.uid IS NOT p.uid OR o.state IS NOT 'cancelled' OR o.venue IS NOT 'perp' OR o.intent IS NOT 'open' OR
 o.symbol IS NOT i.symbol OR o.price IS NOT i.price OR o.side IS NOT i.side OR o.remaining IS NOT i.quantity OR o.reserve IS NOT 0 OR o.seq>p.order_tip))
 OR (i.kind='conditional' AND (t.uid IS NOT p.uid OR t.state IS NOT 'cancelled' OR t.symbol IS NOT i.symbol OR t.side IS NOT i.side
 OR t.quantity IS NOT i.quantity OR t.trigger_price IS NOT i.price OR t.reason IS NOT '合约冷静期撤回开仓委托' OR t.seq>p.condition_tip OR t.updated_ms IS NOT p.started_ms)))
 OR EXISTS(SELECT 1 FROM audit a LEFT JOIN trade_cooling p ON p.id=a.target WHERE a.action='trade_cooling' AND p.uid IS NOT a.actor)
 OR EXISTS(SELECT 1 FROM movements m LEFT JOIN trade_cooling p ON p.movement=m.seq WHERE m.reason='合约冷静期撤回开仓委托' AND p.id IS NULL)
 OR EXISTS(SELECT 1 FROM commands c LEFT JOIN trade_cooling p ON p.uid=c.uid AND p.nonce=c.nonce WHERE json_extract(c.result,'$.kind')='trade_cooling' AND p.id IS NULL)
 OR EXISTS(SELECT 1 FROM trade_cooling p LEFT JOIN users u ON u.id=p.uid LEFT JOIN movements m ON m.seq=p.movement
 WHERE u.role IS NOT 'customer' OR p.until_ms<>p.started_ms+p.days*86400000
 OR (SELECT COUNT(*) FROM audit a WHERE a.action='trade_cooling' AND a.target=p.id AND a.actor=p.uid AND a.reason=p.market||'/'||p.days)<>1
 OR EXISTS(SELECT 1 FROM trade_cooling old WHERE old.uid=p.uid AND old.market=p.market AND old.seq<p.seq AND old.until_ms>p.started_ms)
 OR (p.movement IS NOT NULL AND (m.uid IS NOT p.uid OR m.ref IS NOT p.id OR m.reason IS NOT '合约冷静期撤回开仓委托' OR
 m.wallet IS NOT 'futures' OR m.asset IS NOT 'USDT' OR m.free_delta IS NOT p.released OR m.held_delta IS NOT -p.released))
 OR (p.market='futures' AND (
   EXISTS(SELECT 1 FROM orders o WHERE o.uid=p.uid AND o.venue='perp' AND o.intent='open' AND
     ((o.seq>p.order_tip AND (o.created+1)*1000<=p.until_ms) OR (o.state='open' AND p.until_ms>CAST(unixepoch('subsec')*1000 AS INTEGER))))
   OR EXISTS(SELECT 1 FROM perp_conditional_orders o WHERE o.uid=p.uid AND ((o.seq>p.condition_tip AND o.created_ms<p.until_ms)
      OR (o.state IN ('armed','queued') AND p.until_ms>CAST(unixepoch('subsec')*1000 AS INTEGER))))
   OR EXISTS(SELECT 1 FROM position_leverage_changes l WHERE l.uid=p.uid AND l.seq>p.leverage_tip AND l.target>l.previous AND l.created_ms<p.until_ms)
   OR EXISTS(SELECT 1 FROM position_margin_changes m WHERE m.uid=p.uid AND m.seq>p.margin_tip AND m.direction='remove' AND m.created_ms<p.until_ms)))
 OR (p.market='margin' AND EXISTS(SELECT 1 FROM margin_loan_events l WHERE l.uid=p.uid AND l.seq>p.loan_tip AND l.action='borrow' AND (l.created+1)*1000<=p.until_ms)))";

// Orders and loan events in older ledgers have second precision. Sequence tips
// distinguish pre-existing activity. The final fractional second is guarded at
// write time but is not treated as a discrepancy from a rounded timestamp alone.
pub fn ledger(db: &Db) -> Result<(i64, bool)> {
    let n: i64 = db.query_row(SCHEMA, [], |r| r.get(0))?;
    if n != 2 {
        return Ok((
            0,
            n == 0 && !db.query_row(USED, [], |r| r.get::<_, bool>(0))?,
        ));
    }
    let count: i64 = db.query_row("SELECT COUNT(*) FROM trade_cooling", [], |r| r.get(0))?;
    let guards:i64=db.query_row("SELECT count(*) FROM sqlite_schema WHERE type='trigger' AND name IN ('cooling_fixed','cooling_keep','cooling_item_fixed','cooling_item_keep','cooling_perp_order','cooling_perp_plan','cooling_loan','cooling_leverage','cooling_collateral','cooling_no_overlap')",[],|r|r.get(0))?;
    if guards != 10 || db.query_row(INVALID, [], |r| r.get::<_, bool>(0))? {
        return Ok((count, false));
    }
    let mut q=db.prepare("SELECT p.*,c.result,c.fingerprint FROM trade_cooling p LEFT JOIN commands c ON c.uid=p.uid AND c.nonce=p.nonce")?;
    let mut rows = q.query([])?;
    let mut list=db.prepare("SELECT kind,subject,symbol,side,quantity,price,reserve,prior FROM trade_cooling_items WHERE period=? ORDER BY seq")?;
    while let Some(r) = rows.next()? {
        let key: String = r.get("id")?;
        let uid: String = r.get("uid")?;
        let m: String = r.get("market")?;
        let at: i64 = r.get("started_ms")?;
        let days: i64 = r.get("days")?;
        let original: String = r.get("request")?;
        let Ok(v) = serde_json::from_str::<Value>(&original) else {
            return Ok((count, false));
        };
        let mut items = list.query(params![key])?;
        let mut seen = Vec::new();
        let mut released = 0i64;
        while let Some(x) = items.next()? {
            let held: i64 = x.get(6)?;
            released = released
                .checked_add(held)
                .ok_or_else(|| bad("交易冷静期解冻超限"))?;
            seen.push(line(
                x.get::<_, String>(0)?.as_str(),
                x.get::<_, String>(1)?.as_str(),
                x.get::<_, String>(2)?.as_str(),
                x.get::<_, String>(3)?.as_str(),
                x.get(4)?,
                x.get(5)?,
                held,
                x.get::<_, String>(7)?.as_str(),
            ));
        }
        let mut summary = impact(&seen, released);
        if v["terms"]["impact"].get("twap").is_some() {
            if !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='twap_events')",
                [],
                |r| r.get::<_, bool>(0),
            )? {
                return Ok((count, false));
            }
            let mut stmt=db.prepare("SELECT p.id,p.symbol,p.side,e.revision-1 FROM twap_plans p JOIN twap_events e ON e.plan=p.id WHERE p.uid=? AND p.wallet='futures' AND p.intent='open' AND json_extract(e.data,'$.action')='stop' AND json_extract(e.data,'$.note')=? ORDER BY p.seq")?;
            let plans = stmt
                .query_map(params![uid, format!("合约开仓冷静期 {key}")], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            if plans.is_empty() {
                return Ok((count, false));
            }
            summary["twap"] = json!(plans);
        }
        let terms = &v["terms"];
        let result = receipt(
            &key,
            &uid,
            &m,
            days,
            at,
            summary.clone(),
            r.get("movement")?,
        )
        .to_string();
        if released != r.get::<_, i64>("released")?
            || v["kind"] != KIND
            || terms["market"] != m
            || terms["days"] != days
            || terms["owner"] != uid
            || terms["impact"] != summary
            || !terms["previewMs"].as_i64().is_some_and(|n| {
                n <= at
                    && at < n.saturating_add(PREVIEW)
                    && terms["expiresMs"] == n.saturating_add(PREVIEW)
            })
            || r.get::<_, String>("receipt")? != result
            || r.get::<_, Option<String>>("result")?.as_ref() != Some(&result)
            || r.get::<_, Option<String>>("fingerprint")? != Some(digest(original.as_bytes()))
        {
            return Ok((count, false));
        }
    }
    Ok((count, true))
}
