//! Unified product listen-key lifecycle (#63f).
//!
//! Binance exposes a listen key per product (`/api/v3/userDataStream`,
//! `/fapi/v1/listenKey`, `/eapi/v1/listenKey`, native
//! `/options/v1/private/listen-key`). All of them share one replicated/process
//! key store and one revocation hook, so a key created on any product
//! validates on every private socket and `DELETE` closes every local socket
//! carrying that key with `listenKeyExpired`.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use actix_web::HttpRequest;
use actix_web::HttpResponse;
use actix_web::delete;
use actix_web::post;
use actix_web::put;
use actix_web::web;
use serde_json::Value;
use serde_json::json;

use crate::error::simple_error_response;
use crate::options_private::ListenKeyStore;
use crate::options_private::listen_key_store_error_response;
use crate::private_limits::DeskSocketTx;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |value| value.as_millis() as u64)
}

/// Active desk sockets registered by listen key. Revocation sends
/// `listenKeyExpired` and closes them with code 1000 before dropping them.
type KeySockets = HashMap<u64, (u64, DeskSocketTx)>;
type KeySocketMap = HashMap<String, KeySockets>;

pub struct DeskKeyRegistry {
    inner: Mutex<KeySocketMap>,
    next: AtomicU64,
}

impl DeskKeyRegistry {
    pub fn new(keys: Arc<ListenKeyStore>) -> Arc<Self> {
        let registry = Arc::new(Self {
            inner: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
        });
        let weak = Arc::downgrade(&registry);
        keys.on_revoke(Arc::new(move |key| {
            if let Some(registry) = weak.upgrade() {
                registry.close_key(key);
            }
        }));
        registry
    }

    pub fn register(&self, key: &str, user: u64, tx: DeskSocketTx) -> u64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner
            .entry(key.to_string())
            .or_default()
            .insert(id, (user, tx));
        id
    }

    pub fn unregister(&self, key: &str, id: u64) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(sockets) = inner.get_mut(key) {
            sockets.remove(&id);
            if sockets.is_empty() {
                inner.remove(key);
            }
        }
    }

    pub fn close_key(&self, key: &str) {
        let sockets: Vec<(u64, DeskSocketTx)> = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner
                .remove(key)
                .map(|map| map.into_values().collect())
                .unwrap_or_default()
        };
        for (user, tx) in sockets {
            let frame = json!({
                "e": "listenKeyExpired",
                "E": now_ms(),
                "u": user,
                "reason": "listen key deleted",
            })
            .to_string();
            let _ = tx.send(frame);
            tx.close(1000, "listen key deleted");
        }
    }

    /// Closes every keyed desk socket with a reconnectable code during
    /// graceful drain. No `listenKeyExpired` frame is sent: the key remains
    /// valid on the other replicas.
    pub fn close_all(&self, code: u16, reason: &str) -> usize {
        let sockets: Vec<DeskSocketTx> = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner
                .drain()
                .flat_map(|(_, map)| map.into_values().map(|(_, tx)| tx))
                .collect()
        };
        let count = sockets.len();
        for tx in sockets {
            tx.close(code, reason);
        }
        count
    }
}

/// Shared state for the product listen-key REST routes.
pub struct UserDataState {
    pub keys: Arc<ListenKeyStore>,
    pub desk_keys: Arc<DeskKeyRegistry>,
}

impl UserDataState {
    pub fn new(keys: Arc<ListenKeyStore>) -> Self {
        let desk_keys = DeskKeyRegistry::new(keys.clone());
        Self { keys, desk_keys }
    }
}

#[derive(Debug, Default)]
struct KeyParams {
    user_id: Option<u64>,
    listen_key: Option<String>,
}

fn merge_params(request: &HttpRequest, body: &[u8], params: &mut KeyParams) {
    let mut pairs: HashMap<String, String> =
        serde_urlencoded::from_str(request.query_string()).unwrap_or_default();
    let body_text = String::from_utf8_lossy(body);
    let trimmed = body_text.trim();
    if !trimmed.is_empty() {
        if trimmed.starts_with('{') {
            if let Ok(Value::Object(object)) = serde_json::from_str::<Value>(trimmed) {
                for (key, value) in object {
                    match value {
                        Value::String(text) => {
                            pairs.insert(key, text);
                        }
                        Value::Number(number) => {
                            pairs.insert(key, number.to_string());
                        }
                        _ => {}
                    }
                }
            }
        } else if let Ok(form) = serde_urlencoded::from_str::<HashMap<String, String>>(trimmed) {
            pairs.extend(form);
        }
    }
    let get = |names: &[&str]| -> Option<String> {
        names
            .iter()
            .find_map(|name| pairs.get(*name).cloned())
            .filter(|value| !value.trim().is_empty())
    };
    if params.user_id.is_none() {
        params.user_id = get(&["userId", "user_id"]).and_then(|value| value.parse().ok());
    }
    if params.listen_key.is_none() {
        params.listen_key = get(&["listenKey", "listen_key"]);
    }
}

