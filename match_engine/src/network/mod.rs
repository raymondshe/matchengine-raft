pub mod admission;
pub mod api;
pub mod console;
pub mod grpc;
pub mod health;
pub mod management;
#[cfg(debug_assertions)]
pub mod partition;
pub mod read_policy;

/// Ports for the Raft transport are derived from the public HTTP port so that
/// `BasicNode.addr` keeps one meaning (the API address) for every node.
pub const RAFT_PORT_OFFSET: u16 = 1000;

/// Default maximum snapshot size enforced by the builder and gRPC transport.
///
/// The snapshot builder refuses to write, retain or install a larger body; the
/// sender refuses to ship one; and the receiver streams chunks into a staging
/// file and checks the running total before each write, so a peer cannot grow
/// memory without bound. Nodes can lower or raise this with
/// `StorageConfig::max_snapshot_bytes`, but every voter must use the same value.
pub const MAX_SNAPSHOT_BYTES: usize = 256 * 1024 * 1024;

/// Derives the Raft transport address from the public API address.
///
/// A bare `host:port`, an `http://`/`https://` URI and one optional trailing
/// slash are accepted, because callers configure the same engine endpoint as
/// either form.
///
/// Examples:
/// - `127.0.0.1:21001` -> `127.0.0.1:22001`
/// - `http://127.0.0.1:21001/` -> `127.0.0.1:22001`
/// - `[::1]:21001` -> `[::1]:22001`
pub fn raft_addr_from_http(http_addr: &str) -> Result<String, String> {
    let http_addr = http_addr
        .strip_prefix("http://")
        .or_else(|| http_addr.strip_prefix("https://"))
        .unwrap_or(http_addr);
    let http_addr = http_addr.strip_suffix('/').unwrap_or(http_addr);
    let (host, port) = split_host_port(http_addr)?;
    let port = port.checked_add(RAFT_PORT_OFFSET).ok_or_else(|| {
        format!("raft port for {http_addr} exceeds 65535 with offset {RAFT_PORT_OFFSET}")
    })?;
    Ok(format!("{host}:{port}"))
}

fn split_host_port(addr: &str) -> Result<(&str, u16), String> {
    if let Some(rest) = addr.strip_prefix('[') {
        // Bracketed IPv6, e.g. `[::1]:21001`.
        let end = rest
            .find(']')
            .ok_or_else(|| format!("invalid address `{addr}`: missing `]`"))?;
        let host = &addr[..end + 2];
        let port = rest[end + 1..]
            .strip_prefix(':')
            .ok_or_else(|| format!("invalid address `{addr}`: missing port"))?;
        let port = port
            .parse::<u16>()
            .map_err(|e| format!("invalid port in `{addr}`: {e}"))?;
        return Ok((host, port));
    }

    let (host, port) = addr
        .rsplit_once(':')
        .ok_or_else(|| format!("invalid address `{addr}`: missing port"))?;
    if host.is_empty() {
        return Err(format!("invalid address `{addr}`: empty host"));
    }
    let port = port
        .parse::<u16>()
        .map_err(|e| format!("invalid port in `{addr}`: {e}"))?;
    Ok((host, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_raft_addr_for_ipv4_and_hostnames() {
        assert_eq!(
            "127.0.0.1:22001",
            raft_addr_from_http("127.0.0.1:21001").unwrap()
        );
        assert_eq!(
            "localhost:21000",
            raft_addr_from_http("localhost:20000").unwrap()
        );
    }

    #[test]
    fn derives_raft_addr_for_http_uris() {
        assert_eq!(
            "127.0.0.1:22001",
            raft_addr_from_http("http://127.0.0.1:21001").unwrap()
        );
        assert_eq!(
            "127.0.0.1:22001",
            raft_addr_from_http("http://127.0.0.1:21001/").unwrap()
        );
        assert_eq!(
            "engine.example:22001",
            raft_addr_from_http("https://engine.example:21001").unwrap()
        );
        assert_eq!(
            "[::1]:22001",
            raft_addr_from_http("http://[::1]:21001/").unwrap()
        );
    }

    #[test]
    fn derives_raft_addr_for_ipv6() {
        assert_eq!("[::1]:22001", raft_addr_from_http("[::1]:21001").unwrap());
    }

    #[test]
    fn rejects_invalid_addresses() {
        assert!(raft_addr_from_http("127.0.0.1").is_err());
        assert!(raft_addr_from_http(":21001").is_err());
        assert!(raft_addr_from_http("[::1:21001").is_err());
        assert!(raft_addr_from_http("127.0.0.1:65535").is_err());
    }
}
