use crate::core::*;
use sqlx::{Row, SqliteConnection};
use std::time::Duration;

const CHUNK: i64 = 128;

pub async fn pending(c: &mut SqliteConnection, owner: &str) -> Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_ad_cleanup WHERE owner=?)")
            .bind(owner)
            .fetch_one(c)
            .await?,
    )
}

async fn boundary(c: &mut SqliteConnection, owner: &str) -> Result<Option<i64>> {
    Ok(sqlx::query_scalar("SELECT seq FROM c2c_ad_editions WHERE owner=? AND state IN ('online','paused') ORDER BY seq LIMIT 1 OFFSET ?")
        .bind(owner).bind(CHUNK-1).fetch_optional(c).await?)
}

pub async fn restrict(c: &mut SqliteConnection, owner: &str, actor: Option<&str>) -> Result<()> {
    if boundary(c, owner).await?.is_none() && !pending(c, owner).await? {
        return close_batch(c, owner, actor, None, i64::MAX).await;
    }
    sqlx::query("INSERT INTO c2c_ad_cleanup(owner,actor,touched_ms) VALUES(?,?,?) ON CONFLICT(owner) DO NOTHING")
        .bind(owner).bind(actor).bind(now_ms()).execute(c).await?;
    Ok(())
}

pub async fn exit(c: &mut SqliteConnection, owner: &str, reference: &str) -> Result<()> {
    if boundary(c, owner).await?.is_none() {
        close_batch(c, owner, Some(owner), Some(reference), i64::MAX).await?;
        return crate::merchant_exits::settle(c, owner, reference).await;
    }
    sqlx::query("INSERT INTO c2c_ad_cleanup(owner,actor,touched_ms) VALUES(?1,?1,?2)")
        .bind(owner)
        .bind(now_ms())
        .execute(c)
        .await?;
    Ok(())
}

