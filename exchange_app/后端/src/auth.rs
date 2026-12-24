pub mod action_mail;
pub mod activity;
pub mod admission;
pub mod android;
pub mod authenticator;
pub mod device_proof;
pub mod mail_code;
use admission::AuthResult;
pub mod protection;
use crate::{core::*, security_mail};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use axum::{
    Json,
    extract::{ConnectInfo, Query, State},
    http::{HeaderMap, StatusCode},
};
use rand::{Rng, RngCore, rngs::OsRng};
use ring::hmac;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use std::{
    net::SocketAddr,
    sync::{Arc, LazyLock},
    time::Duration,
};
use tokio::sync::Semaphore;

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Login {
    email: String,
    login: String,
    password: String,
    new_password: String,
    nick: String,
    invite_code: String,
    body: String,
    device_label: String,
    purpose: String,
    challenge: String,
    code: String,
    authenticator_code: String,
    recovery_key: String,
    enrollment: String,
}
impl Login {
    pub(crate) fn mail_code(challenge: String, code: String) -> Self {
        Self {
            challenge,
            code,
            ..Default::default()
        }
    }
    fn address(&self) -> Result<String> {
        security_mail::canonical(if self.email.is_empty() {
            &self.login
        } else {
            &self.email
        })
    }
    fn label(&self) -> Result<&str> {
        let label = self.device_label.trim();
        ensure(
            label.chars().count() <= 64 && !label.chars().any(char::is_control),
            "设备名称无效",
        )?;
        Ok(if label.is_empty() {
            "登录设备"
        } else {
            label
        })
    }
}
fn unauthorized() -> Error {
    Error(StatusCode::UNAUTHORIZED, "邮箱、账号或密码不正确".into())
}
pub fn valid_login(s: &str) -> bool {
    (3..=48).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
}
fn password_policy(p: &str) -> Result<()> {
    ensure(
        (15..=128).contains(&p.chars().count()) && p.len() <= 512,
        "密码须为 15 至 128 个字符",
    )
}
static PASSWORD_WORK: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(4)));
async fn permit() -> Result<tokio::sync::OwnedSemaphorePermit> {
    tokio::time::timeout(
        Duration::from_secs(4),
        PASSWORD_WORK.clone().acquire_owned(),
    )
    .await
    .map_err(|_| unavailable("登录请求较多，请稍后重试"))?
    .map_err(|_| unavailable("认证服务暂停"))
}
pub async fn hash(p: String) -> Result<String> {
    password_policy(&p)?;
    let permit = permit().await?;
    tokio::task::spawn_blocking(move || {
        let _p = permit;
        Argon2::default()
            .hash_password(p.as_bytes(), &SaltString::generate(&mut OsRng))
            .map(|h| h.to_string())
            .map_err(|_| bad("密码处理失败"))
    })
    .await
    .map_err(|_| bad("密码处理失败"))?
}
#[derive(Default)]
pub struct RateWindow {
    window: i64,
    counts: std::collections::HashMap<String, u16>,
}
impl RateWindow {
    fn allow(&mut self, window: i64, key: String, max: u16) -> bool {
        if window > self.window {
            self.counts.clear();
            self.window = window;
        }
        let count = self.counts.entry(key).or_default();
        if *count >= max {
            return false;
        }
        *count += 1;
        true
    }
}
pub(crate) fn rate(app: &App, key: String, max: u16) -> Result<()> {
    if !app.limits.lock().unwrap().allow(now() / 300, key, max) {
        return Err(Error(
            StatusCode::TOO_MANY_REQUESTS,
            "请求过于频繁，请稍后重试".into(),
        ));
    }
    Ok(())
}
pub fn device(h: &HeaderMap) -> Result<String> {
    let s = h
        .get("x-device-key")
        .and_then(|v| v.to_str().ok())
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| {
            Error(
                StatusCode::UNAUTHORIZED,
                "请使用当前受保护的登录设备".into(),
            )
        })?;
    Ok(device_digest(s))
}
fn device_digest(key: &str) -> String {
    digest(format!("device-v1/{}", key.to_ascii_lowercase()).as_bytes())
}
pub async fn device_key() -> Json<Value> {
    let mut b = [0u8; 32];
    OsRng.fill_bytes(&mut b);
    Json(json!({"key":hex::encode(b)}))
}
pub async fn mail_status(State(a): State<App>) -> Json<Value> {
    Json(json!({"delivery":a.mail.mode()}))
}
struct Identity {
    id: String,
    hash: String,
    generation: i64,
    device: Option<String>,
    banned: bool,
    protected: bool,
    customer: bool,
}
async fn identity(a: &App, name: &str) -> Result<Option<Identity>> {
    Ok(sqlx::query("SELECT u.id,u.hash,u.banned,u.role='customer' customer,d.generation,d.device_hash,EXISTS(SELECT 1 FROM account_protection_cases p WHERE p.uid=u.id AND p.restored_ms IS NULL) protected FROM users u LEFT JOIN account_devices d ON d.uid=u.id WHERE u.login=? AND u.id<>?")
        .bind(name).bind(POOL).fetch_optional(&a.db).await?.map(|r|Identity{id:r.get("id"),hash:r.get("hash"),generation:r.get::<Option<i64>,_>("generation").unwrap_or(0),device:r.get("device_hash"),banned:r.get("banned"),protected:r.get("protected"),customer:r.get("customer")}))
}
async fn checked(a: &App, name: &str, password: &str) -> Result<Identity> {
    if password.is_empty() || password.len() > 512 {
        return Err(unauthorized());
    }
    let row = identity(a, name).await?;
    let h = row
        .as_ref()
        .map(|r| r.hash.clone())
        .unwrap_or_else(|| a.dummy_hash.clone());
    let ok = password_matches(h, password.to_owned()).await?;
    let row = row.filter(|_| ok).ok_or_else(unauthorized)?;
    if row.banned {
        return Err(denied(if row.protected {
            "账户已紧急停用，请从登录页选择恢复账户"
        } else {
            "账户已封禁"
        }));
    }
    Ok(row)
}
async fn password_matches(h: String, p: String) -> Result<bool> {
    let permit = permit().await?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        PasswordHash::new(&h).ok().is_some_and(|hash| {
            Argon2::default()
                .verify_password(p.as_bytes(), &hash)
                .is_ok()
        })
    })
    .await
    .map_err(|_| unavailable("密码核验服务暂时不可用"))
}
async fn current_password(
    a: &App,
    ip: SocketAddr,
    h: &HeaderMap,
    email: &str,
    password: &str,
) -> AuthResult<Identity> {
    let mut c = a.db.acquire().await?;
    let owner = user(&mut c, h).await?;
    let bound: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM account_devices WHERE uid=? AND email=?)")
            .bind(&owner.id)
            .bind(email)
            .fetch_one(&mut *c)
            .await?;
    drop(c);
    ensure(bound, "请使用本账户已绑定的邮箱")?;
    admission::password(a, ip, email).await?;
    let row = checked(a, email, password).await.map_err(|err| {
        if err.0 == StatusCode::UNAUTHORIZED {
            bad("当前密码不正确")
        } else {
            err
        }
    })?;
    ensure(row.id == owner.id, "账户安全状态已变化，请重新登录")?;
    Ok(row)
}
fn password_scope(h: &HeaderMap, device_hash: &str) -> Result<String> {
    Ok(digest(
        format!("password-change-v1\0{device_hash}\0{}", secret(h)?).as_bytes(),
    ))
}
async fn recheck(c: &mut SqliteConnection, r: &Identity) -> Result<()> {
    let current:Option<(String,bool,i64)>=sqlx::query_as("SELECT u.hash,u.banned,COALESCE(d.generation,0) FROM users u LEFT JOIN account_devices d ON d.uid=u.id WHERE u.id=?")
        .bind(&r.id).fetch_optional(c).await?;
    ensure(
        current.is_some_and(|(h, b, g)| !b && h == r.hash && g == r.generation),
        "账户安全状态已变化，请重新验证",
    )
}
pub(crate) fn proof(
    a: &App,
    cid: &str,
    email: &str,
    purpose: &str,
    d: &str,
    code: &str,
) -> Vec<u8> {
    hmac::sign(
        &a.market_cursor_key,
        format!("mail-v1\0{cid}\0{email}\0{purpose}\0{d}\0{code}").as_bytes(),
    )
    .as_ref()
    .to_vec()
}
pub async fn challenge(
    State(a): State<App>,
    ConnectInfo(ip): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(q): Json<Login>,
) -> AuthResult<Json<Value>> {
    let mut d = device(&h)?;
    let email = q.address()?;
    ensure(
        matches!(
            q.purpose.as_str(),
            "register"
                | "device"
                | "recover"
                | "migrate"
                | "password"
                | "disable"
                | "restore"
                | "protection_help"
                | "authenticator_enable"
                | "authenticator_remove"
                | "authenticator_reset"
        ),
        "验证用途无效",
    )?;
    admission::source(&a, ip, "email_source").await?;
    if a.mail.mode() == "unconfigured" {
        return Err(unavailable("尚未配置邮箱投递，请联系平台服务人员").into());
    }
    let owner = match q.purpose.as_str() {
        "password" | "authenticator_enable" | "authenticator_remove" => {
            let identity = current_password(&a, ip, &h, &email, &q.password).await?;
            d = password_scope(&h, &d)?;
            Some(identity)
        }
        "device" | "migrate" | "disable" => {
            let name = if q.purpose == "migrate" {
                q.login.trim().to_lowercase()
            } else {
                email.clone()
            };
            admission::password(&a, ip, &name).await?;
            let r = checked(&a, &name, &q.password).await?;
            if q.purpose == "disable" {
                ensure(r.customer, "紧急停用仅适用于顾客账户")?;
            }
            if q.purpose == "migrate" {
                ensure(
                    valid_login(&name) && r.device.is_none(),
                    "账号已绑定邮箱，请直接使用邮箱登录",
                )?;
            } else {
                ensure(r.device.is_some(), "请先绑定登录邮箱")?;
            }
            Some(r)
        }
        "recover" | "restore" | "protection_help" | "authenticator_reset" => {
            identity(&a, &email).await?
        }
        _ => None,
    };
    let cid = id();
    let code = format!("{:08}", OsRng.gen_range(0..100_000_000u32));
    let t = now();
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let invitation = if q.purpose == "register" {
        crate::invite::invitation(&mut tx, &d, &q.invite_code).await?
    } else {
        Value::Null
    };
    let scope = if q.purpose == "register" {
        crate::invite::scope(&d, &q.invite_code)
    } else {
        d.clone()
    };
    if matches!(
        q.purpose.as_str(),
        "password" | "device" | "authenticator_enable" | "authenticator_remove"
    ) {
        if q.purpose != "device" {
            user(&mut tx, &h).await?;
        }
        if let Some(r) = &owner {
            recheck(&mut tx, r).await?;
        }
    }
    sqlx::query("DELETE FROM authenticator_pending WHERE uid IN (SELECT uid FROM authenticator_pending WHERE expires<=? ORDER BY expires LIMIT 64)").bind(t).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM email_challenges WHERE expires<?")
        .bind(t - 3600)
        .execute(&mut *tx)
        .await?;
    let retry: i64 = sqlx::query_scalar("SELECT max(
        coalesce((SELECT created+45 FROM email_challenges WHERE email=?1 AND purpose=?2 AND created>?3-45 AND status<>'failed' ORDER BY created DESC LIMIT 1),0),
        coalesce((SELECT created+3600 FROM email_challenges WHERE email=?1 AND created>?3-3600 ORDER BY created DESC LIMIT 1 OFFSET 9),0))")
        .bind(&email).bind(&q.purpose).bind(t).fetch_one(&mut *tx).await?;
    if retry > t {
        return Err(admission::Failure::Wait {
            until: retry,
            message: "验证码请求过于频繁，请稍后再试",
        });
    }
    sqlx::query("UPDATE email_challenges SET status='used' WHERE email=? AND purpose=? AND device_hash=? AND status IN ('sending','ready')")
        .bind(&email).bind(&q.purpose).bind(&d).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO email_challenges(id,email,purpose,device_hash,uid,generation,mac,created,expires,status) VALUES(?,?,?,?,?,?,?,?,?,'sending')")
        .bind(&cid).bind(&email).bind(&q.purpose).bind(&d).bind(owner.as_ref().map(|x|&x.id)).bind(owner.as_ref().map_or(0,|x|x.generation))
        .bind(proof(&a,&cid,&email,&q.purpose,&scope,&code)).bind(t).bind(t+600).execute(&mut *tx).await?;
    if q.purpose == "device" {
        activity::identify_request(&mut tx, &cid, q.label()?, ip).await?;
    }
    tx.commit().await?;
    let delivery = a.mail.deliver(&a, &cid, &email, &q.purpose, &code).await;
    let updated =
        sqlx::query("UPDATE email_challenges SET status=? WHERE id=? AND status='sending'")
            .bind(if delivery.is_ok() { "ready" } else { "failed" })
            .bind(&cid)
            .execute(&a.writer)
            .await?;
    delivery?;
    if q.purpose == "device" && updated.rows_affected() == 0 {
        return Err(Error(
            StatusCode::CONFLICT,
            "此换机申请已失效，请核对安全记录".into(),
        )
        .into());
    }
    let mut reply =
        json!({"challenge":cid,"expires":t+600,"delivery":a.mail.mode(),"resendAfter":45});
    if !invitation.is_null() {
        reply["invitation"] = invitation;
    }
    Ok(Json(reply))
}
pub(crate) async fn verify(
    c: &mut SqliteConnection,
    a: &App,
    q: &Login,
    purpose: &str,
    email: &str,
    d: &str,
    owner: Option<(&str, i64)>,
) -> Result<bool> {
    if q.challenge.len() != 36 || q.code.len() != 8 || !q.code.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(false);
    }
    let row=sqlx::query("SELECT mac,uid,generation,attempts FROM email_challenges WHERE id=? AND email=? AND purpose=? AND device_hash=? AND status='ready' AND expires>? AND attempts<5")
        .bind(&q.challenge).bind(email).bind(purpose).bind(d).bind(now()).fetch_optional(&mut *c).await?;
    let Some(row) = row else { return Ok(false) };
    let uid = row.get::<Option<String>, _>("uid");
    let generation = row.get::<i64, _>("generation");
    let ok = owner.map(|x| x.0) == uid.as_deref()
        && owner.map_or(0, |x| x.1) == generation
        && valid_mail_proof(a, q, purpose, email, d, row.get("mac"));
    sqlx::query("UPDATE email_challenges SET attempts=attempts+1,status=CASE WHEN ? OR attempts>=4 THEN 'used' ELSE status END WHERE id=?")
        .bind(ok).bind(&q.challenge).execute(c).await?;
    Ok(ok)
}
fn valid_mail_proof(
    a: &App,
    q: &Login,
    purpose: &str,
    email: &str,
    device: &str,
    mac: &[u8],
) -> bool {
    if q.code.len() != 8 || !q.code.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let device = if purpose == "register" {
        crate::invite::scope(device, &q.invite_code)
    } else {
        device.to_owned()
    };
    let data = format!(
        "mail-v1\0{}\0{email}\0{purpose}\0{device}\0{}",
        q.challenge, q.code
    );
    hmac::verify(&a.market_cursor_key, data.as_bytes(), mac).is_ok()
}
fn code_error() -> Error {
    bad("验证码无效、已过期或不属于本设备")
}
async fn grant(
    c: &mut SqliteConnection,
    uid: &str,
    email: &str,
    d: &str,
    label: &str,
    action: &str,
    origin: activity::Origin<'_>,
) -> Result<Value> {
    let plain = format!("{}{}", id(), id());
    let signature = digest(plain.as_bytes());
    let until = now() + 86400;
    let ms = now_ms();
    sqlx::query("DELETE FROM sessions WHERE uid=? OR expires<=?")
        .bind(uid)
        .bind(now())
        .execute(&mut *c)
        .await?;
    sqlx::query("INSERT INTO sessions(token,uid,expires) VALUES(?,?,?)")
        .bind(&signature)
        .bind(uid)
        .bind(until)
        .execute(&mut *c)
        .await?;
    sqlx::query("INSERT INTO account_devices(uid,email,device_hash,device_label,generation,session_hash,bound_ms,login_ms) VALUES(?,?,?,?,1,?,?,?)
      ON CONFLICT(uid) DO UPDATE SET email=excluded.email,device_hash=excluded.device_hash,device_label=excluded.device_label,
      generation=generation+CASE WHEN ?='login' THEN 0 ELSE 1 END,session_hash=excluded.session_hash,
      bound_ms=CASE WHEN ?='login' THEN bound_ms ELSE excluded.bound_ms END,login_ms=excluded.login_ms")
      .bind(uid).bind(email).bind(d).bind(label).bind(&signature).bind(ms).bind(ms).bind(action).bind(action).execute(&mut *c).await?;
    activity::record(c, uid, action, label, ms, origin).await?;
    Ok(json!({"token":plain,"expires":until,"deviceLabel":label}))
}
pub async fn register(
    State(a): State<App>,
    ConnectInfo(ip): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(q): Json<Login>,
) -> AuthResult<Json<Value>> {
    admission::source(&a, ip, "signup_source").await?;
    let email = q.address()?;
    let d = device(&h)?;
    let label = q.label()?;
    let uid = id();
    let alias = q.nick.trim();
    ensure(
        alias.chars().count() <= 40 && !alias.chars().any(char::is_control),
        "昵称无效",
    )?;
    let nick = if alias.is_empty() {
        format!("用户{}", &uid[..8])
    } else {
        alias.to_owned()
    };
    password_policy(&q.password)?;
    if q.challenge.len() != 36 {
        return Err(code_error().into());
    }
    let hash = hash(q.password.clone()).await?;
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    if !verify(&mut tx, &a, &q, "register", &email, &d, None).await? {
        tx.commit().await?;
        return Err(code_error().into());
    }
    sqlx::query("INSERT INTO users(id,login,nick,hash,created) VALUES(?,?,?,?,?)")
        .bind(&uid)
        .bind(&email)
        .bind(nick)
        .bind(hash)
        .bind(now())
        .execute(&mut *tx)
        .await?;
    let out = grant(
        &mut tx,
        &uid,
        &email,
        &d,
        label,
        "register",
        activity::Origin::new(ip, &d),
    )
    .await?;
    crate::invite::join(&mut tx, &uid, &d, &q.invite_code).await?;
    tx.commit().await?;
    Ok(Json(out))
}
pub async fn login(
    State(a): State<App>,
    ConnectInfo(ip): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(q): Json<Login>,
) -> AuthResult<Json<Value>> {
    let email = q.address()?;
    let d = device(&h)?;
    let label = q.label()?;
    admission::password(&a, ip, &email).await?;
    let r = checked(&a, &email, &q.password).await?;
    let switching = r.device.as_deref() != Some(&d);
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    recheck(&mut tx, &r).await?;
    if switching && q.challenge.is_empty() {
        let mut next = json!({"step":"verify_device"});
        if authenticator::enabled(&mut tx, &r.id).await? {
            next["authenticatorRequired"] = json!(true);
        }
        return Ok(Json(next));
    }
    if let Some(e) = authenticator::check(&mut tx, &a, &r.id, &q.authenticator_code).await? {
        tx.commit().await?;
        if e.0 == StatusCode::PRECONDITION_REQUIRED {
            return Ok(Json(json!({"step":"verify_authenticator"})));
        }
        return Err(e.into());
    }
    if switching
        && !verify(
            &mut tx,
            &a,
            &q,
            "device",
            &email,
            &d,
            Some((&r.id, r.generation)),
        )
        .await?
    {
        tx.commit().await?;
        return Err(code_error().into());
    }
    let out = grant(
        &mut tx,
        &r.id,
        &email,
        &d,
        label,
        if switching { "device" } else { "login" },
        if switching {
            activity::Origin::new(ip, &d).for_request(&q.challenge)
        } else {
            activity::Origin::new(ip, &d)
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Json(out))
}
pub async fn migrate(
    State(a): State<App>,
    ConnectInfo(ip): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(q): Json<Login>,
) -> AuthResult<Json<Value>> {
    let email = q.address()?;
    let d = device(&h)?;
    let label = q.label()?;
    let name = q.login.trim().to_lowercase();
    ensure(valid_login(&name), "请输入旧账号")?;
    admission::password(&a, ip, &name).await?;
    let r = checked(&a, &name, &q.password).await?;
    ensure(r.device.is_none(), "账号已迁移")?;
    let new_hash = if q.new_password.is_empty() {
        password_policy(&q.password).map_err(|_| bad("请设置符合 15 至 128 个字符要求的新密码"))?;
        None
    } else {
        Some(hash(q.new_password.clone()).await?)
    };
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    recheck(&mut tx, &r).await?;
    if !verify(
        &mut tx,
        &a,
        &q,
        "migrate",
        &email,
        &d,
        Some((&r.id, r.generation)),
    )
    .await?
    {
        tx.commit().await?;
        return Err(code_error().into());
    }
    sqlx::query("UPDATE users SET login=?,hash=COALESCE(?,hash) WHERE id=?")
        .bind(&email)
        .bind(new_hash)
        .bind(&r.id)
        .execute(&mut *tx)
        .await?;
    let out = grant(
        &mut tx,
        &r.id,
        &email,
        &d,
        label,
        "migrate",
        activity::Origin::new(ip, &d),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(out))
}
pub async fn recover(
    State(a): State<App>,
    ConnectInfo(ip): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(q): Json<Login>,
) -> AuthResult<Json<Value>> {
    let email = q.address()?;
    let d = device(&h)?;
    let label = q.label()?;
    admission::source(&a, ip, "recovery_source").await?;
    password_policy(&q.password)?;
    if q.challenge.len() != 36 {
        return Err(code_error().into());
    }
    let r = identity(&a, &email).await?;
    let hash = hash(q.password.clone()).await?;
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    if let Some(r) = &r
        && authenticator::enabled(&mut tx, &r.id).await?
    {
        let who = Some((r.id.as_str(), r.generation));
        if !authenticator::mail_first(&mut tx, &a, &q, "recover", &email, &d, who).await? {
            tx.commit().await?;
            return Err(code_error().into());
        }
        if let Some(e) = authenticator::check(&mut tx, &a, &r.id, &q.authenticator_code).await? {
            tx.commit().await?;
            return Err(e.into());
        }
    }
    if !verify(
        &mut tx,
        &a,
        &q,
        "recover",
        &email,
        &d,
        r.as_ref().map(|u| (u.id.as_str(), u.generation)),
    )
    .await?
    {
        tx.commit().await?;
        return Err(code_error().into());
    }
    let r = r.ok_or_else(code_error)?;
    recheck(&mut tx, &r).await?;
    sqlx::query("UPDATE users SET hash=? WHERE id=?")
        .bind(hash)
        .bind(&r.id)
        .execute(&mut *tx)
        .await?;
    let out = grant(
        &mut tx,
        &r.id,
        &email,
        &d,
        label,
        "recover",
        activity::Origin::new(ip, &d),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(out))
}
pub async fn change_password(
    State(a): State<App>,
    ConnectInfo(ip): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(q): Json<Login>,
) -> AuthResult<Json<Value>> {
    let scope = password_scope(&h, &device(&h)?)?;
    let email = q.address()?;
    let r = current_password(&a, ip, &h, &email, &q.password).await?;
    password_policy(&q.new_password)?;
    ensure(q.new_password != q.password, "新密码须与当前密码不同")?;
    if q.challenge.len() != 36 || q.code.len() != 8 {
        return Err(code_error().into());
    }
    let hash = hash(q.new_password.clone()).await?;
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    user(&mut tx, &h).await?;
    recheck(&mut tx, &r).await?;
    if let Some(e) = authenticator::check(&mut tx, &a, &r.id, &q.authenticator_code).await? {
        tx.commit().await?;
        return Err(e.into());
    }
    if !verify(
        &mut tx,
        &a,
        &q,
        "password",
        &email,
        &scope,
        Some((&r.id, r.generation)),
    )
    .await?
    {
        tx.commit().await?;
        return Err(code_error().into());
    }
    sqlx::query("UPDATE users SET hash=? WHERE id=?")
        .bind(hash)
        .bind(&r.id)
        .execute(&mut *tx)
        .await?;
    let label: String = sqlx::query_scalar("UPDATE account_devices SET session_hash=NULL,generation=generation+1 WHERE uid=? RETURNING device_label")
        .bind(&r.id).fetch_one(&mut *tx).await?;
    sqlx::query("DELETE FROM sessions WHERE uid=?")
        .bind(&r.id)
        .execute(&mut *tx)
        .await?;
    activity::record(
        &mut tx,
        &r.id,
        "password",
        &label,
        now_ms(),
        activity::Origin::new(ip, &device(&h)?),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"ok":true,"owner":r.id})))
}
pub fn secret(h: &HeaderMap) -> Result<String> {
    let s = h
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .filter(|s| s.len() == 72)
        .ok_or_else(|| Error(StatusCode::UNAUTHORIZED, "请登录本平台账户".into()))?;
    Ok(digest(s.as_bytes()))
}
const SESSION_USER: &str = "SELECT u.id,u.role,u.frozen,u.banned,u.merchant FROM sessions s JOIN users u ON u.id=s.uid JOIN account_devices d ON d.uid=s.uid AND d.session_hash=s.token WHERE u.banned=0 AND s.token=? AND s.expires>? AND d.device_hash=?";
pub async fn user(c: &mut SqliteConnection, h: &HeaderMap) -> Result<User> {
    let r = sqlx::query(SESSION_USER)
        .bind(secret(h)?)
        .bind(now())
        .bind(device(h)?)
        .fetch_optional(c)
        .await?
        .ok_or_else(|| {
            Error(
                StatusCode::UNAUTHORIZED,
                "登录已失效，请在当前设备重新登录".into(),
            )
        })?;
    Ok(user_from_row(&r))
}
pub async fn session_status(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut c = app.db.acquire().await?;
    let u = user(&mut c, &h).await?;
    Ok(Json(json!({"owner":u.id,"role":u.role,"frozen":u.frozen})))
}
pub struct CommandSession {
    pub user: User,
    pub record: Option<(String, String)>,
}
// Both the read shortcut and the writer recheck use the same device/session predicate.
pub async fn command_session<'e>(
    db: impl sqlx::Executor<'e, Database = sqlx::Sqlite>,
    h: &HeaderMap,
    nonce: &str,
) -> Result<CommandSession> {
    static SELECT: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        format!(
            "SELECT u.*,k.fingerprint,k.result FROM ({SESSION_USER}) u LEFT JOIN commands k ON k.uid=u.id AND k.nonce=?"
        )
    });
    let r = sqlx::query(&SELECT)
        .bind(secret(h)?)
        .bind(now())
        .bind(device(h)?)
        .bind(nonce)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| {
            Error(
                StatusCode::UNAUTHORIZED,
                "登录已失效，请在当前设备重新登录".into(),
            )
        })?;
    Ok(CommandSession {
        user: user_from_row(&r),
        record: r
            .get::<Option<String>, _>("fingerprint")
            .map(|f| (f, r.get("result"))),
    })
}
pub async fn user_command(
    app: &App,
    h: &HeaderMap,
    nonce: &str,
) -> Result<(String, Option<(String, String)>)> {
    let authenticated = command_session(&app.trade_reads, h, nonce).await?;
    Ok((authenticated.user.id, authenticated.record))
}
pub fn user_from_row(r: &sqlx::sqlite::SqliteRow) -> User {
    User {
        id: r.get("id"),
        role: r.get("role"),
        frozen: r.get("frozen"),
        banned: r.get("banned"),
        merchant: r.get("merchant"),
    }
}
pub async fn logout(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = user(&mut tx, &h).await?;
    let sig = secret(&h)?;
    sqlx::query("DELETE FROM sessions WHERE token=? AND uid=?")
        .bind(&sig)
        .bind(&u.id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE account_devices SET session_hash=NULL WHERE uid=? AND session_hash=?")
        .bind(&u.id)
        .bind(sig)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(json!({"ok":true})))
}
pub async fn forget_device(
    State(a): State<App>,
    ConnectInfo(ip): ConnectInfo<SocketAddr>,
    h: HeaderMap,
) -> Result<Json<Value>> {
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = user(&mut tx, &h).await?;
    // An empty digest cannot match a presented installation credential. Keep the
    // email binding and advance its generation to invalidate earlier mail challenges.
    let label: String = sqlx::query_scalar(
        "UPDATE account_devices SET device_hash='',session_hash=NULL,generation=generation+1
         WHERE uid=? RETURNING device_label",
    )
    .bind(&u.id)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM sessions WHERE uid=?")
        .bind(&u.id)
        .execute(&mut *tx)
        .await?;
    activity::record(
        &mut tx,
        &u.id,
        "forget",
        &label,
        now_ms(),
        activity::Origin::new(ip, &device(&h)?),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"ok":true})))
}
#[derive(Deserialize)]
pub struct SecurityPage {
    before: Option<i64>,
}
pub async fn security(
    State(a): State<App>,
    h: HeaderMap,
    Query(page): Query<SecurityPage>,
) -> Result<Json<Value>> {
    let mut c = a.db.begin().await?;
    let u = user(&mut c, &h).await?;
    let r =
        sqlx::query("SELECT d.email,d.device_label,d.bound_ms,d.login_ms,s.expires FROM account_devices d JOIN sessions s ON s.token=d.session_hash AND s.uid=d.uid WHERE d.uid=?")
            .bind(&u.id)
            .fetch_one(&mut *c)
            .await?;
    if let Some(before) = page.before {
        let owned: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM device_audit WHERE uid=? AND seq=?)")
                .bind(&u.id)
                .bind(before)
                .fetch_one(&mut *c)
                .await?;
        ensure(owned, "安全记录翻页已失效，请刷新")?;
    }
    let (events, next) = activity::events(&mut c, &u.id, &device(&h)?, page.before).await?;
    let cooldown = crate::withdrawals::cooldown(&mut c, &u.id).await?;
    let outbound = protection::outbound_until(&mut c, &u.id).await?;
    let last = protection::latest(&mut c, &u.id).await?;
    let factor = authenticator::status(&mut c, &u.id).await?;
    let mail_code = mail_code::status(&mut c, &u.id).await?;
    c.commit().await?;
    let android_hardware = android::details(&a, &h).await?;
    Ok(Json(
        json!({"owner":u.id,"authenticator":factor,"mailCode":mail_code,"deviceActivity":true,"deviceSignature":h.contains_key("x-device-signature"),"androidHardware":android_hardware,"email":r.get::<&str,_>("email"),"label":r.get::<&str,_>("device_label"),"boundMs":r.get::<i64,_>("bound_ms"),"loginMs":r.get::<i64,_>("login_ms"),"sessionExpires":r.get::<i64,_>("expires"),"withdrawalCooldownUntil":cooldown,"restorationHoldUntil":outbound,"lastProtection":last,"events":events,"next":next}),
    ))
}
