use super::*;

async fn pending_session(
    c: &mut SqliteConnection,
    h: &HeaderMap,
    owner: &str,
) -> Result<(String, i64, String)> {
    let current = user(c, h).await?;
    ensure(current.id == owner, "账户已切换，请重新核对")?;
    Ok(sqlx::query_as(
        "SELECT session_hash,generation,device_label FROM account_devices WHERE uid=?",
    )
    .bind(owner)
    .fetch_one(c)
    .await?)
}

pub async fn setup(
    State(a): State<App>,
    ConnectInfo(ip): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(q): Json<Login>,
) -> AuthResult<Json<Value>> {
    let email = q.address()?;
    let who = current_password(&a, ip, &h, &email, &q.password).await?;
    let d = device(&h)?;
    let scope = password_scope(&h, &d)?;
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let (session, generation, _) = pending_session(&mut tx, &h, &who.id).await?;
    recheck(&mut tx, &who).await?;
    ensure(!enabled(&mut tx, &who.id).await?, "验证器已绑定")?;
    let saved:Option<(String,i64)>=sqlx::query_as("SELECT p.enrollment,p.expires FROM authenticator_pending p JOIN email_challenges e ON e.id=p.mail
       WHERE p.uid=? AND p.session_hash=? AND p.generation=? AND p.mail=? AND p.expires>? AND p.attempts<5 AND e.status='used' AND e.mac=?")
        .bind(&who.id).bind(&session).bind(generation).bind(&q.challenge).bind(now())
        .bind(proof(&a,&q.challenge,&email,"authenticator_enable",&scope,&q.code)).fetch_optional(&mut *tx).await?;
    let (enrollment, expires) = if let Some(saved) = saved {
        saved
    } else {
        if !verify(
            &mut tx,
            &a,
            &q,
            "authenticator_enable",
            &email,
            &scope,
            Some((&who.id, generation)),
        )
        .await?
        {
            tx.commit().await?;
            return Err(code_error().into());
        }
        let token = id();
        let until = now() + 600;
        sqlx::query("INSERT INTO authenticator_pending(uid,enrollment,session_hash,generation,mail,expires,attempts) VALUES(?,?,?,?,?,?,0)
            ON CONFLICT(uid) DO UPDATE SET enrollment=excluded.enrollment,session_hash=excluded.session_hash,generation=excluded.generation,mail=excluded.mail,expires=excluded.expires,attempts=0")
            .bind(&who.id).bind(&token).bind(&session).bind(generation).bind(&q.challenge).bind(until).execute(&mut *tx).await?;
        (token, until)
    };
    let master = a.authenticator_keys.get(&mut tx, true).await?;
    let factor = BASE32_NOPAD.encode(keys::derive(master, "totp", &who.id, &enrollment).as_ref());
    let backup =
        BASE32_NOPAD.encode(keys::derive(master, "recovery", &who.id, &enrollment).as_ref());
    tx.commit().await?;
    let mut uri = reqwest::Url::parse("otpauth://totp/").expect("fixed authenticator URI");
    uri.path_segments_mut()
        .unwrap()
        .pop_if_empty()
        .push(&format!("{ISSUER}:{email}"));
    uri.query_pairs_mut()
        .append_pair("secret", &factor)
        .append_pair("issuer", ISSUER)
        .append_pair("algorithm", "SHA1")
        .append_pair("digits", "6")
        .append_pair("period", "30");
    let qr = crate::c2c_payees::qr::picture(uri.to_string()).await?;
    Ok(Json(
        json!({"owner":who.id,"enrollment":enrollment,"expires":expires,"setupKey":factor,"recoveryKey":backup,"qr":qr}),
    ))
}

pub async fn enable(
    State(a): State<App>,
    ConnectInfo(ip): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(q): Json<Login>,
) -> Result<Json<Value>> {
    let d = device(&h)?;
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = user(&mut tx, &h).await?;
    if sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM account_authenticators WHERE uid=? AND enrollment=?)",
    )
    .bind(&u.id)
    .bind(&q.enrollment)
    .fetch_one(&mut *tx)
    .await?
    {
        return Ok(Json(json!({"owner":u.id,"enabled":true})));
    }
    let label:Option<String>=sqlx::query_scalar("SELECT d.device_label FROM authenticator_pending p JOIN account_devices d
        ON d.uid=p.uid AND d.session_hash=p.session_hash AND d.generation=p.generation WHERE p.uid=? AND p.enrollment=? AND p.expires>? AND p.attempts<5")
        .bind(&u.id).bind(&q.enrollment).bind(now()).fetch_optional(&mut *tx).await?;
    let label = label.ok_or_else(|| bad("绑定申请已失效，请重新申请"))?;
    let master = a.authenticator_keys.get(&mut tx, false).await?;
    let secret = keys::derive(master, "totp", &u.id, &q.enrollment);
    let Some(step) = keys::valid_step(secret.as_ref(), &q.authenticator_code, now(), -1) else {
        sqlx::query("UPDATE authenticator_pending SET attempts=attempts+1 WHERE uid=?")
            .bind(&u.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Err(bad("六位动态码无效，请核对验证器和设备时间"));
    };
    let backup =
        BASE32_NOPAD.encode(keys::derive(master, "recovery", &u.id, &q.enrollment).as_ref());
    sqlx::query("INSERT INTO account_authenticators(uid,enrollment,recovery_hash,enabled_ms,last_step) VALUES(?,?,?,?,?)")
        .bind(&u.id).bind(&q.enrollment).bind(recovery_hash(&u.id,&backup)).bind(now_ms()).bind(step).execute(&mut *tx).await?;
    sqlx::query("UPDATE account_devices SET generation=generation+1 WHERE uid=?")
        .bind(&u.id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM authenticator_pending WHERE uid=?")
        .bind(&u.id)
        .execute(&mut *tx)
        .await?;
    activity::record(
        &mut tx,
        &u.id,
        "authenticator_enable",
        &label,
        now_ms(),
        activity::Origin::new(ip, &d),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"owner":u.id,"enabled":true})))
}

