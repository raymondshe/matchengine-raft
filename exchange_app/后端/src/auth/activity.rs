use super::*;
use axum::extract::Path;
use std::net::IpAddr;

const EPOCH: &str = "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='device_activity_epoch')";
const OBJECTS: &str = "SELECT count(*) FROM sqlite_schema WHERE name IN ('device_login_requests','device_event_context','device_change_mail','device_login_request_created','device_change_notice','device_notifiable_actions','device_change_mail_due','device_login_pending','device_mail_retain','device_context_retain','device_activity_retain_epoch','device_activity_keep_epoch','device_context_keep','device_mail_identity','device_mail_final','device_login_request_identity','device_audit_identity')";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let existing = sqlx::query_scalar::<_, bool>(EPOCH)
        .fetch_one(&mut *c)
        .await?;
    let tables:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN ('device_login_requests','device_event_context','device_change_mail')").fetch_one(&mut *c).await?;
    let retained:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM device_audit WHERE action='device_declined') OR EXISTS(SELECT 1 FROM sqlite_schema WHERE name='device_change_notice')").fetch_one(&mut *c).await?;
    if existing {
        let epoch: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM device_activity_epoch WHERE id=1)")
                .fetch_one(&mut *c)
                .await?;
        ensure(epoch, "设备安全记录起始位置缺失，请核对备份")?;
    }
    ensure(
        if existing {
            tables == 3
        } else {
            tables == 0 && !retained
        },
        "设备安全记录缺失，请核对备份",
    )?;
    sqlx::raw_sql(include_str!("../../device_activity.sql"))
        .execute(c)
        .await?;
    Ok(())
}
fn connection_ip(peer: SocketAddr) -> String {
    peer.ip().to_canonical().to_string()
}
pub(super) async fn identify_request(
    c: &mut SqliteConnection,
    id: &str,
    label: &str,
    peer: SocketAddr,
) -> Result<()> {
    let affected =
        sqlx::query("UPDATE device_login_requests SET label=?,peer_ip=? WHERE challenge=?")
            .bind(label)
            .bind(connection_ip(peer))
            .bind(id)
            .execute(c)
            .await?
            .rows_affected();
    ensure(affected == 1, "换机申请来源没有登记")
}

