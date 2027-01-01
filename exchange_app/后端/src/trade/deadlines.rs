use super::{Order, release_funds};
use crate::core::*;
use serde_json::Value;
use sqlx::{Row, SqliteConnection, sqlite::SqliteConnectOptions};
use std::{path::Path, time::Duration};

pub const MIN_LEAD_MS: i64 = 600_000;
pub const MAX_DATE_MS: i64 = 253_402_300_799_000;
const BATCH: i64 = 64;

pub(crate) fn term(v: &Value, retained: bool, now: i64) -> Result<Option<i64>> {
    if v["timeInForce"] != "GTD" {
        ensure(
            v.get("goodTillDate").is_none(),
            "仅 GTD 限价委托可指定到期时间",
        )?;
        return Ok(None);
    }
    let raw = v["goodTillDate"]
        .as_i64()
        .ok_or_else(|| bad("请提供 GTD 到期的毫秒时间戳"))?;
    ensure(
        (1000..MAX_DATE_MS).contains(&raw),
        "GTD 到期时间超出有效范围",
    )?;
    let end = raw / 1000 * 1000;
    if retained {
        ensure(end > now, "原 GTD 委托已经到期")?;
    } else {
        ensure(
            end > now + MIN_LEAD_MS,
            "GTD 到期时间须晚于服务器当前时间十分钟",
        )?;
    }
    Ok(Some(end))
}

pub(super) async fn expire(c: &mut SqliteConnection, order: &Order, at: i64) -> Result<()> {
    let n = sqlx::query(
        "UPDATE order_deadlines SET active=0,expired_ms=?,expired_quantity=?,released=?
        WHERE order_id=? AND active=1 AND good_till_ms<=?",
    )
    .bind(at)
    .bind(order.left)
    .bind(order.reserve)
    .bind(&order.id)
    .bind(at)
    .execute(&mut *c)
    .await?
    .rows_affected();
    ensure(n == 1, "到期委托状态已变化")?;
    let reason = if order.venue == "spot" {
        "现货限价委托按时到期"
    } else {
        "合约限价委托按时到期"
    };
    let spot = order.venue == "spot";
    let (movement, repayment) = release_funds(c, order, "expired", reason, spot).await?;
    if spot {
        sqlx::query("INSERT INTO spot_deadline_releases(order_id,movement,borrowed,repayment) VALUES(?,?,?,?)")
          .bind(&order.id).bind(movement.ok_or_else(||bad("定时解冻流水缺失"))?).bind(order.borrowed).bind(repayment)
          .execute(c).await?;
    }
    Ok(())
}

async fn sweep(
    c: &mut SqliteConnection,
    owner: Option<&str>,
    at: i64,
    spot_only: bool,
) -> Result<usize> {
    let head = "SELECT o.* FROM order_deadlines d JOIN orders o ON o.id=d.order_id WHERE d.active=1 AND d.good_till_ms<=?";
    let condition = if owner.is_some() {
        " AND d.owner=?"
    } else {
        ""
    };
    let eligible = if spot_only { " AND o.venue='spot'" } else { "" };
    let sql = format!("{head}{condition}{eligible} ORDER BY d.good_till_ms,d.order_id LIMIT ?");
    let mut query = sqlx::query(&sql).bind(at);
    if let Some(uid) = owner {
        query = query.bind(uid);
    }
    let rows = query.bind(BATCH).fetch_all(&mut *c).await?;
    let count = rows.len();
    for row in rows {
        expire(c, &Order::read(row), at).await?;
    }
    Ok(count)
}

/// A spot transaction can reuse an expired hold even while a perpetual market
/// is clearing. Never advance the perpetual clock on behalf of that transaction.
pub async fn settle_spot_batch(c: &mut SqliteConnection, uid: &str) -> Result<bool> {
    Ok(sweep(c, Some(uid), now_ms(), true).await? > 0)
}

