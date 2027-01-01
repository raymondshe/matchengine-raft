// Verify the address decision at the instant funds were reserved, against its historical revision.
use super::*;
pub async fn verify(c: &mut SqliteConnection) -> Result<(i64, i64)> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='withdrawal_book_epoch')",
    )
    .fetch_one(&mut *c)
    .await?;
    if !exists {
        return Ok((0, 0));
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM withdrawal_book_receipts")
        .fetch_one(&mut *c)
        .await?;
    let issues:i64=sqlx::query_scalar("SELECT
        (SELECT count(*) FROM withdrawals w LEFT JOIN withdrawal_book_receipts j ON j.wid=w.id
          WHERE w.seq>(SELECT legacy_through FROM withdrawal_book_epoch WHERE singleton=1) AND w.state<>'verify' AND j.wid IS NULL)
        + (SELECT count(*) FROM withdrawal_book_receipts j JOIN withdrawals w ON w.id=j.wid
           LEFT JOIN withdrawal_email_receipts e ON e.wid=w.id
           LEFT JOIN withdrawal_book_changes p ON p.uid=j.uid AND p.revision=j.revision
           LEFT JOIN withdrawal_book_changes v ON v.uid=j.uid AND v.revision=(SELECT MAX(h.revision) FROM withdrawal_book_changes h WHERE h.uid=j.uid AND h.entry_id=j.entry AND h.revision<=j.revision)
           WHERE j.uid<>w.uid OR w.state='verify' OR e.wid IS NULL OR j.checked_at>e.verified_at
           OR (j.revision=0 AND (j.enabled OR j.lock_hours<>0)) OR (j.revision>0 AND (p.uid IS NULL OR
               json_extract(p.result,'$.policy.enabled') IS NOT j.enabled OR json_extract(p.result,'$.policy.lockHours') IS NOT j.lock_hours
               OR json_extract(p.result,'$.policy.holdUntil')>j.checked_at))
           OR (j.enabled AND (v.uid IS NULL OR json_extract(v.result,'$.entry.removed') IS NOT 0 OR
               json_extract(v.result,'$.entry.listedAt') IS NOT j.listed_at OR json_extract(v.result,'$.entry.address') IS NOT w.address
               OR json_extract(v.result,'$.entry.network') IS NOT w.network OR json_extract(v.result,'$.entry.label') IS NOT j.label
               OR json_extract(v.result,'$.entry.asset') IS NOT j.asset_scope OR j.asset_scope NOT IN ('*',w.asset)
               OR j.listed_at+j.lock_hours*3600>j.checked_at)))").fetch_one(&mut *c).await?;
    let current:i64=sqlx::query_scalar("SELECT
      (SELECT COUNT(*) FROM withdrawal_book_settings s LEFT JOIN withdrawal_book_changes h ON h.uid=s.uid AND h.revision=s.revision
       WHERE h.uid IS NULL OR s.revision<>(SELECT COUNT(*) FROM withdrawal_book_changes x WHERE x.uid=s.uid)
       OR s.enabled IS NOT json_extract(h.result,'$.policy.enabled') OR s.lock_hours IS NOT json_extract(h.result,'$.policy.lockHours')
       OR s.hold_until IS NOT json_extract(h.result,'$.policy.holdUntil'))
      +(SELECT COUNT(*) FROM withdrawal_book_changes h WHERE NOT EXISTS (SELECT 1 FROM withdrawal_book_settings s WHERE s.uid=h.uid)
       OR LENGTH(h.challenge)<>36 OR h.generation<=0
       OR EXISTS(SELECT 1 FROM email_challenges c WHERE c.id=h.challenge AND (c.uid IS NOT h.uid OR c.purpose<>'withdrawal_address' OR c.generation<>h.generation OR c.status<>'used'))
       OR json_extract(h.result,'$.owner') IS NOT h.uid OR json_extract(h.result,'$.operation') IS NOT h.nonce
       OR json_extract(h.result,'$.policy.revision') IS NOT h.revision
       OR (h.entry_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM withdrawal_book_entries e WHERE e.uid=h.uid AND e.id=h.entry_id)))
      +(SELECT COUNT(*) FROM withdrawal_book_entries e LEFT JOIN withdrawal_book_changes h ON h.uid=e.uid
       AND h.revision=(SELECT MAX(k.revision) FROM withdrawal_book_changes k WHERE k.uid=e.uid AND k.entry_id=e.id)
       WHERE h.uid IS NULL OR e.id IS NOT json_extract(h.result,'$.entry.id') OR e.address IS NOT json_extract(h.result,'$.entry.address')
       OR e.network IS NOT json_extract(h.result,'$.entry.network') OR e.asset IS NOT json_extract(h.result,'$.entry.asset')
       OR e.label IS NOT json_extract(h.result,'$.entry.label') OR e.listed_at IS NOT json_extract(h.result,'$.entry.listedAt')
       OR e.removed IS NOT json_extract(h.result,'$.entry.removed'))").fetch_one(c).await?;
    Ok((count, issues + current))
}
