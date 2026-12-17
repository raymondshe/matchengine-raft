//! Unified Binance-style request-weight and order-count counters (#63l).
//!
//! All compatibility surfaces (`/api/v3`, `/fapi/v1`, `/eapi/v1` and public
//! market-data REST) charge one process-wide per-identity counter registry
//! unless a caller explicitly creates an isolated limiter (tests use isolated
//! limiters to exercise 429/418 without cross-test interference). Counters are
//! fixed one-minute weight and 10-second/one-minute order windows.
//!
//! Every response gets `X-MBX-USED-WEIGHT-1M`, `X-MBX-ORDER-COUNT-10S` and
//! `X-MBX-ORDER-COUNT-1M` headers. The first over-limit request in a window
//! returns `429`; repeated violations while still over limit escalate to `418`
//! (`I'm a teapot`) with `Retry-After: 1`. Weight exhaustion uses `-1003`;
//! order-count exhaustion uses `-1015`.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::time::Duration;
use std::time::Instant;

use actix_web::HttpResponse;
use actix_web::http::StatusCode;

use crate::error::ErrorEnvelope;
use crate::error::RETRY_AFTER_SECS;
use crate::error::apply_retry_headers;

pub(crate) const DEFAULT_WEIGHT_LIMIT: u64 = 2_400;
pub(crate) const DEFAULT_ORDER_LIMIT_10S: u64 = 300;
pub(crate) const DEFAULT_ORDER_LIMIT_1M: u64 = 1_200;
const WEIGHT_WINDOW: Duration = Duration::from_secs(60);
const ORDER_WINDOW_10S: Duration = Duration::from_secs(10);
const ORDER_WINDOW_1M: Duration = Duration::from_secs(60);
const TEAPOT_AFTER_VIOLATIONS: u32 = 2;
const MAX_KEYS: usize = 4_096;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RateUsage {
    pub weight_used: u64,
    pub orders_10s: u64,
    pub orders_10s_limit: u64,
    pub orders_1m: u64,
    pub orders_1m_limit: u64,
}

impl From<u64> for RateUsage {
    fn from(weight_used: u64) -> Self {
        Self {
            weight_used,
            orders_10s: 0,
            orders_10s_limit: DEFAULT_ORDER_LIMIT_10S,
            orders_1m: 0,
            orders_1m_limit: DEFAULT_ORDER_LIMIT_1M,
        }
    }
}

impl RateUsage {
    pub(crate) fn apply_headers(&self, response: &mut HttpResponse) {
        for (name, value) in [
            ("x-mbx-used-weight-1m", self.weight_used),
            ("x-mbx-order-count-10s", self.orders_10s),
            ("x-mbx-order-count-1m", self.orders_1m),
        ] {
            if let Ok(header_value) =
                actix_web::http::header::HeaderValue::from_str(&value.to_string())
            {
                response.headers_mut().insert(
                    actix_web::http::header::HeaderName::from_static(name),
                    header_value,
                );
            }
        }
    }

    pub(crate) fn attach(mut response: HttpResponse, usage: impl Into<RateUsage>) -> HttpResponse {
        let usage = usage.into();
        usage.apply_headers(&mut response);
        response
    }
}

#[derive(Debug)]
pub(crate) struct RateLimitError {
    pub status: StatusCode,
    pub code: i64,
    pub msg: String,
    pub usage: RateUsage,
}

impl RateLimitError {
    pub(crate) fn into_response(self) -> HttpResponse {
        let kind = if self.code == -1015 {
            "order_limit"
        } else {
            "admission"
        };
        let envelope = ErrorEnvelope::new(self.status, self.code, self.msg, kind);
        let mut response = envelope.response();
        apply_retry_headers(&mut response, self.status);
        response.headers_mut().insert(
            actix_web::http::header::RETRY_AFTER,
            actix_web::http::header::HeaderValue::from_static(RETRY_AFTER_SECS),
        );
        self.usage.apply_headers(&mut response);
        response
    }
}

#[derive(Debug, Clone)]
struct KeyWindow {
    weight_started: Instant,
    weight_used: u64,
    order_10s_started: Instant,
    orders_10s: u64,
    order_1m_started: Instant,
    orders_1m: u64,
    violations: u32,
}

impl KeyWindow {
    fn new(now: Instant) -> Self {
        Self {
            weight_started: now,
            weight_used: 0,
            order_10s_started: now,
            orders_10s: 0,
            order_1m_started: now,
            orders_1m: 0,
            violations: 0,
        }
    }

