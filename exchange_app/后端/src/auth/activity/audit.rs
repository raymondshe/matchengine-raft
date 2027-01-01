use super::*;
use sqlx::{Connection, sqlite::SqliteConnectOptions};

pub async fn inspect(c: &mut SqliteConnection) -> Result<Value> {
    let present: bool = sqlx::query_scalar(EPOCH).fetch_one(&mut *c).await?;
    let objects: i64 = sqlx::query_scalar(OBJECTS).fetch_one(&mut *c).await?;
    if !present || objects != 17 {
        let audit_table: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='device_audit')",
        )
        .fetch_one(&mut *c)
        .await?;
        let seen = audit_table
            && sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM device_audit WHERE action='device_declined')",
            )
            .fetch_one(&mut *c)
            .await?;
        let historical = !present && objects == 0 && !seen;
        return Ok(
            json!({"historical":historical,"activities":0,"requests":0,"declined":0,"notices":0,"sent":0,"queued":0,"mismatches":i64::from(!historical)}),
        );
    }
    let epoch =
        sqlx::query_scalar::<_, i64>("SELECT through_event FROM device_activity_epoch WHERE id=1")
            .fetch_optional(&mut *c)
            .await?;
    let Some(epoch) = epoch else {
        return Ok(json!({"historical":false,"mismatches":1,"issue":"missing_epoch"}));
    };
    let r=sqlx::query("SELECT (SELECT count(*) FROM device_event_context) activities,
        (SELECT count(*) FROM device_login_requests) requests,(SELECT count(*) FROM device_audit WHERE action='device_declined') declined,
        (SELECT count(*) FROM device_change_mail) notices,(SELECT count(*) FROM device_change_mail WHERE state='sent') sent,
        (SELECT count(*) FROM device_audit a WHERE a.seq>?1 AND a.action IN (SELECT action FROM device_notifiable_actions)
          AND NOT EXISTS(SELECT 1 FROM device_change_mail n WHERE n.seq=a.seq)) missing_mail,
        (SELECT count(*) FROM device_change_mail n LEFT JOIN device_audit a ON a.seq=n.seq
          WHERE a.seq IS NULL OR a.seq<=?1 OR a.action NOT IN (SELECT action FROM device_notifiable_actions)
          OR n.email='' OR n.mail_id NOT GLOB 'device-event-*' OR
          (n.state='sent' AND (n.transport NOT IN ('smtp','local-mailbox') OR n.delivered_ms<n.created_ms OR n.attempts=0)) OR
          (n.state='sending' AND n.attempts=0)) mail_errors,
        (SELECT count(*) FROM device_audit a WHERE a.action='device_declined'
          AND NOT EXISTS (SELECT 1 FROM device_event_context x WHERE x.event=a.seq AND x.request_id IS NOT NULL)) missing_decisions,
        (SELECT count(*) FROM device_event_context x LEFT JOIN device_audit a ON a.seq=x.event
          WHERE a.seq IS NULL OR a.seq<=?1 OR (a.action IN ('device','device_declined'))<>(x.request_id IS NOT NULL)
          OR EXISTS(SELECT 1 FROM device_login_requests r JOIN email_challenges e ON e.id=r.challenge WHERE r.id=x.request_id
            AND (e.uid<>a.uid OR e.purpose<>'device' OR e.status<>'used' OR x.requested_ms<>e.created*1000 OR x.request_label IS NOT r.label OR x.request_ip IS NOT r.peer_ip))) decision_errors,
        (SELECT count(*) FROM device_login_requests r LEFT JOIN email_challenges e ON e.id=r.challenge WHERE e.id IS NULL OR e.purpose<>'device' OR e.uid IS NULL) wrong_requests,
        (SELECT count(*) FROM email_challenges e WHERE e.purpose='device' AND e.uid IS NOT NULL AND e.expires>?2 AND e.status IN ('sending','ready')
          AND NOT EXISTS(SELECT 1 FROM device_login_requests r WHERE r.challenge=e.id)) missing_requests")
        .bind(epoch).bind(now()).fetch_one(&mut *c).await?;
    let checks = [
        "missing_mail",
        "mail_errors",
        "missing_decisions",
        "decision_errors",
        "wrong_requests",
        "missing_requests",
    ];
    let mut totals: Vec<_> = checks
        .iter()
        .filter_map(|k| {
            let n = r.get::<i64, _>(*k);
            (n > 0).then_some(json!({"check":k,"count":n}))
        })
        .collect();
    let identity = crate::auth::mail_code::discrepancies(c).await?;
    if identity > 0 {
        totals.push(json!({"check":"mail_code_history","count":identity}));
    }
    let n = identity + checks.iter().map(|k| r.get::<i64, _>(*k)).sum::<i64>();
    let notices = r.get::<i64, _>("notices");
    let sent = r.get::<i64, _>("sent");
    Ok(
        json!({"historical":false,"activities":r.get::<i64,_>("activities"),"requests":r.get::<i64,_>("requests"),"declined":r.get::<i64,_>("declined"),
        "notices":notices,"sent":sent,"queued":notices-sent,"mismatches":n,"issues":totals}),
    )
}
pub async fn report(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    static GATE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let mut tx = app.db.begin().await?;
    user(&mut tx, &h).await?.admin()?;
    let _permit = GATE
        .try_acquire()
        .map_err(|_| unavailable("正在核对设备安全记录"))?;
    Ok(Json(inspect(&mut tx).await?))
}
pub async fn cli(path: &std::path::Path) -> Result<()> {
    let mut db =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path).read_only(true))
            .await?;
    let mut tx = db.begin().await?;
    let r = inspect(&mut tx).await?;
    println!("{r}");
    ensure(r["mismatches"] == 0, "设备安全活动与通知记录有差异")
}
