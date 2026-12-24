mod chain;
mod enrollment;
mod record;
mod status;
use crate::core::*;
use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use chain::Evidence;
pub use enrollment::{challenge, confirm, email};
// Up to eight base64 certificates, their JSON framing and the enrollment proof.
pub(crate) const MAX_ENROLLMENT_BODY: usize = 72 * 1024;
use ring::signature;
use serde_json::{Value, json};
use sqlx::Row;

const DEBUG_PACKAGE: &str = "io.dcloud.HBuilder";
const DEBUG_SIGNER: &str = "d75c1fa2b9ae867ce688a8adc6deac7cd6ba96f43a751fd10a200fa5974ac636";
const COSIGN: &str = "x-device-hardware-signature";
#[derive(Clone)]
pub struct Policy {
    package: String,
    signatures: Vec<String>,
    debug: bool,
}
impl Policy {
    fn accepts(&self, package: &str, signatures: &[String]) -> bool {
        self.package == package
            && !signatures.is_empty()
            && signatures.iter().all(|s| self.signatures.contains(s))
    }
}
pub struct Service {
    policy: Option<Policy>,
    feed: status::Feed,
    slots: tokio::sync::Semaphore,
}
impl Service {
    pub fn new(local: bool) -> Result<Self> {
        let package = std::env::var("EXCHANGE_ANDROID_PACKAGE").unwrap_or_default();
        let signers = std::env::var("EXCHANGE_ANDROID_SIGNER_SHA256").unwrap_or_default();
        let policy = if package.is_empty() && signers.is_empty() {
            local.then(|| Policy {
                package: DEBUG_PACKAGE.into(),
                signatures: vec![DEBUG_SIGNER.into()],
                debug: true,
            })
        } else {
            ensure(
                package.len() <= 180
                    && package.contains('.')
                    && package.split('.').all(|v| {
                        !v.is_empty() && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    }),
                "Android 发行包名无效",
            )?;
            let signatures: Vec<_> = signers
                .split(',')
                .map(|v| v.trim().to_ascii_lowercase().replace(':', ""))
                .collect();
            ensure(
                !signatures.is_empty()
                    && signatures.len() <= 8
                    && signatures
                        .iter()
                        .all(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())),
                "请配置 Android 应用签名证书 SHA-256",
            )?;
            ensure(
                package != DEBUG_PACKAGE && !signatures.iter().any(|s| s == DEBUG_SIGNER),
                "发行配置需要平台自己的包名与签名证书",
            )?;
            Some(Policy {
                package,
                signatures,
                debug: false,
            })
        };
        Ok(Self {
            policy,
            feed: status::Feed::new()?,
            slots: tokio::sync::Semaphore::new(4),
        })
    }
    fn configured(&self) -> Result<&Policy> {
        self.policy
            .as_ref()
            .ok_or_else(|| unavailable("此服务尚未配置 Android 发行包与签名证书"))
    }
}
fn signer(h: &HeaderMap) -> Result<(String, String)> {
    let encoded = h
        .get("x-device-public-key")
        .and_then(|v| v.to_str().ok())
        .filter(|_| h.contains_key("x-device-signature"))
        .ok_or_else(|| bad("请在使用设备签名的 Android App 中操作"))?;
    Ok((
        digest(&super::device_proof::public_key(encoded)?),
        encoded.into(),
    ))
}
fn verify_signature(public: &str, message: &[u8], encoded: &str) -> bool {
    if encoded.is_empty() || encoded.len() > 96 {
        return false;
    }
    let Ok(key) = super::device_proof::public_key(public) else {
        return false;
    };
    let Ok(sig) = STANDARD.decode(encoded) else {
        return false;
    };
    signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_ASN1, &key[key.len() - 65..])
        .verify(message, &sig)
        .is_ok()
}
fn evidence(raw: &str) -> Result<Evidence> {
    serde_json::from_str(raw).map_err(|_| bad("硬件验证记录损坏"))
}
fn state(a: &App, e: &Evidence, s: Option<&status::Snapshot>) -> &'static str {
    if e.until <= now() {
        return "expired";
    }
    if !chain::known_root(&e.root)
        || !a
            .android_hardware
            .policy
            .as_ref()
            .is_some_and(|p| p.debug == e.debug && p.accepts(&e.package, &e.signatures))
    {
        return "policy";
    }
    match s {
        Some(v) if !v.permits(e) => "revoked",
        Some(v) if v.expires > now() => "verified",
        _ => "unavailable",
    }
}
fn receipt(a: &App, e: &Evidence, s: Option<&status::Snapshot>, activated: i64) -> Value {
    json!({"state":state(a,e,s),"level":e.level,"package":e.package,"debug":e.debug,"osPatch":e.patch,
        "keyHash":digest(&STANDARD.decode(&e.public_key).unwrap_or_default()),"activated":activated,
        "validUntil":e.until,"statusChecked":s.map(|v|v.checked),"statusExpires":s.map(|v|v.expires)})
}
pub async fn details(a: &App, h: &HeaderMap) -> Result<Value> {
    let Ok((id, _)) = signer(h) else {
        return Ok(Value::Null);
    };
    if let Some(r) =
        sqlx::query("SELECT evidence,activated FROM android_hardware_keys WHERE signer=?")
            .bind(id)
            .fetch_optional(&a.db)
            .await?
    {
        let e = evidence(r.get("evidence"))?;
        let current = a.android_hardware.feed.read(a).await.ok();
        Ok(receipt(a, &e, current.as_deref(), r.get("activated")))
    } else {
        Ok(
            json!({"state":if a.android_hardware.policy.is_some(){"available"}else{"unconfigured"},"debug":a.android_hardware.policy.as_ref().is_some_and(|p|p.debug)}),
        )
    }
}
pub(super) enum Gate {
    Unbound,
    Verified(String),
    Rejected(Response),
}
pub(super) async fn authorize(
    a: &App,
    h: &HeaderMap,
    id: &str,
    message: &str,
    path: &str,
) -> Result<Gate> {
    let Some(r) = sqlx::query("SELECT evidence,key_hash FROM android_hardware_keys WHERE signer=?")
        .bind(id)
        .fetch_optional(&a.db)
        .await?
    else {
        return Ok(Gate::Unbound);
    };
    let e = evidence(r.get("evidence"))?;
    let text = format!("exchange-android-hardware-proof-v1\n{message}");
    let signatures = h
        .get(COSIGN)
        .and_then(|v| v.to_str().ok())
        .filter(|s| s.len() <= 193)
        .unwrap_or("");
    let parts: Vec<_> = signatures.split(',').collect();
    if parts.len() > 2
        || !parts
            .iter()
            .any(|s| verify_signature(&e.public_key, text.as_bytes(), s))
    {
        return Ok(Gate::Rejected((StatusCode::FORBIDDEN,Json(json!({"error":"此设备已启用硬件验证，本次请求缺少有效的硬件签名","code":"ANDROID_HARDWARE_REQUIRED"}))).into_response()));
    }
    let recovery = matches!(
        path,
        "/login"
            | "/auth/challenge"
            | "/auth/security"
            | "/auth/session"
            | "/me"
            | "/logout"
            | "/auth/device/forget"
            | "/auth/android-attestation/challenge"
            | "/auth/android-attestation/email"
            | "/auth/android-attestation/confirm"
    );
    if !recovery {
        let status = a.android_hardware.feed.read(a).await?;
        if state(a, &e, Some(&status)) != "verified" {
            return Ok(Gate::Rejected((StatusCode::FORBIDDEN,Json(json!({"error":"本机硬件证明需要更新，请在邮箱与登录设备中重新验证","code":"ANDROID_HARDWARE_RECHECK"}))).into_response()));
        }
    }
    Ok(Gate::Verified(r.get("key_hash")))
}