    fn refresh(&mut self, now: Instant) {
        if now.saturating_duration_since(self.weight_started) >= WEIGHT_WINDOW {
            self.weight_started = now;
            self.weight_used = 0;
            self.violations = 0;
        }
        if now.saturating_duration_since(self.order_10s_started) >= ORDER_WINDOW_10S {
            self.order_10s_started = now;
            self.orders_10s = 0;
        }
        if now.saturating_duration_since(self.order_1m_started) >= ORDER_WINDOW_1M {
            self.order_1m_started = now;
            self.orders_1m = 0;
        }
    }
}

type Store = Arc<Mutex<HashMap<String, KeyWindow>>>;

fn global_store() -> Store {
    static GLOBAL: OnceLock<Store> = OnceLock::new();
    GLOBAL
        .get_or_init(|| Arc::new(Mutex::new(HashMap::new())))
        .clone()
}

/// Cloneable limiter handle. Default handles share the process-wide counter
/// registry (per identity key) so a user's spot, perpetual and options traffic
/// accumulates into one bucket. `isolated_*` constructors create a private
/// registry for tests/config overrides.
#[derive(Clone)]
pub(crate) struct RateLimiter {
    store: Store,
    weight_limit: u64,
    order_limit_10s: u64,
    order_limit_1m: u64,
}

impl std::fmt::Debug for RateLimiter {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RateLimiter")
            .field("weight_limit", &self.weight_limit)
            .field("order_limit_10s", &self.order_limit_10s)
            .field("order_limit_1m", &self.order_limit_1m)
            .finish()
    }
}

impl RateLimiter {
    pub(crate) fn shared_default() -> Self {
        Self {
            store: global_store(),
            weight_limit: DEFAULT_WEIGHT_LIMIT,
            order_limit_10s: DEFAULT_ORDER_LIMIT_10S,
            order_limit_1m: DEFAULT_ORDER_LIMIT_1M,
        }
    }

    pub(crate) fn isolated_with_max_weight(max_weight: u64) -> Self {
        Self {
            store: Arc::new(Mutex::new(HashMap::new())),
            weight_limit: max_weight.max(1),
            order_limit_10s: DEFAULT_ORDER_LIMIT_10S,
            order_limit_1m: DEFAULT_ORDER_LIMIT_1M,
        }
    }

    #[cfg(test)]
    pub(crate) fn isolated(max_weight: u64, order_limit_10s: u64, order_limit_1m: u64) -> Self {
        Self {
            store: Arc::new(Mutex::new(HashMap::new())),
            weight_limit: max_weight.max(1),
            order_limit_10s: order_limit_10s.max(1),
            order_limit_1m: order_limit_1m.max(1),
        }
    }

    fn usage_for(&self, window: &KeyWindow) -> RateUsage {
        RateUsage {
            weight_used: window.weight_used,
            orders_10s: window.orders_10s,
            orders_10s_limit: self.order_limit_10s,
            orders_1m: window.orders_1m,
            orders_1m_limit: self.order_limit_1m,
        }
    }

    /// Charges `weight` and `orders` observed requests for `key`.
    pub(crate) fn charge(
        &self,
        key: &str,
        weight: u64,
        orders: u64,
    ) -> Result<RateUsage, RateLimitError> {
        let now = Instant::now();
        let mut store = self
            .store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if store.len() >= MAX_KEYS && !store.contains_key(key) {
            store.retain(|_, window| {
                now.saturating_duration_since(window.weight_started) < WEIGHT_WINDOW
                    || now.saturating_duration_since(window.order_1m_started) < ORDER_WINDOW_1M
            });
            if store.len() >= MAX_KEYS {
                store.clear();
            }
        }
        let window = store
            .entry(key.to_string())
            .or_insert_with(|| KeyWindow::new(now));
        window.refresh(now);
        window.weight_used = window.weight_used.saturating_add(weight);
        window.orders_10s = window.orders_10s.saturating_add(orders);
        window.orders_1m = window.orders_1m.saturating_add(orders);
        let usage = self.usage_for(window);
        let weight_exceeded = usage.weight_used > self.weight_limit;
        let orders_exceeded =
            usage.orders_10s > self.order_limit_10s || usage.orders_1m > self.order_limit_1m;
        if weight_exceeded || orders_exceeded {
            window.violations = window.violations.saturating_add(1);
            let status = if window.violations >= TEAPOT_AFTER_VIOLATIONS {
                StatusCode::IM_A_TEAPOT
            } else {
                StatusCode::TOO_MANY_REQUESTS
            };
            let (code, msg) = if weight_exceeded {
                (-1003, "Too many requests.")
            } else {
                (-1015, "Too many new orders.")
            };
            return Err(RateLimitError {
                status,
                code,
                msg: msg.to_string(),
                usage,
            });
        }
        window.violations = 0;
        Ok(usage)
    }