pub(super) struct Origin<'a> {
    peer: SocketAddr,
    installation: &'a str,
    challenge: Option<&'a str>,
}
impl<'a> Origin<'a> {
    pub(super) fn new(peer: SocketAddr, installation: &'a str) -> Self {
        Self {
            peer,
            installation,
            challenge: None,
        }
    }
    pub(super) fn for_request(mut self, challenge: &'a str) -> Self {
        self.challenge = Some(challenge);
        self
    }
}
pub(super) async fn record(
    c: &mut SqliteConnection,
    owner: &str,
    action: &str,
    label: &str,
    at: i64,
    origin: Origin<'_>,
) -> Result<i64> {
    let event: i64 = sqlx::query_scalar(
        "INSERT INTO device_audit(uid,action,label,at_ms) VALUES(?,?,?,?) RETURNING seq",
    )
    .bind(owner)
    .bind(action)
    .bind(label)
    .bind(at)
    .fetch_one(&mut *c)
    .await?;
    let ip = connection_ip(origin.peer);
    if let Some(challenge) = origin.challenge {
        let written=sqlx::query("INSERT INTO device_event_context(event,peer_ip,installation,request_id,request_label,request_ip,requested_ms)
            SELECT ?,?,?,r.id,r.label,r.peer_ip,e.created*1000 FROM device_login_requests r JOIN email_challenges e ON e.id=r.challenge
            WHERE r.challenge=? AND e.uid=? AND e.purpose='device'")
            .bind(event).bind(ip).bind(origin.installation).bind(challenge).bind(owner).execute(c).await?.rows_affected();
        ensure(written == 1, "换机申请与设备活动不一致")?;
    } else {
        sqlx::query("INSERT INTO device_event_context(event,peer_ip,installation) VALUES(?,?,?)")
            .bind(event)
            .bind(ip)
            .bind(origin.installation)
            .execute(c)
            .await?;
    }
    Ok(event)
}

const PENDING:&str="SELECT r.id,r.label,r.peer_ip,e.id challenge,e.created,e.expires,e.status,d.device_label
    FROM email_challenges e JOIN device_login_requests r ON r.challenge=e.id JOIN account_devices d ON d.uid=e.uid
    WHERE e.uid=? AND e.purpose='device' AND e.status IN ('sending','ready') AND e.attempts<5
    AND e.generation=d.generation AND e.email=d.email AND e.device_hash<>d.device_hash AND e.expires>?";
pub(super) async fn pending(c: &mut SqliteConnection, uid: &str) -> Result<Value> {
    let at = now_ms();
    let rows = sqlx::query(&format!("{PENDING} ORDER BY e.created DESC,r.id"))
        .bind(uid)
        .bind(at / 1000)
        .fetch_all(c)
        .await?;
    let items:Vec<_>=rows.iter().map(|r|json!({"id":r.get::<&str,_>("id"),"label":r.get::<Option<&str>,_>("label"),
        "peerIp":r.get::<Option<&str>,_>("peer_ip"),"requestedAtMs":r.get::<i64,_>("created")*1000,"expiresAtMs":r.get::<i64,_>("expires")*1000,
        "status":r.get::<&str,_>("status")})).collect();
    Ok(json!({"owner":uid,"checkedAtMs":at,"items":items}))
}
pub async fn requests(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = user(&mut tx, &h).await?;
    let page = pending(&mut tx, &u.id).await?;
    tx.commit().await?;
    Ok(Json(page))
}
fn rejected(uid: &str, request: &str, event: i64, when: i64) -> Json<Value> {
    Json(
        json!({"owner":uid,"request":request,"event":event.to_string(),"state":"declined","declinedAtMs":when}),
    )
}
pub async fn decline(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = user(&mut tx, &h).await?;
    let uid = &u.id;
    ensure(
        id.len() == 32
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "换机申请编号无效",
    )?;
    let original:Option<(i64,i64,String)>=sqlx::query_as("SELECT a.seq,a.at_ms,a.action FROM device_event_context x JOIN device_audit a ON a.seq=x.event WHERE x.request_id=? AND a.uid=?")
        .bind(&id).bind(uid).fetch_optional(&mut *tx).await?;
    if let Some((seq, at, action)) = original {
        if action == "device_declined" {
            tx.commit().await?;
            return Ok(rejected(uid, &id, seq, at));
        }
        return Err(Error(
            StatusCode::CONFLICT,
            "此换机申请已处理，请刷新活动记录".into(),
        ));
    }
    let at = now_ms();
    let row = sqlx::query(&format!("{PENDING} AND r.id=?"))
        .bind(uid)
        .bind(at / 1000)
        .bind(&id)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(row) = row else {
        let owned:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM device_login_requests r JOIN email_challenges e ON e.id=r.challenge WHERE r.id=? AND e.uid=?)").bind(&id).bind(uid).fetch_one(&mut *tx).await?;
        return Err(if owned {
            Error(
                StatusCode::CONFLICT,
                "此换机申请已失效，请刷新活动记录".into(),
            )
        } else {
            Error(StatusCode::NOT_FOUND, "未找到本账户的换机申请".into())
        });
    };
    let challenge = row.get::<&str, _>("challenge");
    sqlx::query("UPDATE email_challenges SET status='used' WHERE id=?")
        .bind(challenge)
        .execute(&mut *tx)
        .await?;
    let d = device(&h)?;
    let seq = record(
        &mut tx,
        uid,
        "device_declined",
        row.get("device_label"),
        at,
        Origin::new(peer, &d).for_request(challenge),
    )
    .await?;
    tx.commit().await?;
    Ok(rejected(uid, &id, seq, at))
}

