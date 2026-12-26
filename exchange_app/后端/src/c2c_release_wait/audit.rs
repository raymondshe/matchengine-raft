use super::*;
use futures_util::TryStreamExt;

pub async fn audit(
    c: &mut SqliteConnection,
    mut emit: impl FnMut(Value),
) -> Result<(i64, i64, i64)> {
    let n: i64 = sqlx::query_scalar(TABLES).fetch_one(&mut *c).await?;
    if n == 0 {
        let missing = has_history(c).await?;
        if missing {
            emit(json!({"checks":["release_followup_schema"]}));
        }
        return Ok((0, 0, i64::from(missing)));
    }
    ensure(n == 5, "C2C 核收历史缺失")?;
    let boundary: i64 =
        sqlx::query_scalar("SELECT after_event FROM c2c_release_epoch WHERE singleton=1")
            .fetch_one(&mut *c)
            .await?;
    let mut errors = 0i64;
    let mut rows=sqlx::query("SELECT 'release_interval' issue,w.order_id ref FROM c2c_release_periods w LEFT JOIN p2p_orders o ON o.id=w.order_id
        LEFT JOIN c2c_order_events e ON e.seq=w.opened LEFT JOIN c2c_order_events f ON f.seq=w.ended
        WHERE o.buyer IS NOT w.buyer OR o.seller IS NOT w.seller OR (w.ended IS NULL AND o.state IS NOT 'paid')
          OR (w.opened IS NOT NULL AND (e.state IS NOT 'paid' OR e.order_id IS NOT w.order_id OR (w.opened<=?1)<>w.migrated))
          OR (w.ended IS NOT NULL AND (f.order_id IS NOT w.order_id OR f.previous IS NOT 'paid' OR f.state='paid' OR w.ended<=COALESCE(w.opened,0)))
          OR w.ended IS NOT (SELECT seq FROM c2c_order_events WHERE order_id=w.order_id AND previous='paid' AND seq>COALESCE(w.opened,?1) ORDER BY seq LIMIT 1)
          OR (SELECT count(*) FROM c2c_release_notices n WHERE n.period=w.seq AND n.event<>'remind')<>1-w.migrated
        UNION ALL SELECT 'release_interval_missing',e.order_id FROM c2c_order_events e WHERE e.state='paid' AND e.seq>?1 AND NOT EXISTS(SELECT 1 FROM c2c_release_periods w WHERE w.opened=e.seq)
        UNION ALL SELECT 'release_queue_missing',o.id FROM p2p_orders o WHERE o.state='paid' AND NOT EXISTS(SELECT 1 FROM c2c_release_periods w WHERE w.order_id=o.id AND w.ended IS NULL)
        UNION ALL SELECT 'release_notice',n.order_id FROM c2c_release_notices n LEFT JOIN c2c_release_periods w ON w.seq=n.period
         LEFT JOIN c2c_order_events e ON e.seq=w.opened LEFT JOIN c2c_release_notices p ON p.seq=n.previous LEFT JOIN c2c_order_events f ON f.seq=w.ended
         LEFT JOIN c2c_operations x ON x.uid=n.actor AND x.nonce=n.nonce LEFT JOIN commands k ON k.uid=n.actor AND k.nonce=n.nonce
         WHERE n.recipient IS NOT w.seller OR n.order_id IS NOT w.order_id OR (w.ended IS NOT NULL AND n.state IN('queued','sending'))
          OR (n.state='sent')<>(n.delivered_ms IS NOT NULL) OR (n.state='sent')<>(n.transport IS NOT NULL) OR (n.state='sent' AND (n.attempts<1 OR n.transport NOT IN('smtp','local-mailbox')))
          OR (n.event<>'remind' AND (w.migrated<>0 OR n.at_ms IS NOT e.at_ms OR n.event IS NOT CASE e.previous WHEN 'disputed' THEN 'resumed' ELSE 'paid' END))
          OR (n.event='remind' AND (n.actor IS NOT w.buyer OR n.at_ms<COALESCE(p.at_ms+?2,e.at_ms+?2,0) OR n.at_ms>f.at_ms
             OR n.previous IS NOT (SELECT seq FROM c2c_release_notices t WHERE t.period=n.period AND t.event='remind' AND t.seq<n.seq ORDER BY t.seq DESC LIMIT 1)
             OR x.action IS NOT 'release_remind' OR x.order_id IS NOT n.order_id OR x.status IS NOT 'posted' OR json_extract(k.result,'$.reminder') IS NOT CAST(n.seq AS TEXT)
             OR json_extract(k.result,'$.previousReminder') IS NOT CAST(COALESCE(n.previous,0) AS TEXT) OR json_extract(k.result,'$.period') IS NOT CAST(w.seq AS TEXT)
             OR json_extract(k.result,'$.atMs') IS NOT n.at_ms OR json_extract(k.result,'$.nextAtMs') IS NOT n.at_ms+?2))
        UNION ALL SELECT 'release_reminder_missing',x.order_id FROM c2c_operations x WHERE x.action='release_remind' AND x.status='posted'
         AND NOT EXISTS(SELECT 1 FROM c2c_release_notices n WHERE n.actor=x.uid AND n.nonce=x.nonce)").bind(boundary).bind(COOLDOWN).fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        errors += 1;
        emit(json!({"checks":[r.get::<&str,_>("issue")],"order":r.get::<&str,_>("ref")}));
    }
    drop(rows);
    let sql=format!("WITH expected AS ({TIMING_SOURCE}), daily AS (SELECT merchant,finished_ms/86400000 day,kind,COUNT(*) n,SUM(elapsed_ms) total FROM c2c_merchant_timings GROUP BY merchant,day,kind)
       SELECT t.order_id ref FROM c2c_merchant_timings t LEFT JOIN expected e ON e.order_id=t.order_id WHERE t.event IS NOT e.event OR t.merchant IS NOT e.merchant OR t.kind IS NOT e.kind OR t.elapsed_ms IS NOT e.elapsed_ms OR t.finished_ms IS NOT e.finished_ms
       UNION ALL SELECT e.order_id FROM expected e WHERE NOT EXISTS(SELECT 1 FROM c2c_merchant_timings t WHERE t.order_id=e.order_id)
       UNION ALL SELECT d.merchant FROM c2c_timing_days d LEFT JOIN daily x USING(merchant,day,kind) WHERE d.samples IS NOT x.n OR d.total_ms IS NOT x.total
       UNION ALL SELECT x.merchant FROM daily x LEFT JOIN c2c_timing_days d USING(merchant,day,kind) WHERE d.merchant IS NULL");
    let mut rows = sqlx::query(&sql).fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        errors += 1;
        emit(json!({"checks":["merchant_trade_timing"],"reference":r.get::<&str,_>("ref")}));
    }
    drop(rows);
    let (pending,reminders):(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM c2c_release_periods WHERE ended IS NULL),(SELECT count(*) FROM c2c_release_notices WHERE event='remind')").fetch_one(c).await?;
    Ok((pending, reminders, errors))
}
