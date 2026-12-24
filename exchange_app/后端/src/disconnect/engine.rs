use super::*;
use std::time::Duration;

const NEXT: &str = "SELECT g.* FROM disconnect_guards g WHERE g.state='armed' AND g.seq>?1 AND
 (g.deadline_ms<=?2 OR NOT EXISTS(SELECT 1 FROM disconnect_orders i JOIN orders o ON o.id=i.order_id
 WHERE i.guard=g.id AND o.state='open')) ORDER BY g.seq LIMIT 1";

pub(super) async fn finish(
    c: &mut SqliteConnection,
    g: &SqliteRow,
    at: i64,
    stop: Option<&str>,
) -> Result<()> {
    let gid = g.get::<&str, _>("id");
    let owner = g.get::<&str, _>("uid");
    let due = g.get::<i64, _>("deadline_ms");
    let rows = sqlx::query(
        "SELECT o.*,d.good_till_ms FROM disconnect_orders m JOIN orders o ON o.id=m.order_id
      LEFT JOIN order_deadlines d ON d.order_id=o.id WHERE m.guard=? AND o.uid=? ORDER BY m.pos",
    )
    .bind(gid)
    .bind(owner)
    .fetch_all(&mut *c)
    .await?;
    ensure(
        rows.len() as i64 == g.get::<i64, _>("size"),
        "断线保护委托数量不符",
    )?;
    let mut cancelled = 0i64;
    for r in rows {
        let oid = r.get::<String, _>("id");
        let mut status = r.get::<String, _>("state");
        let left: i64 = r.get("remaining");
        let filled = r.get::<i64, _>("quantity") - left - r.get::<i64, _>("stp_prevented");
        let held: i64 = r.get("reserve");
        let mut movement = None;
        let mut repayment = None;
        let mut applied = false;
        if stop.is_none() && status == "open" {
            ensure(at >= due, "断线保护尚未到期")?;
            if r.get::<Option<i64>, _>("good_till_ms")
                .is_some_and(|t| t <= due)
            {
                crate::trade::cancel(c, owner, &oid).await?;
                status = "expired".into();
            } else {
                let tip: i64 =
                    sqlx::query_scalar("SELECT COALESCE(MAX(seq),0) FROM margin_loan_events")
                        .fetch_one(&mut *c)
                        .await?;
                movement = crate::trade::disconnect_cancel(c, r).await?;
                status = "cancelled".into();
                applied = true;
                cancelled += 1;
                repayment=sqlx::query_as::<_,(String,i64)>("SELECT reference,amount FROM margin_loan_events
                  WHERE seq>? AND order_id=? AND uid=? AND source='cancel' AND action='repay' ORDER BY seq DESC LIMIT 1")
                  .bind(tip).bind(&oid).bind(owner).fetch_optional(&mut *c).await?;
            }
        }
        let (reference, repaid) = repayment.map(|(k, n)| (Some(k), n)).unwrap_or((None, 0));
        sqlx::query("INSERT INTO disconnect_results(guard,order_id,status,applied,released,remaining,filled,movement,repay,repaid) VALUES(?,?,?,?,?,?,?,?,?,?)")
          .bind(gid).bind(oid).bind(status).bind(applied).bind(if applied{held}else{0}).bind(left).bind(filled)
          .bind(movement).bind(reference).bind(repaid).execute(&mut *c).await?;
    }
    let state = if stop.is_some() {
        "stopped"
    } else if cancelled > 0 {
        "fired"
    } else {
        "finished"
    };
    ensure(sqlx::query("UPDATE disconnect_guards SET state=?,end_ms=?,stop_nonce=?,cancelled=? WHERE id=? AND state='armed'")
        .bind(state).bind(at).bind(stop).bind(cancelled).bind(gid).execute(&mut *c).await?.rows_affected()==1,"断线保护状态已更新")?;
    let action = if stop.is_some() {
        STOP.into()
    } else {
        format!("disconnect_{state}")
    };
    let marker = format!(
        "{}|{}|{due}|{at}|{cancelled}",
        g.get::<i64, _>("beat"),
        g.get::<i64, _>("seen_ms")
    );
    crate::core::audit(c, owner, &action, gid, &marker).await
}

async fn tick(a: &App, cursor: &mut i64) -> Result<bool> {
    if sqlx::query(NEXT)
        .bind(*cursor)
        .bind(now_ms())
        .fetch_optional(&a.db)
        .await?
        .is_none()
    {
        return Ok(false);
    }
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let at = now_ms();
    let Some(g) = sqlx::query(NEXT)
        .bind(*cursor)
        .bind(at)
        .fetch_optional(&mut *tx)
        .await?
    else {
        return Ok(false);
    };
    // Advance even on rollback so one failed account cannot block others.
    *cursor = g.get("seq");
    finish(&mut tx, &g, at, None).await?;
    tx.commit().await?;
    let terms: Value = serde_json::from_str(g.get("terms")).map_err(|_| bad("保护范围无法读取"))?;
    for o in terms["orders"].as_array().into_iter().flatten() {
        a.streams
            .wake(text(o, "market", 12)?, text(o, "symbol", 8)?);
    }
    Ok(true)
}

pub async fn worker(a: App) {
    let mut cursor = 0;
    loop {
        match tick(&a, &mut cursor).await {
            Ok(true) => {
                tokio::task::yield_now().await;
                continue;
            }
            Err(e) => eprintln!("断线保护结算延后重试 {}", e.1),
            _ => {
                cursor = 0;
            }
        }
        tokio::time::sleep(Duration::from_millis(350)).await;
    }
}
