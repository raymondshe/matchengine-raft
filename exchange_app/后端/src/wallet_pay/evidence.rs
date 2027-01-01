use super::*;
const SCHEMA: &str = "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN('pay_requests','pay_receipts')";
const PRIOR: &str = "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='pay_check_receipt')
    OR EXISTS(SELECT 1 FROM audit WHERE action IN ('pay_request','wallet_pay','pay_cancel'))
    OR EXISTS(SELECT 1 FROM movements WHERE reason IN ('站内付款','站内收款'))";
const REFUND_SCHEMA: &str = "SELECT count(*) FROM sqlite_schema WHERE (type='table' AND name IN ('pay_refunds','pay_refund_closed')) OR (type='trigger' AND name IN ('pr_guard','pr_fence','pr_late','pr_0_update','pr_0_delete','pr_1_update','pr_1_delete'))";
const TRACES: &str =
    "SELECT EXISTS(SELECT 1 FROM audit WHERE action IN ('wallet_refund','refund_closed'))";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    if n != 2 {
        ensure(
            n == 0
                && !sqlx::query_scalar::<_, bool>(PRIOR)
                    .fetch_one(&mut *c)
                    .await?,
            "站内收付账本不完整，请恢复原账本",
        )?;
    }
    sqlx::raw_sql(include_str!("../../wallet_pay.sql"))
        .execute(&mut *c)
        .await?;
    if !has_refund_schema(c).await? {
        sqlx::raw_sql(include_str!("../../pay_refunds.sql"))
            .execute(c)
            .await?;
    }
    Ok(())
}

// A read-only audit may see a pre-upgrade archive. Only a completely absent
// schema without any refund audit events is a legitimate historical ledger.
pub(super) async fn has_refund_schema(c: &mut SqliteConnection) -> Result<bool> {
    let count: i64 = sqlx::query_scalar(REFUND_SCHEMA).fetch_one(&mut *c).await?;
    if count != 9 {
        ensure(
            count == 0
                && !sqlx::query_scalar::<_, bool>(TRACES)
                    .fetch_one(&mut *c)
                    .await?,
            "原单退款账本不完整，请恢复原账本",
        )?;
    }
    Ok(count == 9)
}