async fn advance(app: &App, owner: &str, expected_exit: Option<&str>) -> Result<bool> {
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let job = sqlx::query(
        "SELECT j.actor,x.id AS exit_id FROM c2c_ad_cleanup j
        LEFT JOIN c2c_merchant_exits x ON x.owner=j.owner AND x.state<>'done' WHERE j.owner=?",
    )
    .bind(owner)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(job) = job else { return Ok(false) };
    let exit_id: Option<&str> = job.get("exit_id");
    if expected_exit.is_some() && expected_exit != exit_id {
        return Ok(false);
    }
    let limit = boundary(&mut tx, owner).await?;
    close_batch(
        &mut tx,
        owner,
        job.get("actor"),
        exit_id,
        limit.unwrap_or(i64::MAX),
    )
    .await?;
    if limit.is_some() {
        sqlx::query("UPDATE c2c_ad_cleanup SET touched_ms=? WHERE owner=?")
            .bind(now_ms())
            .bind(owner)
            .execute(&mut *tx)
            .await?;
    } else {
        if let Some(reference) = exit_id {
            crate::merchant_exits::settle(&mut tx, owner, reference).await?;
        }
        sqlx::query("DELETE FROM c2c_ad_cleanup WHERE owner=?")
            .bind(owner)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(limit.is_some())
}

pub async fn finish(app: &App, owner: &str) -> Result<()> {
    let queued = pending(&mut *app.db.acquire().await?, owner).await?;
    if queued {
        while advance(app, owner, None).await? {
            tokio::task::yield_now().await;
        }
    }
    Ok(())
}
pub async fn finish_exit(app: &App, owner: &str, reference: &str) -> Result<()> {
    while advance(app, owner, Some(reference)).await? {
        tokio::task::yield_now().await;
    }
    Ok(())
}

async fn next_job(app: &App) -> Result<bool> {
    let next: Option<(String, bool)> = sqlx::query_as(
        "WITH job AS (
            SELECT owner,touched_ms AS due FROM c2c_ad_cleanup WHERE touched_ms<=?1
            ORDER BY touched_ms,owner LIMIT 1
         ), refund AS (
            SELECT x.owner,x.earliest_ms AS due FROM c2c_merchant_exits x
            WHERE x.state='held' AND x.hold='window' AND x.earliest_ms<=?1
              AND NOT EXISTS(SELECT 1 FROM c2c_ad_cleanup j WHERE j.owner=x.owner)
            ORDER BY x.earliest_ms,x.owner LIMIT 1
         )
         SELECT owner,scheduled FROM (
            SELECT owner,due,0 AS scheduled FROM job UNION ALL SELECT owner,due,1 FROM refund
         ) ORDER BY due,owner LIMIT 1",
    )
    .bind(now_ms())
    .fetch_optional(&app.db)
    .await?;
    if let Some((owner, scheduled)) = next {
        if scheduled {
            sqlx::query("INSERT INTO c2c_ad_cleanup(owner,actor,touched_ms)
                SELECT owner,owner,earliest_ms FROM c2c_merchant_exits WHERE owner=? AND state='held' AND hold='window' AND earliest_ms<=?
                ON CONFLICT(owner) DO NOTHING").bind(&owner).bind(now_ms()).execute(&app.writer).await?;
        }
        if let Err(error) = advance(app, &owner, None).await {
            sqlx::query("UPDATE c2c_ad_cleanup SET touched_ms=? WHERE owner=?")
                .bind(now_ms() + 1000)
                .bind(&owner)
                .execute(&app.writer)
                .await?;
            eprintln!("C2C 广告下架清算: {}", error.1);
        }
        return Ok(true);
    }
    Ok(false)
}

pub async fn worker(app: App) {
    loop {
        let delay = match next_job(&app).await {
            Ok(true) => 2,
            Ok(false) => 400,
            Err(e) => {
                eprintln!("C2C 广告下架清算: {}", e.1);
                1000
            }
        };
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
}

async fn close_batch(
    c: &mut SqliteConnection,
    owner: &str,
    actor: Option<&str>,
    exit_id: Option<&str>,
    through: i64,
) -> Result<()> {
    let batch = id();
    let at = now_ms();
    let action = if exit_id.is_some() {
        "exit"
    } else {
        "restriction"
    };
    // Every funded sell ad in this batch has its own release. Orders keep their escrow.
    sqlx::query("INSERT INTO c2c_ad_changes(listing,revision,ad,action,actor,previous_state,state,before_qty,quantity,
        price,minimum,maximum,minutes,hold_delta,ref,at_ms)
        SELECT e.listing,1,e.ad,'legacy',NULL,e.state,e.state,
          CASE e.state WHEN 'paused' THEN e.planned ELSE a.remaining END,CASE e.state WHEN 'paused' THEN e.planned ELSE a.remaining END,
          a.price,a.minimum,a.maximum,e.minutes,0,'legacy:'||e.listing,?2
        FROM c2c_ad_editions e JOIN ads a ON a.id=e.ad WHERE e.owner=?1 AND e.state IN ('online','paused') AND e.revision=1 AND e.seq<=?3
        AND NOT EXISTS(SELECT 1 FROM c2c_ad_changes v WHERE v.listing=e.listing AND v.revision=1)")
        .bind(owner).bind(at).bind(through).execute(&mut *c).await?;
    let posts=sqlx::query("INSERT INTO c2c_ad_changes(listing,revision,ad,action,actor,previous_state,state,before_qty,quantity,
        price,minimum,maximum,minutes,hold_delta,ref,batch,at_ms)
        SELECT e.listing,e.revision+1,e.ad,?2,?3,e.state,'closed',CASE e.state WHEN 'paused' THEN e.planned ELSE a.remaining END,0,
          a.price,a.minimum,a.maximum,e.minutes,CASE WHEN e.state='online' AND a.side='sell' THEN -a.remaining ELSE 0 END,?4||'/'||e.ad,?4,?5
        FROM c2c_ad_editions e JOIN ads a ON a.id=e.ad WHERE e.owner=?1 AND e.state IN ('online','paused') AND e.seq<=?6")
        .bind(owner).bind(action).bind(actor).bind(&batch).bind(at).bind(through).execute(&mut *c).await?;
    if posts.rows_affected() == 0 {
        return Ok(());
    }
    let total: i64 =
        sqlx::query_scalar("SELECT COALESCE(SUM(-hold_delta),0) FROM c2c_ad_changes WHERE batch=?")
            .bind(&batch)
            .fetch_one(&mut *c)
            .await?;
    if total > 0 {
        let (free, held) = balance(c, owner, "funding", "USDT").await?;
        let new_free = free
            .checked_add(total)
            .ok_or_else(|| bad("解冻后余额超出范围"))?;
        ensure(held >= total, "广告库存与实际冻结额不符")?;
        let updated=sqlx::query("UPDATE wallets SET free=?,held=? WHERE uid=? AND wallet='funding' AND asset='USDT' AND free=? AND held=?")
            .bind(new_free).bind(held-total).bind(owner).bind(free).bind(held).execute(&mut *c).await?;
        ensure(updated.rows_affected() == 1, "广告解冻账户状态已变化")?;
        sqlx::query("WITH refunds AS (SELECT ad,ref,-hold_delta qty,SUM(-hold_delta) OVER(ORDER BY ad ROWS UNBOUNDED PRECEDING) running
            FROM c2c_ad_changes WHERE batch=?1 AND hold_delta<0)
            INSERT INTO movements(ref,uid,wallet,asset,free_delta,held_delta,free_after,held_after,reason,created)
            SELECT ref,?2,'funding','USDT',qty,-qty,?3+running,?4-running,'广告下架解冻',?5 FROM refunds ORDER BY ad")
            .bind(&batch).bind(owner).bind(free).bind(held).bind(at/1000).execute(&mut *c).await?;
    }
    sqlx::query("UPDATE ads SET active=0,remaining=0 WHERE id IN (SELECT ad FROM c2c_ad_editions WHERE owner=? AND state='online' AND seq<=?)")
        .bind(owner).bind(through).execute(&mut *c).await?;
    sqlx::query("UPDATE c2c_ad_editions SET state='closed',revision=revision+1,planned=0 WHERE owner=? AND state IN ('online','paused') AND seq<=?")
        .bind(owner).bind(through).execute(&mut *c).await?;
    if let Some(reference) = exit_id {
        sqlx::query("INSERT INTO c2c_exit_batches(batch,exit_id) VALUES(?,?)")
            .bind(&batch)
            .bind(reference)
            .execute(&mut *c)
            .await?;
        let updated=sqlx::query("UPDATE c2c_merchant_exits SET closed_ads=closed_ads+?,inventory=inventory+? WHERE id=? AND owner=? AND state='closing'")
            .bind(posts.rows_affected() as i64).bind(total).bind(reference).bind(owner).execute(c).await?;
        ensure(updated.rows_affected() == 1, "广告退回与退保单不符")?;
    }
    Ok(())
}
