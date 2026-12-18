//! Cheap, isolated health/readiness endpoint for kubelet probes.
//!
//! The main Actix HTTP server shares its worker threads with the REST API,
//! the event/asset push hubs and the dynamic-target reloader. A burst of
//! private sockets or a slow upstream read can therefore delay a probe past
//! its timeout and restart an otherwise healthy process. When
//! `--health-addr` is configured this module serves `/health` and `/ready`
//! from a dedicated OS thread with its own listener and only reads two
//! atomics. The main `/health` and `/ready` routes stay available for local
//! workflows and compatibility.

use std::io::Read;
use std::io::Write;
use std::net::SocketAddr;
use std::net::TcpListener;
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::Duration;

const READ_TIMEOUT: Duration = Duration::from_millis(250);
const WRITE_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_REQUEST_BYTES: usize = 8 * 1024;

/// Shared process readiness state. Only atomic reads are on the probe path.
pub struct HealthState {
    targets: AtomicUsize,
    draining: AtomicBool,
    rejected_draining: AtomicU64,
    drained_sockets: AtomicU64,
}

impl HealthState {
    pub fn new(targets: usize) -> Arc<Self> {
        Arc::new(Self {
            targets: AtomicUsize::new(targets),
            draining: AtomicBool::new(false),
            rejected_draining: AtomicU64::new(0),
            drained_sockets: AtomicU64::new(0),
        })
    }

    pub fn set_targets(&self, targets: usize) {
        self.targets.store(targets, Ordering::Release);
    }

    pub fn targets(&self) -> usize {
        self.targets.load(Ordering::Acquire)
    }

    /// Starts the graceful drain: readiness fails immediately while liveness
    /// stays healthy so kubelet does not restart the terminating pod.
    pub fn begin_drain(&self) {
        self.draining.store(true, Ordering::Release);
    }

    pub fn is_draining(&self) -> bool {
        self.draining.load(Ordering::Acquire)
    }

    pub fn ready(&self) -> bool {
        self.targets() > 0 && !self.is_draining()
    }

    pub fn record_draining_rejection(&self) {
        self.rejected_draining.fetch_add(1, Ordering::Relaxed);
    }

    pub fn draining_rejections(&self) -> u64 {
        self.rejected_draining.load(Ordering::Relaxed)
    }

    pub fn record_drained_sockets(&self, count: usize) {
        self.drained_sockets
            .fetch_add(count as u64, Ordering::Relaxed);
    }

    pub fn drained_sockets(&self) -> u64 {
        self.drained_sockets.load(Ordering::Relaxed)
    }
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        404 => "Not Found",
        405 => "Method Not Allowed",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

fn response_for(method: &str, target: &str, state: &HealthState) -> (u16, String) {
    let path = target.split('?').next().unwrap_or(target);
    match (method, path) {
        ("GET", "/health") | ("HEAD", "/health") => (200, "{\"status\":\"ok\"}".to_string()),
        ("GET", "/ready") | ("HEAD", "/ready") => {
            if state.is_draining() {
                (503, "{\"ready\":false,\"draining\":true}".to_string())
            } else {
                let targets = state.targets();
                if targets > 0 {
                    (200, format!("{{\"ready\":true,\"targets\":{targets}}}"))
                } else {
                    (503, "{\"ready\":false}".to_string())
                }
            }
        }
        _ => (404, "{\"error\":\"not_found\"}".to_string()),
    }
}

fn handle_connection(mut stream: TcpStream, state: &HealthState) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let mut buffer = [0u8; MAX_REQUEST_BYTES];
    let mut read = 0usize;
    loop {
        if read == buffer.len() {
            break;
        }
        match stream.read(&mut buffer[read..]) {
            Ok(0) => break,
            Ok(bytes) => {
                read += bytes;
                if buffer[..read]
                    .windows(4)
                    .any(|window| window == b"\r\n\r\n")
                {
                    break;
                }
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.kind() == std::io::ErrorKind::TimedOut =>
            {
                break;
            }
            Err(_) => return,
        }
    }
    if read == 0 {
        return;
    }
    let request = String::from_utf8_lossy(&buffer[..read]);
    let line = request.lines().next().unwrap_or_default();
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let target = parts.next().unwrap_or_default();
    if !matches!(method, "GET" | "HEAD") {
        let body = "{\"error\":\"method_not_allowed\"}";
        let response = format!(
            "HTTP/1.1 405 Method Not Allowed\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes());
        return;
    }
    let (status, body) = response_for(method, target, state);
    let reason = reason_phrase(status);
    let content = if method == "HEAD" { "" } else { body.as_str() };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{content}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

/// Dedicated health listener running on its own thread.
pub struct HealthServer {
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<JoinHandle<()>>,
    local_addr: SocketAddr,
}

impl HealthServer {
    pub fn start(addr: &str, state: Arc<HealthState>) -> std::io::Result<Self> {
        let listener = TcpListener::bind(addr)?;
        Self::from_listener(listener, state)
    }

    pub fn from_listener(listener: TcpListener, state: Arc<HealthState>) -> std::io::Result<Self> {
        listener.set_nonblocking(true)?;
        let local_addr = listener.local_addr()?;
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread_stop = stop.clone();
        let thread = std::thread::Builder::new()
            .name("order-health".to_string())
            .spawn(move || {
                while !thread_stop.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _peer)) => handle_connection(stream, &state),
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(20)),
                    }
                }
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
            local_addr,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }
}

impl Drop for HealthServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(addr: SocketAddr, path: &str) -> (u16, String) {
        let mut stream = TcpStream::connect(addr).expect("connect health server");
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(stream, "GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let status = response
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        let body = response
            .split("\r\n\r\n")
            .nth(1)
            .unwrap_or_default()
            .to_string();
        (status, body)
    }

    #[test]
    fn dedicated_listener_answers_health_and_ready_from_atomics() {
        let state = HealthState::new(0);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let server =
            HealthServer::from_listener(listener.try_clone().unwrap(), state.clone()).unwrap();
        let addr = server.local_addr();
        let (status, body) = get(addr, "/health");
        assert_eq!(200, status);
        assert_eq!("{\"status\":\"ok\"}", body);
        let (status, body) = get(addr, "/ready");
        assert_eq!(503, status);
        assert_eq!("{\"ready\":false}", body);

        state.set_targets(148);
        let (status, body) = get(addr, "/ready");
        assert_eq!(200, status);
        assert_eq!("{\"ready\":true,\"targets\":148}", body);

        // Draining flips readiness only; liveness stays 200.
        state.begin_drain();
        assert!(!state.ready());
        let (status, body) = get(addr, "/ready");
        assert_eq!(503, status);
        assert_eq!("{\"ready\":false,\"draining\":true}", body);
        let (status, body) = get(addr, "/health");
        assert_eq!(200, status);
        assert_eq!("{\"status\":\"ok\"}", body);

        let (status, _) = get(addr, "/nope");
        assert_eq!(404, status);

        // A client that opens a socket without sending a request must not
        // prevent the next probe from completing promptly.
        let _slow = TcpStream::connect(addr).unwrap();
        let started = std::time::Instant::now();
        let (status, _) = get(addr, "/health");
        assert_eq!(200, status);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "health probe waited {:?} behind a slow client",
            started.elapsed()
        );
    }
}