// Mail codes are purged after expiry. Keep the immutable device, policy, and
// challenge identity in the receipt and cross-check the challenge while retained.
pub fn ledger(db: &rusqlite::Connection) -> Result<(i64, i64, bool)> {
    let schema: i64 = db.query_row(REFUND_SCHEMA, [], |r| r.get(0))?;
    if schema != 9 && (schema != 0 || db.query_row(TRACES, [], |r| r.get::<_, bool>(0))?) {
        return Ok((0, 0, false));
    }
    let n: i64 = db.query_row(SCHEMA, [], |r| r.get(0))?;
    if n != 2 {
        return Ok((
            0,
            0,
            schema == 0 && n == 0 && !db.query_row(PRIOR, [], |r| r.get::<_, bool>(0))?,
        ));
    }
    let broken:bool=db.query_row("SELECT EXISTS(
        SELECT 1 FROM pay_receipts r LEFT JOIN pay_requests p ON p.id=r.id
        LEFT JOIN movements m ON m.seq=r.debit LEFT JOIN movements c ON c.seq=r.credit
        LEFT JOIN email_challenges e ON e.id=r.challenge
        LEFT JOIN withdrawal_book_changes v ON v.uid=r.sender AND v.revision=r.policy_revision
        WHERE p.recipient IS NOT r.recipient OR p.cancelled IS NOT NULL OR r.sender=r.recipient
          OR p.created>r.created OR r.created>=p.expires OR p.expires<>p.created+1800
          OR m.ref IS NOT r.id OR c.ref IS NOT r.id OR m.uid IS NOT r.sender OR c.uid IS NOT r.recipient
          OR m.wallet IS NOT 'funding' OR c.wallet IS NOT 'funding' OR m.asset IS NOT p.asset OR c.asset IS NOT p.asset
          OR m.free_delta IS NOT -p.amount OR c.free_delta IS NOT p.amount OR m.held_delta<>0 OR c.held_delta<>0
          OR m.reason IS NOT '站内付款' OR c.reason IS NOT '站内收款' OR m.created>r.created OR c.created>r.created
          OR length(r.challenge)<>36 OR (e.id IS NOT NULL AND (e.uid IS NOT r.sender OR e.generation<>r.generation
              OR e.status<>'used' OR e.purpose<>'wallet_pay' OR r.created<e.created OR r.created>=e.expires))
          OR (r.policy_revision>0 AND (v.uid IS NULL OR json_extract(v.result,'$.policy.enabled') IS NOT 0
              OR json_extract(v.result,'$.policy.holdUntil')>r.created)))
       OR EXISTS(SELECT 1 FROM movements m LEFT JOIN pay_receipts r ON r.id=m.ref
             WHERE m.reason IN ('站内付款','站内收款') AND (r.id IS NULL OR m.seq NOT IN(r.debit,r.credit)))
       OR EXISTS(SELECT 1 FROM audit a LEFT JOIN pay_receipts r ON r.id=a.target
             WHERE a.action='wallet_pay' AND a.actor IS NOT r.sender)
       OR (SELECT COUNT(*) FROM audit WHERE action='wallet_pay')<>(SELECT COUNT(*) FROM pay_receipts)",[],|r|r.get(0))?;
    let mut sql="SELECT p.id,p.recipient,p.asset,p.amount,p.expires,r.fingerprint FROM pay_receipts r JOIN pay_requests p ON p.id=r.id".to_string();
    if schema == 9 {
        sql.push_str(" WHERE NOT EXISTS(SELECT 1 FROM pay_refunds x WHERE x.id=r.id)")
    }
    let mut s = db.prepare(&sql)?;
    let mut rows = s.query([])?;
    let mut valid = !broken;
    let mut count = 0;
    while let Some(r) = rows.next()? {
        let q = Terms {
            id: r.get(0)?,
            recipient: r.get(1)?,
            asset: r.get(2)?,
            amount: fmt(r.get(3)?),
            expires: r.get(4)?,
        };
        valid &= q.fingerprint() == r.get::<_, String>(5)?;
        count += 1;
    }
    let mut refunds = 0;
    if schema == 9 {
        valid &= !db.query_row(include_str!("../../pay_refunds_audit.sql"), [], |r| {
            r.get::<_, bool>(0)
        })?;
        let mut stmt=db.prepare("SELECT x.original,r.sender,r.recipient,p.asset,o.amount,x.prior,p.amount,r.fingerprint
          FROM pay_refunds x JOIN pay_receipts r ON r.id=x.id JOIN pay_requests p ON p.id=x.id JOIN pay_requests o ON o.id=x.original")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let q = refund::Refund {
                original: r.get(0)?,
                sender: r.get(1)?,
                recipient: r.get(2)?,
                asset: r.get(3)?,
                total: fmt(r.get(4)?),
                prior: fmt(r.get(5)?),
                amount: fmt(r.get(6)?),
            };
            valid &= q.fingerprint() == r.get::<_, String>(7)?;
            refunds += 1;
        }
        let mut fences = std::collections::BTreeMap::new();
        let mut closed =
            db.prepare("SELECT uid,fingerprint,nonce,original FROM pay_refund_closed")?;
        let mut rows = closed.query([])?;
        while let Some(r) = rows.next()? {
            let nonce: String = r.get(2)?;
            *fences
                .entry((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    format!("{}|{}", r.get::<_, String>(3)?, digest(nonce.as_bytes())),
                ))
                .or_insert(0i64) += 1;
        }
        let mut logs =
            db.prepare("SELECT actor,target,reason FROM audit WHERE action='refund_closed'")?;
        let mut rows = logs.query([])?;
        while let Some(r) = rows.next()? {
            *fences.entry((r.get(0)?, r.get(1)?, r.get(2)?)).or_insert(0) -= 1;
        }
        valid &= fences.values().all(|v| *v == 0);
    }
    Ok((count + refunds, refunds, valid))
}
