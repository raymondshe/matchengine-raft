// Request authorization for installations with a signing key. Only a verified
// signature can derive this device identity. All existing session, email and
// account-generation checks continue to run inside the normal handlers.
use crate::core::*;
use axum::{
    Json,
    body::{Body, to_bytes},
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use rand::{RngCore, rngs::OsRng};
use ring::{hmac, signature};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{
    QueryBuilder, Sqlite, SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqliteSynchronous},
};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::sync::OnceCell;

const BATCH: usize = 8;
const TTL: Duration = Duration::from_secs(60);
const MAX_LIVE: i64 = 32768;
const SPKI_PREFIX: &[u8] = &[
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];
fn reject() -> Error {
    Error(
        StatusCode::UNAUTHORIZED,
        "本机设备签名未通过验证，请重新登录".into(),
    )
}
// Shared by processes serving one ledger, with its own WAL so signed reads
// never contend for the financial ledger's writer. Created on first use.
pub struct Challenges {
    path: PathBuf,
    pool: OnceCell<SqlitePool>,
}
impl Challenges {
    pub fn for_ledger(ledger: &Path) -> Result<Self> {
        let mut file = ledger
            .canonicalize()
            .map_err(|_| bad("无法定位设备验证存储"))?
            .into_os_string();
        file.push(".device-proof.sqlite3");
        Ok(Self {
            path: file.into(),
            pool: OnceCell::new(),
        })
    }
    async fn pool(&self) -> Result<&SqlitePool> {
        self.pool
            .get_or_try_init(|| async {
                #[cfg(unix)]
                {
                    use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt};
                    OpenOptions::new()
                        .read(true)
                        .write(true)
                        .create(true)
                        .truncate(false)
                        .mode(0o600)
                        .open(&self.path)
                        .map_err(|_| unavailable("无法打开设备验证存储"))?;
                }
                let options = SqliteConnectOptions::new()
                    .filename(&self.path)
                    .create_if_missing(true)
                    .journal_mode(SqliteJournalMode::Wal)
                    .synchronous(SqliteSynchronous::Full)
                    .busy_timeout(Duration::from_secs(5))
                    .pragma("journal_size_limit", "4194304");
                let pool = ledger_pool(4).connect_with(options).await?;
                sqlx::raw_sql(
                    "CREATE TABLE IF NOT EXISTS tickets(
                nonce TEXT PRIMARY KEY, signer BLOB NOT NULL, expires_ms INTEGER NOT NULL
            ) WITHOUT ROWID;
            CREATE INDEX IF NOT EXISTS ticket_expiry ON tickets(expires_ms);",
                )
                .execute(&pool)
                .await?;
                Ok(pool)
            })
            .await
    }
    async fn issue(&self, key: [u8; 32]) -> Result<Vec<String>> {
        let mut tx = self.pool().await?.begin_with("BEGIN IMMEDIATE").await?;
        let issued = now_ms();
        sqlx::query("DELETE FROM tickets WHERE expires_ms<=?")
            .bind(issued)
            .execute(&mut *tx)
            .await?;
        let live: i64 = sqlx::query_scalar("SELECT count(*) FROM tickets")
            .fetch_one(&mut *tx)
            .await?;
        if live + BATCH as i64 > MAX_LIVE {
            return Err(unavailable("设备验证正在繁忙，请稍后重试"));
        }
        let mut tickets = Vec::with_capacity(BATCH);
        for _ in 0..BATCH {
            let mut bytes = [0u8; 24];
            OsRng.fill_bytes(&mut bytes);
            tickets.push(hex::encode(bytes));
        }
        let expires = issued + TTL.as_millis() as i64;
        QueryBuilder::<Sqlite>::new("INSERT INTO tickets(nonce,signer,expires_ms) ")
            .push_values(&tickets, |mut row, nonce| {
                row.push_bind(nonce)
                    .push_bind(key.as_slice())
                    .push_bind(expires);
            })
            .build()
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(tickets)
    }
    async fn take(&self, nonce: &str, key: &[u8; 32]) -> Result<bool> {
        let pool = self.pool().await?;
        let result = sqlx::query("DELETE FROM tickets WHERE nonce=? AND signer=? AND expires_ms>CAST(unixepoch('subsec')*1000 AS INTEGER)")
            .bind(nonce).bind(key.as_slice()).execute(pool).await?;
        Ok(result.rows_affected() == 1)
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Public {
    public_key: String,
}
pub(super) fn installation(app: &App, key: &[u8], hardware: Option<&str>) -> String {
    let mut input = if hardware.is_some() {
        b"exchange-installation-android-hardware-v1\0".to_vec()
    } else {
        b"exchange-installation-p256-v1\0".to_vec()
    };
    input.extend_from_slice(key);
    if let Some(hash) = hardware {
        input.extend_from_slice(hash.as_bytes());
    }
    hex::encode(hmac::sign(&app.market_cursor_key, &input).as_ref())
}
pub(super) fn public_key(encoded: &str) -> Result<Vec<u8>> {
    if encoded.len() != 124 {
        return Err(reject());
    }
    let der = STANDARD.decode(encoded).map_err(|_| reject())?;
    if der.len() != SPKI_PREFIX.len() + 65
        || !der.starts_with(SPKI_PREFIX)
        || der[SPKI_PREFIX.len()] != 4
    {
        return Err(reject());
    }
    Ok(der)
}
fn fingerprint(der: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(der).into()
}
pub async fn challenges(
    State(app): State<App>,
    ConnectInfo(ip): ConnectInfo<SocketAddr>,
    Json(q): Json<Public>,
) -> Result<Json<Value>> {
    super::rate(&app, format!("device-proof/{}", ip.ip()), 2400)?;
    let key = public_key(&q.public_key)?;
    let nonces = app.device_challenges.issue(fingerprint(&key)).await?;
    Ok(Json(
        json!({"nonces":nonces,"lifetimeSeconds":TTL.as_secs()}),
    ))
}
fn header<'a>(h: &'a HeaderMap, key: &str) -> Result<&'a str> {
    let mut entries = h.get_all(key).iter();
    let value = entries
        .next()
        .map(|v| v.to_str().map_err(|_| reject()))
        .transpose()?
        .unwrap_or("");
    if entries.next().is_some() {
        return Err(reject());
    }
    Ok(value)
}
fn body_limit(path: &str) -> usize {
    if (path.starts_with("/tickets/") && path.ends_with("/images"))
        || path.ends_with("/evidence")
        || path.starts_with("/c2c/payment-methods/scan/")
        || path == "/wallets/pay/scan"
    {
        crate::c2c_evidence::MAX_UPLOAD
    } else if path == "/auth/android-attestation/email" {
        super::android::MAX_ENROLLMENT_BODY
    } else if path == "/klines/mine" {
        128 * 1024
    } else {
        32768
    }
}
fn signature_required(status: StatusCode) -> Response {
    (status, Json(json!({
        "code": "DEVICE_SIGNATURE_REQUIRED",
        "error": "此服务要求设备签名。请更新 App 或通过 HTTPS 打开平台，使用密码和绑定邮箱验证当前设备。"
    }))).into_response()
}
pub async fn authorize(State(app): State<App>, mut req: Request, next: Next) -> Result<Response> {
    if app.device_signature_required && req.uri().path() == "/auth/device-key" {
        return Ok(signature_required(StatusCode::FORBIDDEN));
    }
    let headers = req.headers();
    if ![
        "x-device-public-key",
        "x-device-challenge",
        "x-device-signature",
        "x-device-content-sha256",
    ]
    .iter()
    .any(|h| headers.contains_key(*h))
    {
        if app.device_signature_required {
            // Some older clients attach the installation header to public quotes
            // too. Strip it before dispatch so no handler can use it as identity.
            let legacy = req
                .headers_mut()
                .remove("x-device-key")
                .is_some_and(|key| !key.is_empty());
            let private = req.headers().contains_key("authorization")
                || req.headers().contains_key("x-protection-access");
            let bootstrap = req.uri().path() == "/auth/device-challenges";
            if legacy && (private || (req.method() == axum::http::Method::POST && !bootstrap)) {
                return Ok(signature_required(StatusCode::FORBIDDEN));
            }
            if private {
                return Ok(signature_required(StatusCode::UNAUTHORIZED));
            }
        }
        return Ok(next.run(req).await);
    }
    if headers.contains_key("x-device-key") {
        return Err(reject());
    }
    let key = public_key(header(headers, "x-device-public-key")?)?;
    let nonce = header(headers, "x-device-challenge")?;
    let content_hash = header(headers, "x-device-content-sha256")?;
    let sig = header(headers, "x-device-signature")?;
    if nonce.len() != 48
        || content_hash.len() != 64
        || sig.len() > 100
        || ![nonce, content_hash].iter().all(|s| {
            s.bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        })
    {
        return Err(reject());
    }
    let signature = STANDARD.decode(sig).map_err(|_| reject())?;
    let path = req
        .uri()
        .path_and_query()
        .map(|u| u.as_str())
        .unwrap_or("/");
    let message = format!(
        "exchange-device-proof-v1\n{nonce}\n{}\n{path}\n{}\n{}\n{}\n{content_hash}",
        req.method(),
        digest(header(headers, "authorization")?.as_bytes()),
        digest(header(headers, "idempotency-key")?.as_bytes()),
        digest(header(headers, "x-protection-access")?.as_bytes())
    );
    signature::UnparsedPublicKey::new(
        &signature::ECDSA_P256_SHA256_ASN1,
        &key[SPKI_PREFIX.len()..],
    )
    .verify(message.as_bytes(), &signature)
    .map_err(|_| reject())?;
    if !app
        .device_challenges
        .take(nonce, &fingerprint(&key))
        .await?
    {
        return Ok((
            StatusCode::PRECONDITION_REQUIRED,
            Json(json!({"code":"DEVICE_CHALLENGE_EXPIRED","error":"本次设备挑战已使用或过期"})),
        )
            .into_response());
    }
    let limit = body_limit(req.uri().path());
    let content_hash = content_hash.to_owned();
    let (mut parts, body) = req.into_parts();
    let bytes = if limit == crate::c2c_evidence::MAX_UPLOAD {
        // Multipart boundaries are selected by the operating system. Authenticate
        // the original file and pass precisely that verified image to the handler.
        let mut picture = Request::new(body);
        if let Some(kind) = parts.headers.get(axum::http::header::CONTENT_TYPE) {
            picture
                .headers_mut()
                .insert(axum::http::header::CONTENT_TYPE, kind.clone());
        }
        axum::extract::DefaultBodyLimit::max(limit).apply(&mut picture);
        let data = crate::c2c_evidence::image_body(picture).await?;
        parts.headers.insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );
        parts.headers.remove(axum::http::header::CONTENT_LENGTH);
        data
    } else {
        to_bytes(body, limit)
            .await
            .map_err(|_| Error(StatusCode::PAYLOAD_TOO_LARGE, "请求内容超出限制".into()))?
    };
    if digest(&bytes) != content_hash {
        return Err(reject());
    }
    let hardware = match super::android::authorize(
        &app,
        &parts.headers,
        &hex::encode(fingerprint(&key)),
        &message,
        parts.uri.path(),
    )
    .await?
    {
        super::android::Gate::Rejected(response) => return Ok(response),
        super::android::Gate::Verified(hash) => Some(hash),
        super::android::Gate::Unbound => None,
    };
    let derived = installation(&app, &key, hardware.as_deref());
    parts.headers.insert(
        "x-device-key",
        HeaderValue::from_str(&derived).map_err(|_| reject())?,
    );
    Ok(next
        .run(Request::from_parts(parts, Body::from(bytes)))
        .await)
}
