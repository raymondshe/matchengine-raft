//! Shared tonic endpoint profile for service-to-service gRPC clients.
//!
//! Ledger API, engine API and worker clients are long-lived channels. A bare
//! [`Endpoint`] has no request timeout, no HTTP/2 keepalive and no TCP
//! keepalive, so a pod roll that leaves a half-open connection can pin a
//! client to a dead peer until the process restarts. This module centralizes
//! the profile used by every ledger/engine client:
//!
//! - request timeout (default 5 s);
//! - connect timeout (default 2 s);
//! - HTTP/2 keepalive every 5 s with a 3 s timeout, including while idle, so
//!   a dead connection is detected and tonic reconnects;
//! - TCP keepalive (30 s idle, 10 s interval, 3 retries);
//! - `TCP_NODELAY`.
//!
//! The client still owns leader discovery and channel eviction; this profile
//! only ensures a cached channel cannot stay silently hung.

use std::time::Duration;

use tonic::transport::Channel;
use tonic::transport::Endpoint;

/// Timeout applied to one unary RPC (also bounds long-poll calls, matching the
/// existing 5 s ledger/engine client contract).
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// Timeout applied to establishing a new TCP/HTTP2 connection.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// HTTP/2 PING cadence for idle and active connections.
pub const DEFAULT_HTTP2_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);
/// Time to wait for a PING ACK before declaring the connection dead.
pub const DEFAULT_HTTP2_KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(3);
/// Idle time before the kernel starts TCP keepalive probes.
pub const DEFAULT_TCP_KEEPALIVE: Duration = Duration::from_secs(30);
/// Interval between TCP keepalive probes.
pub const DEFAULT_TCP_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);
/// Number of failed TCP keepalive probes before the connection is dropped.
pub const DEFAULT_TCP_KEEPALIVE_RETRIES: u32 = 3;

/// Configuration for one tonic endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GrpcClientProfile {
    pub request_timeout: Duration,
    pub connect_timeout: Duration,
    pub http2_keepalive_interval: Duration,
    pub http2_keepalive_timeout: Duration,
    pub tcp_keepalive: Duration,
    pub tcp_keepalive_interval: Duration,
    pub tcp_keepalive_retries: u32,
    pub tcp_nodelay: bool,
}

impl Default for GrpcClientProfile {
    fn default() -> Self {
        Self {
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            http2_keepalive_interval: DEFAULT_HTTP2_KEEPALIVE_INTERVAL,
            http2_keepalive_timeout: DEFAULT_HTTP2_KEEPALIVE_TIMEOUT,
            tcp_keepalive: DEFAULT_TCP_KEEPALIVE,
            tcp_keepalive_interval: DEFAULT_TCP_KEEPALIVE_INTERVAL,
            tcp_keepalive_retries: DEFAULT_TCP_KEEPALIVE_RETRIES,
            tcp_nodelay: true,
        }
    }
}

impl GrpcClientProfile {
    pub const fn new() -> Self {
        Self {
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            http2_keepalive_interval: DEFAULT_HTTP2_KEEPALIVE_INTERVAL,
            http2_keepalive_timeout: DEFAULT_HTTP2_KEEPALIVE_TIMEOUT,
            tcp_keepalive: DEFAULT_TCP_KEEPALIVE,
            tcp_keepalive_interval: DEFAULT_TCP_KEEPALIVE_INTERVAL,
            tcp_keepalive_retries: DEFAULT_TCP_KEEPALIVE_RETRIES,
            tcp_nodelay: true,
        }
    }

    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout.max(Duration::from_millis(1));
        self
    }

    pub fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout.max(Duration::from_millis(1));
        self
    }

    pub fn with_http2_keepalive(mut self, interval: Duration, timeout: Duration) -> Self {
        self.http2_keepalive_interval = interval.max(Duration::from_millis(1));
        self.http2_keepalive_timeout = timeout.max(Duration::from_millis(1));
        self
    }

    pub fn with_tcp_keepalive(mut self, idle: Duration, interval: Duration, retries: u32) -> Self {
        self.tcp_keepalive = idle.max(Duration::from_millis(1));
        self.tcp_keepalive_interval = interval.max(Duration::from_millis(1));
        self.tcp_keepalive_retries = retries.max(1);
        self
    }

    /// Builds a tonic endpoint with request/connect timeouts, HTTP/2 keepalive
    /// while idle, TCP keepalive and `TCP_NODELAY`.
    pub fn endpoint(&self, uri: &str) -> Result<Endpoint, String> {
        let uri = normalize_http_uri(uri);
        let endpoint = Endpoint::from_shared(uri)
            .map_err(|error| error.to_string())?
            .timeout(self.request_timeout)
            .connect_timeout(self.connect_timeout)
            .tcp_nodelay(self.tcp_nodelay)
            .tcp_keepalive(Some(self.tcp_keepalive))
            .tcp_keepalive_interval(Some(self.tcp_keepalive_interval))
            .tcp_keepalive_retries(Some(self.tcp_keepalive_retries))
            .http2_keep_alive_interval(self.http2_keepalive_interval)
            .keep_alive_timeout(self.http2_keepalive_timeout)
            .keep_alive_while_idle(true);
        Ok(endpoint)
    }

    /// Builds a lazy tonic channel; the first RPC opens the connection and
    /// tonic reconnects after a keepalive timeout or transport failure.
    pub fn channel(&self, uri: &str) -> Result<Channel, String> {
        Ok(self.endpoint(uri)?.connect_lazy())
    }
}

/// Normalizes `host:port` and `http(s)://...` endpoints to an HTTP URI.
pub fn normalize_http_uri(uri: &str) -> String {
    let uri = uri.trim();
    if uri.contains("://") {
        uri.to_string()
    } else {
        format!("http://{uri}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_host_port_and_preserves_schemes() {
        assert_eq!(
            normalize_http_uri(" 127.0.0.1:7200 "),
            "http://127.0.0.1:7200"
        );
        assert_eq!(
            normalize_http_uri("http://ledger:7200"),
            "http://ledger:7200"
        );
        assert_eq!(
            normalize_http_uri("https://ledger.example:7443"),
            "https://ledger.example:7443"
        );
    }

    #[test]
    fn builds_a_keepalive_endpoint_and_rejects_invalid_uri() {
        let profile = GrpcClientProfile::default();
        let endpoint = profile.endpoint("127.0.0.1:7200").expect("valid endpoint");
        assert_eq!(endpoint.uri().to_string(), "http://127.0.0.1:7200/");
        assert!(profile.endpoint("http://[::1").is_err());
    }

    #[test]
    fn profile_overrides_clamp_to_positive_values() {
        let profile = GrpcClientProfile::new()
            .with_request_timeout(Duration::ZERO)
            .with_connect_timeout(Duration::ZERO)
            .with_http2_keepalive(Duration::ZERO, Duration::ZERO)
            .with_tcp_keepalive(Duration::ZERO, Duration::ZERO, 0);
        assert_eq!(profile.request_timeout, Duration::from_millis(1));
        assert_eq!(profile.connect_timeout, Duration::from_millis(1));
        assert_eq!(profile.http2_keepalive_interval, Duration::from_millis(1));
        assert_eq!(profile.http2_keepalive_timeout, Duration::from_millis(1));
        assert_eq!(profile.tcp_keepalive, Duration::from_millis(1));
        assert_eq!(profile.tcp_keepalive_interval, Duration::from_millis(1));
        assert_eq!(profile.tcp_keepalive_retries, 1);
    }
}
