use super::*;
use crate::native_deposits;
use std::time::Duration;
use tron_finality::{Observation, Transaction};

// An older receipt may not have recorded a block ID. Never invent that ID or
// replay a wallet credit. Verify every original log against the solid transaction.
async fn conflict(
    c: &mut SqliteConnection,
    txid: &str,
    height: i64,
    seen: &str,
    reason: &str,
) -> Result<()> {
    let changed = sqlx::query(
        "UPDATE tron_deposit_rechecks SET conflict=1,retry_at=?,checked_at=?,reason=? WHERE txid=?",
    )
    .bind(now() + 45)
    .bind(now())
    .bind(reason)
    .bind(txid)
    .execute(&mut *c)
    .await?;
    if changed.rows_affected() == 0 {
        return Ok(());
    }
    let scope = format!("TRC20-HISTORY:{txid}");
    sqlx::query("INSERT INTO native_chain_holds(network,height,expected,observed,detected) VALUES(?,?,?,?,?)
        ON CONFLICT(network) DO UPDATE SET observed=excluded.observed")
        .bind(&scope).bind(height).bind(txid).bind(seen).bind(now()).execute(&mut *c).await?;
    sqlx::query("INSERT INTO native_account_holds(network,uid,height)
        SELECT ?,uid,MIN(height) FROM deposits WHERE network='TRC20' AND txid=? GROUP BY uid ON CONFLICT DO NOTHING")
        .bind(&scope).bind(txid).execute(&mut *c).await?;
    native_deposits::freeze_owners(c, &scope).await
}

fn matches(row: &sqlx::sqlite::SqliteRow, proof: &Transaction, contract: &str) -> Result<bool> {
    let index: i64 = row.get("idx");
    let block_matches = row.get::<i64, _>("height") == proof.height
        && row
            .get::<Option<i64>, _>("proof_height")
            .is_none_or(|v| v == proof.height)
        && row
            .get::<Option<i64>, _>("block_time")
            .is_none_or(|v| v == proof.time)
        && row
            .get::<Option<&str>, _>("block_hash")
            .is_none_or(|v| v == proof.hash);
    let Some(log) = usize::try_from(index).ok().and_then(|i| proof.logs.get(i)) else {
        return Ok(false);
    };
    let address = tron_hex(row.get("address"))?;
    let events = token_logs(&Value::Array(vec![log.clone()]), &address, contract, false)?;
    Ok(block_matches
        && row.get::<&str, _>("asset") == "USDT"
        && events
            .first()
            .is_some_and(|e| e.qty == row.get::<i64, _>("amount")))
}

const SAVED_EVENTS: &str = "SELECT d.address,d.idx,d.asset,d.amount,d.height,p.height proof_height,p.block_time,p.block_hash
    FROM deposits d LEFT JOIN tron_token_proofs p ON p.txid=d.txid AND p.idx=d.idx
    WHERE d.network='TRC20' AND d.txid=? ORDER BY d.idx";

pub(super) async fn check_recorded(
    app: &App,
    txid: &str,
    proof: Option<&Transaction>,
) -> Result<()> {
    let rows = sqlx::query(SAVED_EVENTS)
        .bind(txid)
        .fetch_all(&app.db)
        .await?;
    if rows.is_empty() {
        return Ok(());
    }
    if let Some(proof) = proof {
        let contract = tron_hex(&app.chains.tron_policy.token)?;
        let mut agree = true;
        for row in &rows {
            if !matches(row, proof, &contract)? {
                agree = false;
                break;
            }
        }
        if agree {
            return Ok(());
        }
    }
    sqlx::query("INSERT INTO tron_deposit_rechecks(txid) VALUES(?) ON CONFLICT(txid) DO NOTHING")
        .bind(txid)
        .execute(&app.writer)
        .await?;
    recheck(app, txid).await
}

pub(super) async fn recheck(app: &App, txid: &str) -> Result<()> {
    let prior: Option<i64> = sqlx::query_scalar(
        "SELECT MIN(d.height) FROM tron_deposit_rechecks q JOIN deposits d
        ON d.network='TRC20' AND d.txid=q.txid WHERE q.txid=? GROUP BY q.txid",
    )
    .bind(txid)
    .fetch_optional(&app.db)
    .await?;
    let Some(height) = prior else {
        return Ok(());
    };
    let proof = match tron_finality::observe(app, txid, Some(height)).await? {
        Observation::Confirmed(v) => v,
        Observation::Disagrees { hash, reason } => {
            let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
            conflict(&mut tx, txid, height, &hash, reason).await?;
            tx.commit().await?;
            return Err(unavailable(reason));
        }
    };
    let contract = tron_hex(&app.chains.tron_policy.token)?;
    let mut tx = native_deposits::anchored_writer(app, "TRC20", height, &proof.hash).await?;
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM tron_deposit_rechecks WHERE txid=?)",
    )
    .bind(txid)
    .fetch_one(&mut *tx)
    .await?
    {
        return Ok(());
    }
    let rows = sqlx::query(SAVED_EVENTS)
        .bind(txid)
        .fetch_all(&mut *tx)
        .await?;
    for row in &rows {
        if !matches(row, &proof, &contract)? {
            conflict(
                &mut tx,
                txid,
                height,
                &proof.hash,
                "历史区块、收款地址或日志金额与原入账凭证不符",
            )
            .await?;
            tx.commit().await?;
            return Err(unavailable(
                "TRON 历史充值与固化区块或转账事件不一致，已进入复核",
            ));
        }
    }
    let fork: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM native_chain_holds WHERE network='TRC20')")
            .fetch_one(&mut *tx)
            .await?;
    ensure(!fork, "TRON 已入账区块正在复核")?;
    sqlx::query("INSERT INTO tron_credited_blocks VALUES(?,?) ON CONFLICT(height) DO NOTHING")
        .bind(height)
        .bind(&proof.hash)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO tron_token_proofs(txid,idx,height,block_time,block_hash,verified_address,verified_amount)
        SELECT txid,idx,height,?,?,address,amount FROM deposits WHERE network='TRC20' AND txid=?
        ON CONFLICT(txid,idx) DO UPDATE SET block_hash=excluded.block_hash,verified_address=excluded.verified_address,verified_amount=excluded.verified_amount")
        .bind(proof.time).bind(&proof.hash).bind(txid).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM tron_deposit_rechecks WHERE txid=?")
        .bind(txid)
        .execute(&mut *tx)
        .await?;
    let removed = sqlx::query("DELETE FROM native_chain_holds WHERE network=?")
        .bind(format!("TRC20-HISTORY:{txid}"))
        .execute(&mut *tx)
        .await?;
    if removed.rows_affected() > 0 {
        native_deposits::restore_guards(&mut tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn batch(app: &App) -> Result<bool> {
    let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tron_credited_blocks) OR EXISTS(SELECT 1 FROM tron_deposit_rechecks)")
        .fetch_one(&app.db).await?;
    if !active {
        return Ok(false);
    }
    network(app, "TRC20").await?;
    if !crate::native_scan::check_anchor(app, "TRC20").await? {
        return Ok(false);
    }
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT txid FROM tron_deposit_rechecks WHERE retry_at<=? ORDER BY retry_at,txid LIMIT 8",
    )
    .bind(now())
    .fetch_all(&app.db)
    .await?;
    for id in &ids {
        if let Err(e) = recheck(app, id).await {
            sqlx::query("UPDATE tron_deposit_rechecks SET retry_at=MAX(retry_at,?),checked_at=?,reason=CASE WHEN conflict=0 THEN ? ELSE reason END WHERE txid=?")
                .bind(now() + 45).bind(now()).bind(&e.1)
                .bind(id)
                .execute(&app.writer)
                .await?;
            eprintln!("TRON 充值历史复核：{}", e.1);
        }
    }
    Ok(ids.len() == 8)
}

pub(crate) async fn worker(app: App) {
    if !app.chains.enabled("TRC20") {
        return;
    }
    loop {
        let fast = match batch(&app).await {
            Ok(more) => more,
            Err(e) => {
                eprintln!("TRON 固化区块核验：{}", e.1);
                false
            }
        };
        tokio::time::sleep(Duration::from_secs(if fast { 1 } else { 10 })).await;
    }
}