fn bad_request(kind: &str, msg: &str) -> HttpResponse {
    simple_error_response(actix_web::http::StatusCode::BAD_REQUEST, -1100, kind, msg)
}

fn invalid_key() -> HttpResponse {
    simple_error_response(
        actix_web::http::StatusCode::BAD_REQUEST,
        -1125,
        "invalid_listen_key",
        "Invalid listenKey.",
    )
}

async fn create_for(state: &UserDataState, request: &HttpRequest, body: &[u8]) -> HttpResponse {
    let mut params = KeyParams::default();
    merge_params(request, body, &mut params);
    let Some(user) = params.user_id else {
        return bad_request("bad_request", "userId is required");
    };
    match state.keys.create(user).await {
        Ok(key) => HttpResponse::Ok().json(json!({"listenKey": key})),
        Err(error) => listen_key_store_error_response(&error),
    }
}

async fn keepalive_for(state: &UserDataState, request: &HttpRequest, body: &[u8]) -> HttpResponse {
    let mut params = KeyParams::default();
    merge_params(request, body, &mut params);
    let user = if let Some(user) = params.user_id {
        Some(user)
    } else if let Some(key) = params.listen_key.as_deref() {
        match state.keys.validate(key).await {
            Ok(user) => user,
            Err(error) => return listen_key_store_error_response(&error),
        }
    } else {
        None
    };
    let Some(user) = user else {
        return bad_request("bad_request", "userId or listenKey is required");
    };
    match state.keys.extend(user).await {
        Ok(true) => HttpResponse::Ok().json(json!({})),
        Ok(false) => invalid_key(),
        Err(error) => listen_key_store_error_response(&error),
    }
}

async fn delete_for(state: &UserDataState, request: &HttpRequest, body: &[u8]) -> HttpResponse {
    let mut params = KeyParams::default();
    merge_params(request, body, &mut params);
    if let Some(user) = params.user_id {
        return match state.keys.delete(user).await {
            Ok(_) => HttpResponse::Ok().json(json!({})),
            Err(error) => listen_key_store_error_response(&error),
        };
    }
    if let Some(key) = params.listen_key.as_deref() {
        match state.keys.validate(key).await {
            Ok(None) => return invalid_key(),
            Err(error) => return listen_key_store_error_response(&error),
            Ok(Some(_)) => {}
        }
        return match state.keys.delete_by_key(key).await {
            Ok(_) => HttpResponse::Ok().json(json!({})),
            Err(error) => listen_key_store_error_response(&error),
        };
    }
    bad_request("bad_request", "userId or listenKey is required")
}

#[post("/api/v3/userDataStream")]
pub async fn create_spot_stream_key(
    state: web::Data<UserDataState>,
    request: HttpRequest,
    body: web::Bytes,
) -> HttpResponse {
    create_for(&state, &request, &body).await
}

#[put("/api/v3/userDataStream")]
pub async fn keepalive_spot_stream_key(
    state: web::Data<UserDataState>,
    request: HttpRequest,
    body: web::Bytes,
) -> HttpResponse {
    keepalive_for(&state, &request, &body).await
}

#[delete("/api/v3/userDataStream")]
pub async fn delete_spot_stream_key(
    state: web::Data<UserDataState>,
    request: HttpRequest,
    body: web::Bytes,
) -> HttpResponse {
    delete_for(&state, &request, &body).await
}

#[post("/fapi/v1/listenKey")]
pub async fn create_perp_listen_key(
    state: web::Data<UserDataState>,
    request: HttpRequest,
    body: web::Bytes,
) -> HttpResponse {
    create_for(&state, &request, &body).await
}

#[put("/fapi/v1/listenKey")]
pub async fn keepalive_perp_listen_key(
    state: web::Data<UserDataState>,
    request: HttpRequest,
    body: web::Bytes,
) -> HttpResponse {
    keepalive_for(&state, &request, &body).await
}