async fn revoke(
    c: &mut SqliteConnection,
    owner: &str,
    action: &str,
    ip: SocketAddr,
    device: &str,
    challenge: &str,
) -> Result<Json<Value>> {
    let at = now_ms();
    let label:String=sqlx::query_scalar("UPDATE account_devices SET generation=generation+1,session_hash=NULL,device_hash='' WHERE uid=? RETURNING device_label")
        .bind(owner).fetch_one(&mut *c).await?;
    sqlx::query("DELETE FROM sessions WHERE uid=?")
        .bind(owner)
        .execute(&mut *c)
        .await?;
    sqlx::query("DELETE FROM authenticator_pending WHERE uid=?")
        .bind(owner)
        .execute(&mut *c)
        .await?;
    sqlx::query("DELETE FROM account_authenticators WHERE uid=?")
        .bind(owner)
        .execute(&mut *c)
        .await?;
    let event = activity::record(
        &mut *c,
        owner,
        action,
        &label,
        at,
        activity::Origin::new(ip, device),
    )
    .await?;
    sqlx::query("INSERT INTO authenticator_revocations(challenge,event,device_hash) VALUES(?,?,?)")
        .bind(challenge)
        .bind(event)
        .bind(device)
        .execute(&mut *c)
        .await?;
    Ok(Json(
        json!({"owner":owner,"enabled":false,"outboundUntil":(at+48*3600*1000+999)/1000}),
    ))
}

