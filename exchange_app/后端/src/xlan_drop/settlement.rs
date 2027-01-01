use super::*;
use std::time::Duration;
const BATCH: usize = 16;

async fn prepare(a: &App, key: &str) -> Result<(Terms, Plan)> {
    let mut tx = a.db.begin().await?;
    let row=sqlx::query("SELECT d.*,k.result,k.fingerprint FROM xlan_drops d JOIN commands k ON k.uid=d.sponsor AND k.nonce=d.nonce WHERE d.id=?")
 .bind(key).fetch_one(&mut *tx).await?;
    let t = read_terms(row.get("terms"))?;
    let w = t.window()?;
    let receipt = ack(
        key,
        row.get("seq"),
        &t,
        row.get("created_ms"),
        row.get("debit"),
        row.get("reserve"),
    );
    let original = json!({"kind":POST,"terms":t,"stamp":row.get::<&str,_>("stamp")});
    ensure(
        t.owner == row.get::<&str, _>("sponsor")
            && t.asset == row.get::<&str, _>("asset")
            && w.budget == row.get::<i64, _>("budget")
            && receipt.to_string().as_str() == row.get::<&str, _>("result")
            && digest(original.to_string().as_bytes()) == row.get::<&str, _>("fingerprint"),
        "空投原授权或回执不符",
    )?;
    let plan = weights::read(&mut tx, w).await?;
    t.verify(w, &plan)?;
    Ok((t, plan))
}

async fn batch(a: &App, key: &str, t: &Terms, plan: &Plan) -> Result<bool> {
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let c = &mut *tx;
    let row=sqlx::query("SELECT d.*,(SELECT MAX(ordinal) FROM xlan_drop_receipts r WHERE r.campaign=d.id) AS last_ordinal
    FROM xlan_drops d WHERE d.id=?").bind(key).fetch_one(&mut *c).await?;
    if row.get::<Option<i64>, _>("completed_ms").is_some() {
        return Ok(false);
    }
    let done = row.get::<i64, _>("done");
    let mut paid = row.get::<i64, _>("paid");
    let start = usize::try_from(done).map_err(|_| bad("空投批次不符"))?;
    let budget = fixed(&t.budget)?;
    ensure(
        read_terms(row.get("terms"))? == *t
            && start < plan.rows.len()
            && paid == plan.rows[start].prefix
            && row.get::<Option<i64>, _>("last_ordinal").unwrap_or(0) == done
            && balance(c, &t.owner, VAULT, &t.asset).await? == (budget - paid, 0),
        "空投备付余额或已处理位置不符",
    )?;
    native_deposits::asset_available(c, &t.asset).await?;
    let end = (start + BATCH).min(plan.rows.len());
    let now = now_ms();
    ensure(now >= row.get("created_ms"), "等待空投时钟恢复")?;
    for (i, x) in plan.rows[start..end].iter().enumerate() {
        let reference = id();
        // This is an incoming credit. Existing account restrictions remain in place.
        let (debit, credit) = send(
            c,
            (&t.owner, VAULT),
            (&x.uid, "spot"),
            &t.asset,
            x.amount,
            &reference,
            REWARD,
        )
        .await?;
        sqlx::query("INSERT INTO xlan_drop_receipts(id,campaign,uid,ordinal,weight,opening,closing,changes,amount,created_ms,debit,credit)
     VALUES(?,?,?,?,?,?,?,?,?,?,?,?)")
   .bind(&reference).bind(key).bind(&x.uid).bind(done+i as i64+1).bind(x.weight.to_string()).bind(x.opening).bind(x.closing)
   .bind(x.changes).bind(x.amount).bind(now).bind(debit).bind(credit).execute(&mut *c).await?;
        paid += x.amount;
    }
    let complete = end == plan.rows.len();
    let (giveback, returned) = if complete {
        ensure(paid == plan.pay, "已发放空投与快照不符")?;
        let flow = send(
            c,
            (&t.owner, VAULT),
            (&t.owner, "funding"),
            &t.asset,
            budget - paid,
            key,
            REFUND,
        )
        .await?;
        audit(c, &t.owner, "xlan_drop_complete", key, &t.commitment).await?;
        flow
    } else {
        (None, None)
    };
    ensure(
        balance(c, &t.owner, VAULT, &t.asset).await?
            == (if complete { 0 } else { budget - paid }, 0),
        "空投备付余额不符",
    )?;
    sqlx::query(
        "UPDATE xlan_drops SET done=?, paid=?, completed_ms=?, giveback=?, returned=? WHERE id=?",
    )
    .bind(end as i64)
    .bind(paid)
    .bind(complete.then_some(now))
    .bind(giveback)
    .bind(returned)
    .bind(key)
    .execute(c)
    .await?;
    tx.commit().await?;
    Ok(!complete)
}

// All expensive reads use a snapshot without the writer lock. A second host
// can take the next slice independently. On failure other pools keep moving.
pub async fn worker(a: App) {
    let mut cache = std::collections::HashMap::new();
    loop {
        let list = sqlx::query_scalar::<_, String>(
            "SELECT id FROM xlan_drops WHERE completed_ms IS NULL ORDER BY seq",
        )
        .fetch_all(&a.db)
        .await;
        let mut pending = false;
        match list {
            Ok(keys) => {
                cache.retain(|k, _| keys.contains(k));
                for key in keys {
                    if !cache.contains_key(&key) {
                        match prepare(&a, &key).await {
                            Ok(v) => {
                                cache.insert(key.clone(), v);
                            }
                            Err(e) => {
                                eprintln!("空投快照待复核 {} {}", key, e.1);
                                continue;
                            }
                        }
                    }
                    let (t, plan) = &cache[&key];
                    match batch(&a, &key, t, plan).await {
                        Ok(more) => pending |= more,
                        Err(e) => {
                            eprintln!("空投结算待重试 {} {}", key, e.1);
                        }
                    }
                }
            }
            Err(_) => eprintln!("空投列表读取失败，将重试"),
        }
        tokio::time::sleep(Duration::from_millis(if pending { 75 } else { 1500 })).await;
    }
}
