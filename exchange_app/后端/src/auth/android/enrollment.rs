use super::*;
use crate::auth::{
    self, Login,
    action_mail::{Binding, Issue},
};
use axum::extract::{ConnectInfo, State};
use rand::{RngCore, rngs::OsRng};
use serde::Deserialize;
use sqlx::SqliteConnection;

const PURPOSE: &str = "android_hardware";
const DOMAIN: &str = "exchange-android-enroll-v1";
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Offer {
    nonce: String,
    public_key: String,
    certificates: Vec<String>,
    proof: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Activation {
    nonce: String,
    challenge: String,
    code: String,
    proof: String,
}
async fn pending(
    c: &mut SqliteConnection,
    h: &HeaderMap,
    uid: &str,
    id: &str,
    nonce: &str,
) -> Result<Option<String>> {
    ensure(
        nonce.len() == 64 && nonce.bytes().all(|b| b.is_ascii_hexdigit()),
        "硬件核验编号无效",
    )?;
    sqlx::query_scalar::<_,Option<String>>("SELECT evidence FROM android_hardware_pending WHERE signer=? AND nonce=? AND uid=? AND session_hash=? AND expires>?")
        .bind(id).bind(nonce).bind(uid).bind(auth::secret(h)?).bind(now()).fetch_optional(c).await?
        .ok_or_else(||bad("硬件验证已过期或会话发生变化，请重新开始"))
}
pub async fn challenge(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let (id, _) = signer(&h)?;
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    ensure(u.role == "customer", "请使用顾客账户")?;
    let policy = a.android_hardware.configured()?;
    auth::rate(&a, format!("android-hardware-start/{}", u.id), 12)?;
    let mut random = [0; 32];
    OsRng.fill_bytes(&mut random);
    let nonce = hex::encode(random);
    let expires = now() + 600;
    sqlx::query("DELETE FROM android_hardware_pending WHERE expires<=?")
        .bind(now())
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO android_hardware_pending(signer,uid,session_hash,nonce,expires) VALUES(?,?,?,?,?) ON CONFLICT(signer) DO UPDATE SET uid=excluded.uid,session_hash=excluded.session_hash,nonce=excluded.nonce,expires=excluded.expires,evidence=NULL")
        .bind(&id).bind(&u.id).bind(auth::secret(&h)?).bind(&nonce).bind(expires).execute(&mut *tx).await?;
    let active: Option<String> =
        sqlx::query_scalar("SELECT key_hash FROM android_hardware_keys WHERE signer=?")
            .bind(&id)
            .fetch_optional(&mut *tx)
            .await?;
    tx.commit().await?;
    Ok(Json(
        json!({"nonce":nonce,"expires":expires,"owner":u.id,"package":policy.package,"debug":policy.debug,"activeKeyHash":active}),
    ))
}
pub async fn email(
    State(a): State<App>,
    h: HeaderMap,
    Json(v): Json<Offer>,
) -> Result<Json<Value>> {
    let (id, primary) = signer(&h)?;
    let mut read = a.db.begin().await?;
    let owner = auth::user(&mut read, &h).await?;
    ensure(owner.role == "customer", "请使用顾客账户")?;
    pending(&mut read, &h, &owner.id, &id, &v.nonce).await?;
    read.commit().await?;
    auth::rate(&a, format!("android-hardware-check/{}", owner.id), 15)?;
    ensure(
        primary != v.public_key
            && verify_signature(
                &v.public_key,
                format!("{DOMAIN}\n{}\n{primary}\n{}", v.nonce, owner.id).as_bytes(),
                &v.proof,
            ),
        "硬件密钥持有证明无效",
    )?;
    let policy = a.android_hardware.configured()?.clone();
    let nonce = hex::decode(&v.nonce).map_err(|_| bad("硬件挑战编码无效"))?;
    let key = v.public_key;
    let permits = a
        .android_hardware
        .slots
        .try_acquire()
        .map_err(|_| unavailable("硬件核验繁忙，请稍后重试"))?;
    let e = tokio::task::spawn_blocking(move || {
        chain::verify(&policy, &nonce, &key, &v.certificates, now())
    })
    .await
    .map_err(|_| unavailable("硬件证书校验未完成"))??;
    drop(permits);
    let current = a.android_hardware.feed.read(&a).await?;
    ensure(
        state(&a, &e, Some(&current)) == "verified",
        "硬件证明已过期、撤销或与发行配置不符",
    )?;
    let key_hash = digest(&super::super::device_proof::public_key(&e.public_key)?);
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    if let Some(old) = pending(&mut tx, &h, &u.id, &id, &v.nonce).await? {
        ensure(
            evidence(&old)?.public_key == e.public_key,
            "此次验证已绑定其他硬件密钥",
        )?;
    }
    sqlx::query("UPDATE android_hardware_pending SET evidence=? WHERE signer=? AND nonce=?")
        .bind(serde_json::to_string(&e).map_err(|_| bad("无法保存硬件证明"))?)
        .bind(&id)
        .bind(&v.nonce)
        .execute(&mut *tx)
        .await?;
    let bound = Binding::new(&mut tx, &h, &u, &v.nonce, &key_hash, PURPOSE, DOMAIN).await?;
    let letter = match bound.issue(&mut tx, &a, &u).await? {
        Issue::Ready(value) => {
            tx.commit().await?;
            return Ok(value);
        }
        Issue::Send(l) => l,
    };
    tx.commit().await?;
    bound.deliver(&a,&letter,"启用 Android 硬件签名",format!("正在为当前登录设备启用硬件签名。\r\n应用 {} · {}\r\n密钥指纹 {}\r\n验证码 {}\r\n仅用于本次绑定，10 分钟内有效。",e.package,e.level,key_hash,letter.code)).await?;
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    pending(&mut tx, &h, &u.id, &id, &v.nonce).await?;
    let value = bound.ready(&mut tx, &letter).await?;
    tx.commit().await?;
    Ok(value)
}
pub async fn confirm(
    State(a): State<App>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    h: HeaderMap,
    Json(v): Json<Activation>,
) -> Result<Json<Value>> {
    let (id, primary) = signer(&h)?;
    let mut read = a.db.begin().await?;
    let u = auth::user(&mut read, &h).await?;
    ensure(u.role == "customer", "请使用顾客账户")?;
    // Authorize the signed customer and check the nonce before requesting remote status.
    let replay: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM android_hardware_keys WHERE signer=? AND uid=? AND nonce=?)",
    )
    .bind(&id)
    .bind(&u.id)
    .bind(&v.nonce)
    .fetch_one(&mut *read)
    .await?;
    if !replay {
        pending(&mut read, &h, &u.id, &id, &v.nonce)
            .await?
            .ok_or_else(|| bad("请先核验设备并发送邮箱验证码"))?;
    }
    read.commit().await?;
    let current = a.android_hardware.feed.read(&a).await?;
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    if let Some(r) = sqlx::query(
        "SELECT evidence,activated FROM android_hardware_keys WHERE signer=? AND uid=? AND nonce=?",
    )
    .bind(&id)
    .bind(&u.id)
    .bind(&v.nonce)
    .fetch_optional(&mut *tx)
    .await?
    {
        return Ok(Json(receipt(
            &a,
            &evidence(r.get("evidence"))?,
            Some(&current),
            r.get("activated"),
        )));
    }
    let raw = pending(&mut tx, &h, &u.id, &id, &v.nonce)
        .await?
        .ok_or_else(|| bad("请先核验设备并发送邮箱验证码"))?;
    let e = evidence(&raw)?;
    ensure(
        state(&a, &e, Some(&current)) == "verified",
        "硬件证明当前不可用，请重新核验",
    )?;
    ensure(
        verify_signature(
            &e.public_key,
            format!(
                "exchange-android-confirm-v1\n{}\n{}\n{}",
                v.nonce, v.challenge, u.id
            )
            .as_bytes(),
            &v.proof,
        ),
        "绑定确认缺少硬件签名",
    )?;
    let key = digest(&super::super::device_proof::public_key(&e.public_key)?);
    let b = Binding::new(&mut tx, &h, &u, &v.nonce, &key, PURPOSE, DOMAIN).await?;
    if !b
        .verify(&mut tx, &a, &u, &Login::mail_code(v.challenge, v.code))
        .await?
    {
        tx.commit().await?;
        return Err(bad("验证码无效、已过期或与本次硬件密钥不符"));
    }
    let secret = super::super::device_proof::installation(
        &a,
        &super::super::device_proof::public_key(&primary)?,
        Some(&key),
    );
    let new_device = auth::device_digest(&secret);
    let label: String = sqlx::query_scalar(
        "UPDATE account_devices SET device_hash=? WHERE uid=? AND session_hash=? AND device_hash=? RETURNING device_label",
    )
    .bind(&new_device)
    .bind(&u.id)
    .bind(auth::secret(&h)?)
    .bind(auth::device(&h)?)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| bad("登录设备已变化，请重新验证"))?;
    auth::activity::record(
        &mut tx,
        &u.id,
        "android_hardware_bind",
        &label,
        now_ms(),
        auth::activity::Origin::new(peer, &new_device),
    )
    .await?;
    let at = now();
    sqlx::query("INSERT INTO android_hardware_keys(signer,device_hash,key_hash,uid,nonce,evidence,activated) VALUES(?,?,?,?,?,?,?) ON CONFLICT(signer) DO UPDATE SET device_hash=excluded.device_hash,key_hash=excluded.key_hash,uid=excluded.uid,nonce=excluded.nonce,evidence=excluded.evidence,activated=excluded.activated")
        .bind(&id).bind(&new_device).bind(&key).bind(&u.id).bind(&v.nonce).bind(&raw).bind(at).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM android_hardware_pending WHERE signer=? AND nonce=?")
        .bind(id)
        .bind(&v.nonce)
        .execute(&mut *tx)
        .await?;
    audit(
        &mut tx,
        &u.id,
        "android_hardware_bind",
        &key,
        &format!("{} · {}", e.level, e.package),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(receipt(&a, &e, Some(&current), at)))
}