#[delete("/fapi/v1/listenKey")]
pub async fn delete_perp_listen_key(
    state: web::Data<UserDataState>,
    request: HttpRequest,
    body: web::Bytes,
) -> HttpResponse {
    delete_for(&state, &request, &body).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[actix_web::test]
    async fn product_listen_keys_share_one_store_and_revocation_hook() {
        let keys = Arc::new(ListenKeyStore::new());
        let revoked = Arc::new(AtomicUsize::new(0));
        let revoked_count = revoked.clone();
        keys.on_revoke(Arc::new(move |_| {
            revoked_count.fetch_add(1, Ordering::Relaxed);
        }));
        let state = web::Data::new(UserDataState::new(keys.clone()));
        let app = actix_web::test::init_service(
            actix_web::App::new()
                .app_data(state)
                .service(create_spot_stream_key)
                .service(keepalive_spot_stream_key)
                .service(delete_spot_stream_key)
                .service(create_perp_listen_key)
                .service(keepalive_perp_listen_key)
                .service(delete_perp_listen_key),
        )
        .await;

        let response = actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::post()
                .uri("/api/v3/userDataStream?userId=7")
                .to_request(),
        )
        .await;
        assert_eq!(actix_web::http::StatusCode::OK, response.status());
        let body: Value = actix_web::test::read_body_json(response).await;
        let key = body["listenKey"].as_str().unwrap().to_string();
        assert_eq!(Some(7), keys.validate(&key).await.unwrap());

        // Same key store: a key created on spot is stable and valid across
        // the perp listenKey lifecycle routes.
        let response = actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::post()
                .uri("/fapi/v1/listenKey")
                .set_json(json!({"userId": 7}))
                .to_request(),
        )
        .await;
        assert_eq!(actix_web::http::StatusCode::OK, response.status());
        let body: Value = actix_web::test::read_body_json(response).await;
        assert_eq!(body["listenKey"], key);
        let response = actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::put()
                .uri(&format!("/api/v3/userDataStream?listenKey={key}"))
                .to_request(),
        )
        .await;
        assert_eq!(actix_web::http::StatusCode::OK, response.status());
        let response = actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::delete()
                .uri(&format!("/fapi/v1/listenKey?listenKey={key}"))
                .to_request(),
        )
        .await;
        assert_eq!(actix_web::http::StatusCode::OK, response.status());
        assert_eq!(None, keys.validate(&key).await.unwrap());
        assert_eq!(1, revoked.load(Ordering::Relaxed));

        // Missing identity is the shared error envelope.
        let response = actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::post()
                .uri("/api/v3/userDataStream")
                .to_request(),
        )
        .await;
        assert_eq!(actix_web::http::StatusCode::BAD_REQUEST, response.status());
        let body: Value = actix_web::test::read_body_json(response).await;
        assert_eq!(body["code"], -1100);
        assert_eq!(body["kind"], "bad_request");
        assert_eq!(body["retryable"], false);
        assert!(body.get("msg").and_then(Value::as_str).is_some());
    }

    #[actix_web::test]
    async fn unavailable_shared_store_returns_retryable_503() {
        let keys = Arc::new(ListenKeyStore::unavailable());
        let state = web::Data::new(UserDataState::new(keys));
        let app = actix_web::test::init_service(
            actix_web::App::new()
                .app_data(state)
                .service(create_spot_stream_key)
                .service(create_perp_listen_key),
        )
        .await;
        let response = actix_web::test::call_service(
            &app,
            actix_web::test::TestRequest::post()
                .uri("/api/v3/userDataStream?userId=7")
                .to_request(),
        )
        .await;
        assert_eq!(
            actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
            response.status()
        );
        assert!(response.headers().get("retry-after").is_some());
        let body: Value = actix_web::test::read_body_json(response).await;
        assert_eq!(-1001, body["code"]);
        assert_eq!("listen_key_store_unavailable", body["kind"]);
        assert_eq!(true, body["retryable"]);
    }

    #[tokio::test]
    async fn desk_key_revocation_sends_listen_key_expired_and_closes_socket() {
        let keys = Arc::new(ListenKeyStore::new());
        let registry = DeskKeyRegistry::new(keys.clone());
        let key = keys.create(7).await.unwrap();
        let (tx, mut inbox) = DeskSocketTx::channel(4);
        let id = registry.register(&key, 7, tx);
        keys.delete_by_key(&key).await.unwrap();
        let frame = inbox.frames.recv().await.unwrap();
        let value: Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(value["e"], "listenKeyExpired");
        assert_eq!(value["u"], 7);
        assert_eq!(value["reason"], "listen key deleted");
        assert_eq!(
            *inbox.close.borrow(),
            Some((1000, "listen key deleted".to_string()))
        );
        // New keys are distinct after revocation.
        let next = keys.create(7).await.unwrap();
        assert_ne!(key, next);
        // Stale unregister is harmless after the key was removed.
        registry.unregister(&key, id);
    }
}