pub(super) async fn events(
    c: &mut SqliteConnection,
    uid: &str,
    device: &str,
    before: Option<i64>,
) -> Result<(Vec<Value>, Option<i64>)> {
    let rows=sqlx::query("SELECT a.seq,a.action,a.label,a.at_ms,x.peer_ip,x.installation=? current_installation,
        x.request_id,x.request_ip,x.request_label,x.requested_ms,m.state,m.attempts,m.delivered_ms,m.transport
        FROM device_audit a LEFT JOIN device_event_context x ON x.event=a.seq LEFT JOIN device_change_mail m ON m.seq=a.seq
        WHERE a.uid=? AND a.seq<? ORDER BY a.seq DESC LIMIT 21")
        .bind(device).bind(uid).bind(before.unwrap_or(i64::MAX)).fetch_all(c).await?;
    let items=rows.iter().take(20).map(|r|{
        let connection=r.get::<Option<&str>,_>("peer_ip").map(|ip|json!({"ip":ip,"thisInstallation":r.get::<bool,_>("current_installation")}));
        let request=r.get::<Option<&str>,_>("request_id").map(|id|json!({"id":id,"peerIp":r.get::<Option<&str>,_>("request_ip"),"label":r.get::<Option<&str>,_>("request_label"),"requestedAtMs":r.get::<i64,_>("requested_ms")}));
        let notice=r.get::<Option<&str>,_>("state").map(|state|json!({"state":state,"attempts":r.get::<i64,_>("attempts"),"acceptedAtMs":r.get::<Option<i64>,_>("delivered_ms"),"transport":r.get::<Option<&str>,_>("transport")}));
        json!({"id":r.get::<i64,_>("seq").to_string(),"action":r.get::<&str,_>("action"),"label":r.get::<&str,_>("label"),
            "at_ms":r.get::<i64,_>("at_ms"),"connection":connection,"request":request,"notice":notice})
    }).collect();
    Ok((items, (rows.len() > 20).then(|| rows[19].get("seq"))))
}

pub(crate) fn email(
    action: &str,
    seq: i64,
    at: i64,
    ip: Option<&str>,
    staff: bool,
) -> Result<(&'static str, String)> {
    let what = match action {
        "device" => "已授权更换登录设备",
        "recover" => "已用邮箱找回密码并绑定设备",
        "password" => "已更换密码并退出原会话",
        "forget" => "已移除本机信任",
        "disable" => "已紧急停用账户",
        "restore" => "已恢复账户",
        "device_declined" => "已拒绝一次换机申请",
        "authenticator_enable" => "已绑定验证器",
        "authenticator_remove" => "已解除验证器绑定并撤销登录会话",
        "authenticator_reset" => "已用恢复凭据解除验证器并撤销登录会话",
        "mail_code_enable" => "已设置邮件防钓鱼码",
        "mail_code_change" => "已更换邮件防钓鱼码",
        _ => return Err(bad("设备安全邮件类型无效")),
    };
    let when =
        chrono::DateTime::from_timestamp_millis(at).ok_or_else(|| bad("设备活动时间无效"))?;
    let source = ip
        .and_then(|v| v.parse::<IpAddr>().ok())
        .map_or(String::new(), |v| format!("\r\n服务端连接 IP {v}"));
    let instruction = if staff {
        "请通过工作人员入口打开「登录活动」核对记录。如有异常，请联系本平台管理员保护工作人员账户。"
    } else {
        "请自行打开 App，在「账户中心 → 邮箱与登录设备」核对活动。如有异常，可在该页或登录页选择「紧急停用账户」。"
    };
    Ok((
        "账户安全活动通知",
        format!(
            "{what}。\r\n活动编号 #{seq}\r\n操作时间 {} UTC{source}\r\n\r\n{instruction}",
            when.format("%Y-%m-%d %H:%M:%S")
        ),
    ))
}

pub mod audit;
