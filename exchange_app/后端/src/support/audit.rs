use super::*;
use sqlx::{Connection, sqlite::SqliteConnectOptions};

pub async fn cli(path: &std::path::Path) -> Result<()> {
    let mut c = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(path)
            .read_only(true)
            .create_if_missing(false),
    )
    .await?;
    crate::trade::commissions::bnb::archive(&mut c).await?;
    let mut tx = c.begin().await?;
    let queue:i64=sqlx::query_scalar("SELECT COUNT(*) FROM tickets t LEFT JOIN support_inbox q ON q.ticket=t.id WHERE q.ticket IS NULL OR q.owner<>t.uid OR q.state<>t.state OR q.agent IS NOT t.agent").fetch_one(&mut *tx).await?;
    let history:i64=sqlx::query_scalar("SELECT COUNT(*) FROM support_queue_history h WHERE NOT EXISTS(SELECT 1 FROM support_inbox q WHERE q.seq=h.until_seq AND q.ticket=h.ticket AND q.owner=h.owner)
        AND NOT EXISTS(SELECT 1 FROM support_queue_history n WHERE n.seq=h.until_seq AND n.ticket=h.ticket AND n.owner=h.owner)").fetch_one(&mut *tx).await?;
    let positions:i64=sqlx::query_scalar("WITH expected AS (SELECT seq,ticket,sender,row_number() OVER(PARTITION BY ticket ORDER BY seq) p,row_number() OVER(PARTITION BY ticket,sender ORDER BY seq) s FROM messages)
        SELECT COUNT(*) FROM expected e LEFT JOIN support_message_positions a ON a.seq=e.seq WHERE a.seq IS NULL OR a.ticket<>e.ticket OR a.sender<>e.sender OR a.position<>e.p OR a.sender_position<>e.s").fetch_one(&mut *tx).await?;
    let unread:i64=sqlx::query_scalar("WITH expected AS (SELECT t.id ticket,t.uid owner,MAX(m.seq) s FROM tickets t JOIN messages m ON m.ticket=t.id AND m.sender<>t.uid LEFT JOIN reads r ON r.ticket=t.id AND r.uid=t.uid WHERE m.seq>COALESCE(r.seq,0) GROUP BY t.id),
        missing AS (SELECT * FROM expected EXCEPT SELECT ticket,owner,through_seq FROM support_owner_unread),extra AS (SELECT ticket,owner,through_seq FROM support_owner_unread EXCEPT SELECT * FROM expected)
        SELECT (SELECT count(*) FROM missing)+(SELECT count(*) FROM extra)").fetch_one(&mut *tx).await?;
    let seen:i64=sqlx::query_scalar("SELECT count(*) FROM support_seen s WHERE (s.customer_seq>0 AND NOT EXISTS(SELECT 1 FROM messages m WHERE m.seq=s.customer_seq AND m.ticket=s.ticket)) OR (s.staff_seq>0 AND NOT EXISTS(SELECT 1 FROM messages m WHERE m.seq=s.staff_seq AND m.ticket=s.ticket))").fetch_one(&mut *tx).await?;
    let cases = receipts::audit(&mut tx).await?;
    let deposits:i64=sqlx::query_scalar("WITH expected AS (SELECT uid,network,txid,idx FROM deposits UNION ALL SELECT uid,network,txid,idx FROM native_deposit_receipts WHERE amount=0),
        missing AS (SELECT * FROM expected EXCEPT SELECT owner,network,reference,entry FROM support_deposits), extra AS (SELECT owner,network,reference,entry FROM support_deposits EXCEPT SELECT * FROM expected)
        SELECT (SELECT count(*) FROM missing)+(SELECT count(*) FROM extra)").fetch_one(&mut *tx).await?;
    let mut orphans = 0i64;
    for table in [
        "support_inbox",
        "support_queue_history",
        "support_message_positions",
        "support_owner_unread",
        "support_seen",
        "support_cases",
        "support_deposits",
    ] {
        orphans += sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pragma_foreign_key_check(?)")
            .bind(table)
            .fetch_one(&mut *tx)
            .await?;
    }
    let photos = super::photos::differences(&mut tx).await?;
    let (ratings, callbacks, quality) = super::quality::differences(&mut tx).await?;
    let total =
        quality + photos + queue + history + positions + unread + seen + cases + deposits + orphans;
    println!(
        "{}",
        json!({"queue":queue,"queueHistory":history,"messages":positions,"unread":unread,"seen":seen,"cases":cases,"deposits":deposits,"photos":photos,"ratings":ratings,"callbacks":callbacks,"quality":quality,"orphanReferences":orphans,"mismatches":total})
    );
    ensure(total == 0, "客服会话和业务凭证存在差异")
}
