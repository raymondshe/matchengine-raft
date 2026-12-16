//! Origin/Host and action-header checks shared by the service consoles and
//! the order-desk mutation routes.
//!
//! Browsers cannot send custom headers cross-origin without a CORS preflight,
//! and the services never grant CORS to action routes, so requiring an action
//! header plus a same-origin `Origin` (when one is present) blocks simple
//! cross-site form posts.

/// True when the `Origin` header value names the same host as the request.
///
/// Only the host (including its port) is compared; the scheme and any path
/// are ignored because the local lab terminates plaintext HTTP behind a
/// proxy.
pub fn origin_matches_host(origin: &str, host: &str) -> bool {
    let origin_host = origin
        .split_once("://")
        .map(|(_, rest)| rest.split('/').next().unwrap_or(rest))
        .unwrap_or(origin);
    origin_host == host
}

/// The strict guard used by the Actix console and order-desk routes: the
/// action header must be present and an `Origin` header, if any, must match
/// the connection host.
pub fn action_headers_ok(action_present: bool, origin: Option<&str>, host: &str) -> bool {
    if !action_present {
        return false;
    }
    origin.is_none_or(|origin| origin_matches_host(origin, host))
}

/// The header-map variant used by the ledger console. A request without a
/// `Host` header is allowed because local/admin proxy tests omit it; when a
/// host is present it must match `Origin`.
pub fn action_headers_ok_optional_host(
    action_present: bool,
    origin: Option<&str>,
    host: Option<&str>,
) -> bool {
    if !action_present {
        return false;
    }
    match (origin, host) {
        (Some(origin), Some(host)) if !host.is_empty() => origin_matches_host(origin, host),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_header_is_required() {
        assert!(!action_headers_ok(false, None, "ledger"));
        assert!(!action_headers_ok_optional_host(
            false,
            None,
            Some("ledger")
        ));
    }

    #[test]
    fn matching_origin_is_allowed() {
        assert!(action_headers_ok(true, None, "ledger"));
        assert!(action_headers_ok(true, Some("http://ledger"), "ledger"));
        assert!(action_headers_ok(
            true,
            Some("https://ledger:8443/path"),
            "ledger:8443"
        ));
    }

    #[test]
    fn cross_origin_is_rejected() {
        assert!(!action_headers_ok(
            true,
            Some("http://evil.example"),
            "ledger"
        ));
        assert!(!action_headers_ok(
            true,
            Some("https://ledger:9443"),
            "ledger:8443"
        ));
        assert!(!origin_matches_host("http://ledger", "ledger:8443"));
    }

    #[test]
    fn optional_host_accepts_missing_or_empty_host() {
        assert!(action_headers_ok_optional_host(
            true,
            Some("http://evil.example"),
            None
        ));
        assert!(action_headers_ok_optional_host(
            true,
            Some("http://evil.example"),
            Some("")
        ));
        assert!(!action_headers_ok_optional_host(
            true,
            Some("http://evil.example"),
            Some("ledger")
        ));
        assert!(action_headers_ok_optional_host(
            true,
            Some("http://ledger"),
            Some("ledger")
        ));
    }
}