pub async fn settle_owner_batch(c: &mut SqliteConnection, uid: &str) -> Result<bool> {
    let at = now_ms();
    let due:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM order_deadlines WHERE owner=?1 AND active=1 AND good_till_ms<=?2) OR EXISTS(SELECT 1 FROM perp_conditional_orders WHERE uid=?1 AND state IN ('armed','queued') AND deadline<=?2)")
        .bind(uid).bind(at).fetch_one(&mut *c).await?;
    if due {
        crate::perp_funding::advance(c, at).await?;
        sweep(c, Some(uid), at, false).await?;
        crate::perp_conditions::expire(c, Some(uid), at).await?;
    }
    Ok(due)
}

pub async fn tick(app: &App) -> Result<usize> {
    let at = now_ms();
    let due: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM order_deadlines WHERE active=1 AND good_till_ms<=?1) OR EXISTS(SELECT 1 FROM perp_conditional_orders WHERE state IN ('armed','queued') AND deadline<=?1)",
    )
    .bind(at)
    .fetch_one(&app.db)
    .await?;
    if !due {
        return Ok(0);
    }
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    if super::clearing::funding_barrier(&mut tx, now_ms())
        .await?
        .is_some()
    {
        let count = sweep(&mut tx, None, now_ms(), true).await?;
        tx.commit().await?;
        return Ok(count);
    }
    crate::perp_funding::advance(&mut tx, now_ms()).await?;
    let count = sweep(&mut tx, None, now_ms(), false).await?
        + crate::perp_conditions::expire(&mut tx, None, now_ms()).await?;
    tx.commit().await?;
    Ok(count)
}