pub async fn remove(
    State(a): State<App>,
    ConnectInfo(ip): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(q): Json<Login>,
) -> AuthResult<Json<Value>> {
    let email = q.address()?;
    let d = device(&h)?;
    let scope = password_scope(&h, &d)?;
    let who = current_password(&a, ip, &h, &email, &q.password).await?;
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let (_, generation, _) = pending_session(&mut tx, &h, &who.id).await?;
    recheck(&mut tx, &who).await?;
    ensure(enabled(&mut tx, &who.id).await?, "当前账户未绑定验证器")?;
    let owner = Some((who.id.as_str(), generation));
    if !mail_first(
        &mut tx,
        &a,
        &q,
        "authenticator_remove",
        &email,
        &scope,
        owner,
    )
    .await?
    {
        tx.commit().await?;
        return Err(code_error().into());
    }
    if let Some(e) = check(&mut tx, &a, &who.id, &q.authenticator_code).await? {
        tx.commit().await?;
        return Err(e.into());
    }
    ensure(
        verify(
            &mut tx,
            &a,
            &q,
            "authenticator_remove",
            &email,
            &scope,
            owner,
        )
        .await?,
        "验证已失效",
    )?;
    let result = revoke(
        &mut tx,
        &who.id,
        "authenticator_remove",
        ip,
        &d,
        &q.challenge,
    )
    .await?;
    tx.commit().await?;
    Ok(result)
}

pub async fn reset(
    State(a): State<App>,
    ConnectInfo(ip): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(q): Json<Login>,
) -> AuthResult<Json<Value>> {
    admission::protection_proof(&a, ip, &q.challenge).await?;
    let email = q.address()?;
    let d = device(&h)?;
    let identity = identity(&a, &email).await?;
    let owner = identity.as_ref().map(|r| (r.id.as_str(), r.generation));
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    if !mail_first(&mut tx, &a, &q, "authenticator_reset", &email, &d, owner).await? {
        tx.commit().await?;
        return Err(code_error().into());
    }
    let (uid, generation) = owner.ok_or_else(code_error)?;
    let record:Option<(String,i64,i64)>=sqlx::query_as("SELECT t.recovery_hash,t.failed_since,t.failures FROM account_authenticators t JOIN account_devices d ON d.uid=t.uid WHERE t.uid=? AND d.generation=?")
        .bind(uid).bind(generation).fetch_optional(&mut *tx).await?;
    let (hash, since, failures) = record.ok_or_else(|| bad("恢复凭据无效或已使用"))?;
    if let Some(e) = locked(since, failures) {
        return Err(e.into());
    }
    if q.recovery_key.len() > 64
        || !bool::from(
            hash.as_bytes()
                .ct_eq(recovery_hash(uid, &q.recovery_key).as_bytes()),
        )
    {
        let e = failure(&mut tx, uid).await?;
        tx.commit().await?;
        return Err(e.into());
    }
    ensure(
        verify(&mut tx, &a, &q, "authenticator_reset", &email, &d, owner).await?,
        "验证已失效",
    )?;
    let result = revoke(&mut tx, uid, "authenticator_reset", ip, &d, &q.challenge).await?;
    tx.commit().await?;
    Ok(result)
}

/// A signed-in session may already have been revoked when the phone retries.
/// Only the original device and its email proof can read the completed action.
pub async fn receipt(
    State(a): State<App>,
    ConnectInfo(ip): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(q): Json<Login>,
) -> AuthResult<Json<Value>> {
    admission::protection_proof(&a, ip, &q.challenge).await?;
    ensure(
        matches!(
            q.purpose.as_str(),
            "authenticator_remove" | "authenticator_reset"
        ),
        "验证器操作无效",
    )?;
    let email = q.address()?;
    let d = device(&h)?;
    let row:Option<(String,i64,String,Vec<u8>)>=sqlx::query_as("SELECT a.uid,a.at_ms,e.device_hash,e.mac FROM authenticator_revocations r JOIN device_audit a ON a.seq=r.event JOIN email_challenges e ON e.id=r.challenge AND e.uid=a.uid AND e.purpose=a.action WHERE r.challenge=? AND r.device_hash=? AND e.email=? AND e.purpose=? AND e.status='used' AND e.expires>?")
        .bind(&q.challenge).bind(&d).bind(&email).bind(&q.purpose).bind(now()-3600).fetch_optional(&a.db).await?;
    let (uid, at, scope, mac) = row.ok_or_else(code_error)?;
    if !valid_mail_proof(&a, &q, &q.purpose, &email, &scope, &mac) {
        return Err(code_error().into());
    }
    Ok(Json(
        json!({"owner":uid,"enabled":false,"outboundUntil":(at+48*3600*1000+999)/1000}),
    ))
}
