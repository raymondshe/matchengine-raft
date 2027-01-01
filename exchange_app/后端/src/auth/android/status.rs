use super::chain::Evidence;
use crate::core::*;
use serde::Deserialize;
use sqlx::Row;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};
use tokio::sync::Mutex;

const FEED: &str = "https://android.googleapis.com/attestation/status";
const LIMIT: usize = 2 * 1024 * 1024;
const OFFLINE: &str = "Google 证书状态暂不可用，请稍后重试";
pub(super) struct Snapshot {
    pub checked: i64,
    pub expires: i64,
    blocked: HashSet<String>,
}
impl Snapshot {
    pub fn permits(&self, e: &Evidence) -> bool {
        !e.serials.iter().any(|s| self.blocked.contains(s))
    }
}
#[derive(Deserialize)]
struct List {
    entries: HashMap<String, Entry>,
}
#[derive(Deserialize)]
struct Entry {
    status: String,
}
fn snapshot(bytes: &[u8], checked: i64, expires: i64) -> Result<Snapshot> {
    ensure(bytes.len() <= LIMIT, "证书状态表超过限制")?;
    let list: List = serde_json::from_slice(bytes).map_err(|_| unavailable(OFFLINE))?;
    let mut blocked = HashSet::with_capacity(list.entries.len());
    for (k, v) in list.entries {
        if k.is_empty()
            || k.len() > 64
            || !k.bytes().all(|b| b.is_ascii_hexdigit())
            || !matches!(v.status.as_str(), "REVOKED" | "SUSPENDED")
        {
            return Err(unavailable(OFFLINE));
        }
        let normalized = k.trim_start_matches('0').to_ascii_lowercase();
        blocked.insert(if normalized.is_empty() {
            "0".into()
        } else {
            normalized
        });
    }
    Ok(Snapshot {
        checked,
        expires,
        blocked,
    })
}
pub(super) struct Feed {
    cache: Mutex<Option<Arc<Snapshot>>>,
    client: reqwest::Client,
    retry: std::sync::atomic::AtomicI64,
}
impl Feed {
    pub fn new() -> Result<Self> {
        let client = reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| bad("无法初始化 Android 证明状态服务"))?;
        Ok(Self {
            cache: Mutex::new(None),
            client,
            retry: 0.into(),
        })
    }
    pub async fn read(&self, a: &App) -> Result<Arc<Snapshot>> {
        use std::sync::atomic::Ordering;
        let mut cache = self.cache.lock().await;
        let current = now();
        if let Some(s) = cache.as_ref()
            && s.checked <= current
            && s.expires > current
        {
            return Ok(s.clone());
        }
        if let Some(r)=sqlx::query("SELECT checked,expires,body FROM android_attestation_status_cache WHERE id=1 AND checked<=? AND expires>? AND expires<=checked+86400")
            .bind(current).bind(current).fetch_optional(&a.db).await? {
            let s=Arc::new(snapshot(r.get::<&str,_>("body").as_bytes(),r.get("checked"),r.get("expires"))?); *cache=Some(s.clone());return Ok(s);
        }
        if current < self.retry.load(Ordering::Relaxed) {
            return Err(unavailable(OFFLINE));
        }
        self.retry.store(current + 15, Ordering::Relaxed);
        let mut res = self
            .client
            .get(FEED)
            .send()
            .await
            .map_err(|_| unavailable(OFFLINE))?;
        if res.status() != reqwest::StatusCode::OK
            || res.content_length().is_some_and(|n| n > LIMIT as u64)
        {
            return Err(unavailable(OFFLINE));
        }
        let h = res.headers();
        let date = h
            .get("date")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| httpdate::parse_http_date(s).ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .ok_or_else(|| unavailable(OFFLINE))?;
        let ttl = h
            .get("cache-control")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| {
                s.split(',')
                    .find_map(|d| d.trim().strip_prefix("max-age=")?.parse::<u32>().ok())
            })
            .map(|n| i64::from(n.min(86400)))
            .ok_or_else(|| unavailable(OFFLINE))?;
        let age = h
            .get("age")
            .map(|v| {
                v.to_str()
                    .ok()
                    .and_then(|v| v.parse::<u32>().ok())
                    .ok_or_else(|| unavailable(OFFLINE))
            })
            .transpose()?
            .unwrap_or(0);
        let checked = now();
        let expires = (date + ttl).min(checked + ttl - i64::from(age));
        if date > checked + 300 || expires <= checked {
            return Err(unavailable(OFFLINE));
        }
        let mut body = Vec::new();
        while let Some(bytes) = res.chunk().await.map_err(|_| unavailable(OFFLINE))? {
            if body.len() + bytes.len() > LIMIT {
                return Err(unavailable(OFFLINE));
            }
            body.extend_from_slice(&bytes);
        }
        let s = Arc::new(snapshot(&body, checked, expires)?);
        let text = std::str::from_utf8(&body).map_err(|_| unavailable(OFFLINE))?;
        sqlx::query("INSERT INTO android_attestation_status_cache(id,checked,expires,body) VALUES(1,?,?,?) ON CONFLICT(id) DO UPDATE SET checked=excluded.checked,expires=excluded.expires,body=excluded.body WHERE checked<=excluded.checked")
            .bind(checked).bind(expires).bind(text).execute(&a.writer).await?;
        *cache = Some(s.clone());
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_revoked_and_suspended_serials() {
        let s = snapshot(
            br#"{"entries":{"00aB":{"status":"REVOKED"},"0000":{"status":"SUSPENDED"}}}"#,
            100,
            110,
        )
        .unwrap();
        assert_eq!(s.blocked, HashSet::from(["ab".into(), "0".into()]));
        assert_eq!((s.checked, s.expires), (100, 110));
    }

    #[test]
    fn refuses_malformed_or_unknown_status_information() {
        for body in [
            b"{}".as_slice(),
            br#"{"entries":{"01":{"status":"UNRECOGNIZED"}}}"#,
            br#"{"entries":{"not-hex":{"status":"REVOKED"}}}"#,
        ] {
            assert!(snapshot(body, 100, 110).is_err());
        }
    }
}