pub async fn worker(app: App) {
    loop {
        match tick(&app).await {
            Ok(n) if n >= BATCH as usize => {
                tokio::task::yield_now().await;
                continue;
            }
            Err(e) => eprintln!("限价单到期处理: {}", e.1),
            _ => {}
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

pub async fn audit(path: &Path) -> Result<()> {
    let db =
        sqlx::SqlitePool::connect_with(SqliteConnectOptions::new().filename(path).read_only(true))
            .await?;
    let mut tx = db.begin().await?;
    let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='perp_conditional_orders' AND type='table')").fetch_one(&mut *tx).await?;
    let conditional = if exists {
        "UNION ALL SELECT uid,child,deadline FROM perp_conditional_orders WHERE state='triggered' AND deadline IS NOT NULL"
    } else {
        ""
    };
    let sql=format!("WITH accepted AS MATERIALIZED (
     SELECT uid,json_extract(result,'$.id') order_id,json_extract(result,'$.goodTillDate') cutoff
     FROM commands WHERE json_valid(result) AND json_extract(result,'$.timeInForce')='GTD'
       AND (json_type(result,'$.revision') IS NULL OR json_extract(result,'$.method')='replace')
    {conditional}), expiry_moves AS MATERIALIZED (
       SELECT ref,reason,uid,wallet,asset,free_delta,held_delta FROM movements WHERE reason='合约限价委托按时到期'
       UNION ALL SELECT ref,reason,uid,wallet,asset,free_delta,held_delta FROM movements WHERE reason='现货限价委托按时到期'
    ) SELECT
     (SELECT count(*) FROM order_deadlines) terms,
     (SELECT count(*) FROM order_deadlines WHERE expired_ms IS NOT NULL) expirations,
     (SELECT count(*) FROM order_deadlines d LEFT JOIN orders o ON o.id=d.order_id WHERE o.id IS NULL OR
       d.owner<>o.uid OR NOT ((o.venue='perp' AND o.wallet='futures') OR
         (o.venue='spot' AND o.intent='open' AND o.wallet IN ('spot','margin:'||o.symbol))) OR o.kind<>'limit' OR o.time_in_force<>'GTC' OR
       d.active<>(o.state='open') OR (d.expired_ms IS NOT NULL)<>(o.state='expired') OR
       (d.expired_ms IS NOT NULL AND (o.reserve<>0 OR o.remaining<>d.expired_quantity OR d.expired_ms<d.good_till_ms OR
         (o.venue='spot' AND (d.released<=0 OR o.borrow_reserve<>0 OR (o.side='sell' AND d.released<>o.remaining))) OR
         (o.intent='close' AND d.released<>0) OR
         (SELECT COUNT(*) FROM expiry_moves m WHERE m.ref=d.order_id)<>(d.released>0) OR
         (d.released>0 AND NOT EXISTS(SELECT 1 FROM expiry_moves m WHERE m.ref=d.order_id
           AND m.reason=CASE o.venue WHEN 'spot' THEN '现货限价委托按时到期' ELSE '合约限价委托按时到期' END
           AND m.uid=d.owner AND m.wallet=o.wallet AND m.asset=CASE WHEN o.venue='spot' AND o.side='sell' THEN o.symbol ELSE 'USDT' END
           AND m.free_delta=d.released AND m.held_delta=-d.released)))) OR
        EXISTS(SELECT 1 FROM fills f WHERE f.buy=d.order_id AND f.created*1000+COALESCE(f.subsecond_ms,0)>=d.good_till_ms) OR
        EXISTS(SELECT 1 FROM fills f WHERE f.sell=d.order_id AND f.created*1000+COALESCE(f.subsecond_ms,0)>=d.good_till_ms) OR
        EXISTS(SELECT 1 FROM prevented_matches p WHERE (p.maker=d.order_id OR p.taker=d.order_id) AND p.created_ms>=d.good_till_ms) OR
        (SELECT count(*) FROM accepted a WHERE a.uid=d.owner AND a.order_id=d.order_id AND a.cutoff=d.good_till_ms)<>1)
     + (SELECT count(*) FROM accepted a WHERE NOT EXISTS(SELECT 1 FROM order_deadlines d WHERE d.order_id=a.order_id AND d.owner=a.uid AND d.good_till_ms=a.cutoff))
     + (SELECT count(*) FROM order_amendments a LEFT JOIN order_deadlines old ON old.order_id=a.original
          LEFT JOIN order_deadlines next ON next.order_id=a.result_order WHERE a.venue='spot' AND
          (old.good_till_ms IS NOT next.good_till_ms OR a.created_ms>=old.good_till_ms))
     + (SELECT count(*) FROM expiry_moves m WHERE NOT EXISTS(
        SELECT 1 FROM order_deadlines d WHERE d.order_id=m.ref AND d.expired_ms IS NOT NULL)) mismatches");
    let rows = sqlx::query(&sql).fetch_one(&mut *tx).await?;
    let mut errors: i64 = rows.get("mismatches");
    let installed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='spot_deadline_releases')").fetch_one(&mut *tx).await?;
    if installed {
        errors += sqlx::query_scalar::<_, i64>(include_str!("spot_deadline_audit.sql"))
            .fetch_one(&mut *tx)
            .await?;
    } else {
        let marker: i64 = sqlx::query_scalar("PRAGMA application_id")
            .fetch_one(&mut *tx)
            .await?;
        ensure(
            marker & crate::ledger::SPOT_DEADLINES == 0,
            "现货定时到期凭证表缺失",
        )?;
        errors+=sqlx::query_scalar::<_,i64>("SELECT COUNT(*) FROM order_deadlines d JOIN orders o ON o.id=d.order_id WHERE o.venue='spot'").fetch_one(&mut *tx).await?;
    }
    println!(
        "{}",
        serde_json::json!({"orders":rows.get::<i64,_>("terms"),"expirations":rows.get::<i64,_>("expirations"),"mismatches":errors})
    );
    ensure(errors == 0, "GTD 到期凭证、成交时间或资金流水不一致")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cutoff_is_validated_after_truncation_and_an_amendment_keeps_its_last_second() {
        let now = 1_700_000_000_359;
        let end = (now / 1_000 + 601) * 1_000;
        let input = json!({"timeInForce":"GTD","goodTillDate":end+999});
        assert_eq!(term(&input, false, now).unwrap(), Some(end));
        assert!(term(&input, false, end - 600_000).is_err());
        assert_eq!(term(&input, true, end - 1).unwrap(), Some(end));
        assert!(term(&input, true, end).is_err());
        assert!(term(&json!({"timeInForce":"FOK","goodTillDate":end}), false, now).is_err());
    }
}