    #[cfg(test)]
    pub(crate) fn snapshot(&self, key: &str) -> RateUsage {
        let now = Instant::now();
        let mut store = self
            .store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let window = store
            .entry(key.to_string())
            .or_insert_with(|| KeyWindow::new(now));
        window.refresh(now);
        self.usage_for(window)
    }
}

/// Shared identity key for demo/API-key callers. The key never contains a
/// bearer secret: API-key callers resolve to their mapped user id when known,
/// otherwise a hash; unsigned demo callers use their `userId`.
pub(crate) fn user_key(user: u64) -> String {
    format!("user:{user}")
}

pub(crate) fn key_header(input: Option<&str>) -> Option<String> {
    input
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|raw| {
            format!(
                "key:{}",
                &blake3::hash(raw.as_bytes()).to_hex().to_string()[..16]
            )
        })
}

pub(crate) fn request_key(
    api_key: Option<&str>,
    mapped_user: Option<u64>,
    query_user: Option<u64>,
) -> String {
    if let Some(user) = mapped_user.or(query_user) {
        return user_key(user);
    }
    if let Some(key) = key_header(api_key) {
        return key;
    }
    "public".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn counters_share_weight_and_order_windows_and_escalate_to_teapot() {
        let limiter = RateLimiter::isolated(5, 2, 4);
        let first = limiter.charge("user:7", 3, 1).unwrap();
        assert_eq!(3, first.weight_used);
        assert_eq!(1, first.orders_10s);
        let second = limiter.charge("user:7", 2, 1).unwrap();
        assert_eq!(5, second.weight_used);
        assert_eq!(2, second.orders_10s);
        // A different identity has its own bucket.
        let other = limiter.charge("user:8", 5, 2).unwrap();
        assert_eq!(5, other.weight_used);
        // Weight exhaustion: first 429, repeated violation 418.
        let rate = limiter.charge("user:7", 1, 0).unwrap_err();
        assert_eq!(StatusCode::TOO_MANY_REQUESTS, rate.status);
        assert_eq!(-1003, rate.code);
        let teapot = limiter.charge("user:7", 1, 0).unwrap_err();
        assert_eq!(StatusCode::IM_A_TEAPOT, teapot.status);
        assert_eq!(-1003, teapot.code);
        // Order limit: 10s count was already 2 at the limit.
        let orders = limiter.charge("user:8", 0, 1).unwrap_err();
        assert_eq!(-1015, orders.code);
        assert_eq!(StatusCode::TOO_MANY_REQUESTS, orders.status);
        let response = orders.into_response();
        assert_eq!(StatusCode::TOO_MANY_REQUESTS, response.status());
        assert!(response.headers().contains_key("x-mbx-used-weight-1m"));
        assert!(response.headers().contains_key("x-mbx-order-count-10s"));
        assert!(response.headers().contains_key("x-mbx-order-count-1m"));
        assert_eq!(
            "1",
            response
                .headers()
                .get("Retry-After")
                .unwrap()
                .to_str()
                .unwrap()
        );
    }

    #[test]
    fn snapshot_reads_without_charging() {
        let limiter = RateLimiter::isolated(10, 5, 5);
        let usage = limiter.snapshot("user:9");
        assert_eq!(0, usage.weight_used);
        assert_eq!(0, usage.orders_10s);
        limiter.charge("user:9", 2, 1).unwrap();
        let usage = limiter.snapshot("user:9");
        assert_eq!(2, usage.weight_used);
        assert_eq!(1, usage.orders_10s);
        assert_eq!(1, usage.orders_1m);
    }

    #[test]
    fn keys_are_scoped_and_hashed() {
        assert_eq!("user:7", request_key(None, Some(7), None));
        assert_eq!("user:7", request_key(Some("k"), None, Some(7)));
        let hashed = request_key(Some("secret"), None, None);
        assert!(hashed.starts_with("key:"));
        assert!(!hashed.contains("secret"));
        assert_eq!("public", request_key(None, None, None));
        let _: Value = serde_json::json!({});
    }
}
