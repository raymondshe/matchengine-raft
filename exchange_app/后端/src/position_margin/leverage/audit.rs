use super::*;
const EXISTS: &str = "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='position_leverage_changes')";
const EVIDENCE: &str = "SELECT EXISTS(SELECT 1 FROM audit WHERE action='position_leverage')
    OR EXISTS(SELECT 1 FROM movements WHERE reason IN ('调杠杆追加保证金','调杠杆取回保证金'))";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    if !sqlx::query_scalar::<_, bool>(EXISTS)
        .fetch_one(&mut *c)
        .await?
    {
        ensure(
            !sqlx::query_scalar::<_, bool>(EVIDENCE)
                .fetch_one(&mut *c)
                .await?,
            "合约杠杆调整记录缺失，请恢复原账本",
        )?;
    }
    sqlx::raw_sql(include_str!("../../../position_leverage.sql"))
        .execute(c)
        .await?;
    Ok(())
}
pub fn ledger(db: &rusqlite::Connection) -> Result<(i64, bool)> {
    if !db.query_row(EXISTS, [], |r| r.get::<_, bool>(0))? {
        return Ok((0, !db.query_row(EVIDENCE, [], |r| r.get::<_, bool>(0))?));
    }
    let mismatch:bool=db.query_row("SELECT EXISTS(
      SELECT 1 FROM position_leverage_changes a
      LEFT JOIN contracts p ON p.id=a.contract_id
      LEFT JOIN position_margin_terms t ON t.contract_id=a.contract_id
      LEFT JOIN mark_samples b ON b.symbol=a.symbol AND b.observed_ms=a.marked_ms
      LEFT JOIN position_margin_changes c ON c.seq=a.adjustment
      LEFT JOIN movements m ON m.seq=a.movement
      WHERE p.symbol IS NOT a.symbol OR p.entry IS NOT a.entry OR b.price IS NOT a.mark
       OR (CASE a.side WHEN 'long' THEN p.buyer ELSE p.seller END) IS NOT a.uid
       OR a.target IS NOT COALESCE((SELECT next.previous FROM position_leverage_changes next
                WHERE next.contract_id=a.contract_id AND next.uid=a.uid AND next.seq>a.seq ORDER BY next.seq LIMIT 1),
              CASE a.side WHEN 'long' THEN t.long_leverage ELSE t.short_leverage END)
       OR (a.movement IS NOT NULL AND (
          m.ref IS NOT a.ref OR m.uid IS NOT a.uid OR m.wallet IS NOT 'futures' OR m.asset IS NOT 'USDT'
          OR m.held_delta IS NOT a.margin_after-a.margin_before OR m.free_delta IS NOT a.free_after-a.free_before
          OR m.free_after<>a.free_after OR m.reason<>CASE a.release WHEN 1 THEN '调杠杆取回保证金' ELSE '调杠杆追加保证金' END
          OR c.ref IS NOT a.ref OR c.quote_tag IS NOT a.quote_tag OR c.uid IS NOT a.uid OR c.contract_id IS NOT a.contract_id
          OR c.side<>a.side OR c.symbol<>a.symbol OR c.mark<>a.mark OR c.marked_ms<>a.marked_ms OR c.lot_quantity<>a.lot_quantity
          OR c.margin_before<>a.margin_before OR c.margin_after<>a.margin_after OR c.free_after<>a.free_after
          OR c.trigger_before IS NOT a.trigger_before OR c.trigger_after IS NOT a.trigger_after)))
       OR EXISTS(SELECT 1 FROM movements m LEFT JOIN position_leverage_changes a ON m.seq=a.movement
            WHERE m.reason IN ('调杠杆追加保证金','调杠杆取回保证金') AND a.seq IS NULL)
       OR EXISTS(SELECT 1 FROM audit v LEFT JOIN position_leverage_changes a ON a.ref=v.target
            WHERE v.action='position_leverage' AND a.uid IS NOT v.actor)
       OR (SELECT count(*) FROM audit WHERE action='position_leverage')<>(SELECT count(*) FROM position_leverage_changes)",[],|r|r.get(0))?;
    let mut valid = !mismatch;
    let mut count = 0;
    let mut stmt = db.prepare("SELECT * FROM position_leverage_changes")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let long = r.get::<_, String>("side")? == "long";
        let own = r.get("margin_before")?;
        let other = r.get("peer_margin")?;
        let lot = Terms {
            entry: r.get("entry")?,
            quantity: r.get("lot_quantity")?,
            long_margin: if long { own } else { other },
            short_margin: if long { other } else { own },
        };
        let old = lot.bounds();
        let before: Option<i64> = r.get("trigger_before")?;
        let after: Option<i64> = r.get("trigger_after")?;
        let margin: i64 = r.get("margin_after")?;
        valid &= before == if long { old.0 } else { old.1 };
        let calculate = target_margin(
            lot,
            long,
            r.get("mark")?,
            r.get("previous")?,
            r.get("target")?,
            r.get("release")?,
        );
        valid &= calculate.is_ok_and(|q| q.after == margin && q.trigger == after);
        count += 1;
    }
    Ok((count, valid))
}
