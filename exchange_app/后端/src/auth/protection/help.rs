use super::*;

const ACCESS_MS: i64 = 30 * 60 * 1000;
fn credential(app: &App, challenge: &str, device: &str, case: i64) -> String {
    let message = format!("account-help-v1\0{case}\0{device}\0{challenge}");
    hex::encode(hmac::sign(&app.market_cursor_key, message.as_bytes()).as_ref())
}
fn issued(ticket: &str, case: i64, expires: i64, access: String) -> Json<Value> {
    Json(json!({"ticket":ticket,"case":case.to_string(),"expiresMs":expires,"access":access}))
}

pub async fn open(
    State(a): State<App>,
    ConnectInfo(ip): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(q): Json<Login>,
) -> AuthResult<Json<Value>> {
    let email = q.address()?;
    admission::protection_proof(&a, ip, &q.challenge).await?;
    let d = device(&h)?;
    let body = q.body.trim();
    ensure(
        !body.is_empty() && body.chars().count() <= 3000,
        "请填写 1 至 3000 字的咨询内容",
    )?;
    let owner = identity(&a, &email).await?;
    let mut c = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let existing=sqlx::query("SELECT a.ticket,a.protection,a.expires_ms,e.mac,e.attempts,m.body FROM account_protection_help a
        JOIN account_protection_cases p ON p.seq=a.protection JOIN email_challenges e ON e.id=a.challenge JOIN messages m ON m.seq=a.first_message
        JOIN account_devices d ON d.uid=p.uid AND d.generation=a.generation JOIN users u ON u.id=p.uid AND u.banned=1
        WHERE a.challenge=? AND a.device_hash=? AND e.email=? AND e.purpose='protection_help' AND e.status='used' AND e.expires>?
          AND p.restored_ms IS NULL AND a.expires_ms>?")
        .bind(&q.challenge).bind(&d).bind(&email).bind(now()).bind(now_ms()).fetch_optional(&mut *c).await?;
    if let Some(r) = existing {
        if r.get::<i64, _>("attempts") >= 5 {
            return Err(code_error().into());
        }
        if !valid_mail_proof(&a, &q, "protection_help", &email, &d, r.get("mac")) {
            sqlx::query(
                "UPDATE email_challenges SET attempts=attempts+1 WHERE id=? AND attempts<5",
            )
            .bind(&q.challenge)
            .execute(&mut *c)
            .await?;
            c.commit().await?;
            return Err(code_error().into());
        }
        ensure(
            r.get::<&str, _>("body") == body,
            "本次咨询已经送达，请进入原会话",
        )?;
        let case = r.get::<i64, _>("protection");
        return Ok(issued(
            r.get("ticket"),
            case,
            r.get("expires_ms"),
            credential(&a, &q.challenge, &d, case),
        ));
    }
    let scope = owner.as_ref().map(|r| (r.id.as_str(), r.generation));
    if !verify(&mut c, &a, &q, "protection_help", &email, &d, scope).await? {
        c.commit().await?;
        return Err(code_error().into());
    }
    let owner = owner.filter(|r| r.customer).ok_or_else(code_error)?;
    let case:Option<i64>=sqlx::query_scalar("SELECT p.seq FROM account_protection_cases p JOIN users u ON u.id=p.uid AND u.banned=1
        JOIN account_devices d ON d.uid=p.uid WHERE p.uid=? AND p.restored_ms IS NULL AND d.generation=?")
        .bind(&owner.id).bind(owner.generation).fetch_optional(&mut *c).await?;
    let case = case.ok_or_else(|| bad("此入口供已自主停用的账户咨询，请从账户中心联系日常客服"))?;
    let previous: Option<String> =
        sqlx::query_scalar("SELECT ticket FROM account_protection_help WHERE protection=?")
            .bind(case)
            .fetch_optional(&mut *c)
            .await?;
    let (ticket, first) = if let Some(t) = previous {
        sqlx::query(
            "UPDATE tickets SET state='open',agent=NULL,updated=? WHERE id=? AND state='closed'",
        )
        .bind(now())
        .bind(&t)
        .execute(&mut *c)
        .await?;
        let seq = crate::support::insert(&mut c, &t, &owner.id, body).await?;
        (t, seq)
    } else {
        let t = crate::support::create_room(
            &mut c,
            &owner.id,
            &format!("账户紧急保护咨询 #{case}"),
            body,
            "",
        )
        .await?;
        let first =
            sqlx::query_scalar("SELECT seq FROM messages WHERE ticket=? ORDER BY seq LIMIT 1")
                .bind(&t)
                .fetch_one(&mut *c)
                .await?;
        (t, first)
    };
    let access = credential(&a, &q.challenge, &d, case);
    let expiry = now_ms() + ACCESS_MS;
    sqlx::query("INSERT INTO account_protection_help(protection,ticket,challenge,access_hash,device_hash,generation,expires_ms,first_message)
        VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(protection) DO UPDATE SET challenge=excluded.challenge,access_hash=excluded.access_hash,
        device_hash=excluded.device_hash,generation=excluded.generation,expires_ms=excluded.expires_ms,first_message=excluded.first_message")
        .bind(case).bind(&ticket).bind(&q.challenge).bind(digest(access.as_bytes())).bind(&d).bind(owner.generation).bind(expiry).bind(first).execute(&mut *c).await?;
    audit(
        &mut c,
        &owner.id,
        "protection_help_open",
        &ticket,
        &case.to_string(),
    )
    .await?;
    c.commit().await?;
    Ok(issued(&ticket, case, expiry, access))
}

async fn room(c: &mut SqliteConnection, h: &HeaderMap) -> Result<SqliteRow> {
    let key = h
        .get("x-protection-access")
        .and_then(|s| s.to_str().ok())
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| denied("请重新验证邮箱以进入保护咨询"))?;
    sqlx::query("SELECT a.ticket,p.uid,a.expires_ms,t.state,u.nick agent FROM account_protection_help a
        JOIN account_protection_cases p ON p.seq=a.protection AND p.restored_ms IS NULL
        JOIN account_devices d ON d.uid=p.uid AND d.generation=a.generation JOIN users owner ON owner.id=p.uid AND owner.banned=1
        JOIN tickets t ON t.id=a.ticket AND t.uid=p.uid LEFT JOIN users u ON u.id=t.agent
        WHERE a.access_hash=? AND a.device_hash=? AND a.expires_ms>?")
        .bind(digest(key.as_bytes())).bind(device(h)?).bind(now_ms()).fetch_optional(c).await?
        .ok_or_else(||denied("保护咨询授权已结束，请重新验证邮箱或登录账户中心"))
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Page {
    before: Option<i64>,
    after: Option<i64>,
}
pub async fn messages(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let mut c = a.db.begin().await?;
    let r = room(&mut c, &h).await?;
    let t = r.get::<&str, _>("ticket");
    let uid = r.get::<&str, _>("uid");
    ensure(
        q.after.is_none() || q.before.is_none(),
        "请选择一个分页方向",
    )?;
    if let Some(n) = q.after.or(q.before) {
        let owned: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM messages WHERE ticket=? AND seq=?)")
                .bind(t)
                .bind(n)
                .fetch_one(&mut *c)
                .await?;
        ensure(owned, "会话分页位置无效")?;
    }
    let forward = q.after.is_some();
    let dir = if forward {
        "m.seq>? ORDER BY m.seq"
    } else {
        "m.seq<? ORDER BY m.seq DESC"
    };
    let rows=sqlx::query(&format!("SELECT m.seq,m.sender,m.body,m.created,u.nick FROM messages m JOIN users u ON u.id=m.sender WHERE m.ticket=? AND {dir} LIMIT 31"))
        .bind(t).bind(q.after.or(q.before).unwrap_or(i64::MAX)).fetch_all(&mut *c).await?;
    let mut items:Vec<_>=rows.iter().take(30).map(|m|json!({"seq":m.get::<i64,_>("seq").to_string(),"mine":m.get::<&str,_>("sender")==uid,
        "nick":m.get::<&str,_>("nick"),"body":m.get::<&str,_>("body"),"at":m.get::<i64,_>("created")})).collect();
    if !forward {
        items.reverse()
    }
    let (_, seen) = crate::support::sightings(&mut c, t).await?;
    Ok(Json(
        json!({"ticket":t,"items":items,"more":rows.len()>30,"state":r.get::<&str,_>("state"),"agent":r.get::<Option<&str>,_>("agent"),
        "staffRead":seen.to_string(),"expiresMs":r.get::<i64,_>("expires_ms")}),
    ))
}
pub async fn post(State(a): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Result<Json<Value>> {
    let mut c = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let r = room(&mut c, &h).await?;
    let t = r.get::<&str, _>("ticket");
    let uid = r.get::<&str, _>("uid");
    let kind = choice(&v, "action", &["read", "send", "leave"])?;
    if kind == "leave" {
        sqlx::query("UPDATE account_protection_help SET expires_ms=? WHERE ticket=?")
            .bind(now_ms())
            .bind(t)
            .execute(&mut *c)
            .await?;
        c.commit().await?;
        return Ok(Json(json!({"ticket":t,"left":true})));
    }
    if kind == "read" {
        let n = text(&v, "seq", 20)?
            .parse::<i64>()
            .map_err(|_| bad("阅读位置无效"))?;
        let owned: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM messages WHERE ticket=? AND seq=?)")
                .bind(t)
                .bind(n)
                .fetch_one(&mut *c)
                .await?;
        ensure(owned, "阅读位置不属于本会话")?;
        crate::support::read(&mut c, t, uid, n).await?;
        c.commit().await?;
        return Ok(Json(json!({"ticket":t,"read":n.to_string()})));
    }
    let nonce = crate::api::command_nonce(&h)?;
    let body = text(&v, "body", 3000)?;
    if let Some(p)=sqlx::query("SELECT m.body,m.seq FROM account_protection_replies p JOIN messages m ON m.seq=p.message WHERE p.ticket=? AND p.nonce=?")
        .bind(t).bind(nonce).fetch_optional(&mut *c).await?{
        ensure(p.get::<&str,_>("body")==body,"请为新的消息使用新的发送编号")?;
        return Ok(Json(json!({"ticket":t,"seq":p.get::<i64,_>("seq").to_string()})))
    }
    ensure(
        r.get::<&str, _>("state") == "open",
        "会话已结束，可重新验证并留言",
    )?;
    rate(&a, format!("protection/help/{uid}"), 100)?;
    let n = crate::support::insert(&mut c, t, uid, body).await?;
    sqlx::query("INSERT INTO account_protection_replies(ticket,nonce,message) VALUES(?,?,?)")
        .bind(t)
        .bind(nonce)
        .bind(n)
        .execute(&mut *c)
        .await?;
    c.commit().await?;
    Ok(Json(json!({"ticket":t,"seq":n.to_string()})))
}

pub(crate) async fn context(c: &mut SqliteConnection, ticket: &str) -> Result<Option<Value>> {
    let row = sqlx::query(
        "SELECT p.seq,p.disabled_ms,p.restored_ms,p.manual_ban FROM account_protection_help a
        JOIN account_protection_cases p ON p.seq=a.protection WHERE a.ticket=?",
    )
    .bind(ticket)
    .fetch_optional(c)
    .await?;
    Ok(row.map(|r|json!({"case":r.get::<i64,_>("seq").to_string(),"disabledMs":r.get::<i64,_>("disabled_ms"),
        "restoreAfterMs":r.get::<i64,_>("disabled_ms")+RESTORE_DELAY_MS,"restoredMs":r.get::<Option<i64>,_>("restored_ms"),"manualBan":r.get::<bool,_>("manual_ban")})))
}
