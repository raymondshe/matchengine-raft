//! Request correlation IDs for the manager edge.
//!
//! The middleware accepts a well-formed inbound `X-Request-ID` (for a proxy or
//! client that already has one), otherwise it generates a 128-bit request ID.
//! The ID is echoed in the response, attached to every structured request log,
//! stored on audit entries, added to error bodies, and inserted into the
//! inbound headers so the engine/ledger console proxies forward it upstream.

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const HEADER: &str = "x-request-id";

tokio::task_local! {
    static CURRENT: String;
}

/// The request ID for the current task, if this is an HTTP request.
pub fn current() -> Option<String> {
    CURRENT.try_with(Clone::clone).ok()
}

/// Audit fallback for work that is not tied to an HTTP request.
pub fn current_or_system() -> String {
    current().unwrap_or_else(|| "system".to_string())
}

/// Run `future` with `id` as the task-local correlation ID.
pub async fn scope<F: Future>(id: String, future: F) -> F::Output {
    CURRENT.scope(id, future).await
}

/// Generate a compact, collision-resistant request ID.
///
/// The process id and monotonic sequence keep IDs distinct within a manager;
/// the timestamp input keeps them distinct across restarts and replicas. The
/// ID is intentionally opaque, not a capability or a secret.
pub fn generate() -> String {
    static SEQUENCE: AtomicU64 = AtomicU64::new(1);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let mut input = [0u8; 32];
    input[..16].copy_from_slice(&now.as_nanos().to_le_bytes());
    input[16..20].copy_from_slice(&std::process::id().to_le_bytes());
    input[20..28].copy_from_slice(&sequence.to_le_bytes());
    let digest = blake3::hash(&input);
    format!("req-{}", &digest.to_hex()[..32])
}

/// Accept only a bounded, log/header-safe client-provided correlation ID.
pub fn valid(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_ids_are_bounded_and_unique() {
        let first = generate();
        let second = generate();
        assert!(valid(&first));
        assert!(valid(&second));
        assert_ne!(first, second);
        assert!(first.starts_with("req-"));
    }

    #[test]
    fn client_ids_are_validated() {
        assert!(valid("trace-123"));
        assert!(valid("01J8Z4C0K5:abc.def_ghi"));
        assert!(!valid(""));
        assert!(!valid("has spaces"));
        assert!(!valid("line\nbreak"));
        assert!(!valid(&"x".repeat(129)));
    }
}
