//! Process-level drain contract: on SIGTERM the BFF flips `/ready` to 503,
//! rejects new non-probe requests with a retryable 503, closes private
//! WebSockets with 1012 and exits cleanly before the pod grace period.

use std::io::Read;
use std::io::Write;
use std::net::SocketAddr;
use std::net::TcpListener;
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::Child;
use std::process::Command;
use std::process::Stdio;
use std::time::Duration;
use std::time::Instant;

const DRAIN_DELAY_MS: u64 = 2_000;

struct TempTargets {
    dir: PathBuf,
    file: PathBuf,
}

impl TempTargets {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "order-system-drain-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |value| value.as_nanos())
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let file = dir.join("targets.json");
        std::fs::write(
            &file,
            r#"{
  "catalogRevision": 1,
  "targets": [
    {"id": "spot", "label": "Spot", "engine": "127.0.0.1:1", "engineId": 1, "product": "spot"}
  ]
}"#,
        )
        .expect("write targets file");
        Self { dir, file }
    }
}

impl Drop for TempTargets {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Response {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("local addr").port()
}

fn read_response(stream: &mut TcpStream) -> std::io::Result<Response> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break position + 4;
        }
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "connection closed before response headers",
            ));
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    let head = String::from_utf8_lossy(&buffer[..header_end - 4]).to_string();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let mut headers = Vec::new();
    let mut content_length = None;
    for line in lines {
        if let Some((key, value)) = line.split_once(':') {
            let key = key.trim().to_string();
            let value = value.trim().to_string();
            if key.eq_ignore_ascii_case("content-length") {
                content_length = value.parse::<usize>().ok();
            }
            headers.push((key, value));
        }
    }
    let mut body = buffer[header_end..].to_vec();
    if let Some(length) = content_length {
        while body.len() < length {
            let read = stream.read(&mut chunk)?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..read]);
        }
        body.truncate(length);
    }
    Ok(Response {
        status,
        headers,
        body: String::from_utf8_lossy(&body).to_string(),
    })
}

fn http_get(addr: SocketAddr, path: &str, timeout: Duration) -> std::io::Result<Response> {
    let mut stream = TcpStream::connect_timeout(&addr, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )?;
    stream.flush()?;
    read_response(&mut stream)
}

fn wait_for_ready(addr: SocketAddr, deadline: Instant) -> Response {
    let mut last_error = String::new();
    while Instant::now() < deadline {
        match http_get(addr, "/ready", Duration::from_millis(500)) {
            Ok(response) if response.status == 200 => return response,
            Ok(response) => {
                last_error = format!("status {} body {}", response.status, response.body)
            }
            Err(error) => last_error = error.to_string(),
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("health listener {addr} never became ready: {last_error}");
}

fn wait_for_port(addr: SocketAddr, deadline: Instant) {
    while Instant::now() < deadline {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("listener {addr} never accepted connections");
}

struct WsClient {
    stream: TcpStream,
}

impl WsClient {
    fn connect(addr: SocketAddr, path: &str) -> Self {
        let mut stream =
            TcpStream::connect_timeout(&addr, Duration::from_secs(2)).expect("connect ws");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("read timeout");
        stream
            .set_write_timeout(Some(Duration::from_secs(2)))
            .expect("write timeout");
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )
        .expect("write handshake");
        stream.flush().expect("flush handshake");
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).expect("read handshake");
            head.push(byte[0]);
            assert!(head.len() < 8192, "handshake response too large");
        }
        let text = String::from_utf8_lossy(&head);
        let status = text.lines().next().unwrap_or_default();
        assert!(status.contains("101"), "websocket upgrade failed: {status}");
        Self { stream }
    }

    fn read_frame(&mut self) -> std::io::Result<(u8, Vec<u8>)> {
        let mut header = [0u8; 2];
        self.stream.read_exact(&mut header)?;
        let opcode = header[0] & 0x0f;
        let masked = header[1] & 0x80 != 0;
        let mut length = u64::from(header[1] & 0x7f);
        if length == 126 {
            let mut extended = [0u8; 2];
            self.stream.read_exact(&mut extended)?;
            length = u64::from(u16::from_be_bytes(extended));
        } else if length == 127 {
            let mut extended = [0u8; 8];
            self.stream.read_exact(&mut extended)?;
            length = u64::from_be_bytes(extended);
        }
        assert!(length <= 1024 * 1024, "unexpected frame size {length}");
        let mut mask = [0u8; 4];
        if masked {
            self.stream.read_exact(&mut mask)?;
        }
        let mut payload = vec![0u8; length as usize];
        self.stream.read_exact(&mut payload)?;
        if masked {
            for (index, byte) in payload.iter_mut().enumerate() {
                *byte ^= mask[index % 4];
            }
        }
        Ok((opcode, payload))
    }

    fn wait_for_close(&mut self) -> (u16, String) {
        loop {
            let (opcode, payload) = self.read_frame().expect("read websocket frame");
            match opcode {
                8 => {
                    assert!(payload.len() >= 2, "close frame without status code");
                    let code = u16::from_be_bytes([payload[0], payload[1]]);
                    let reason = String::from_utf8_lossy(&payload[2..]).to_string();
                    return (code, reason);
                }
                1 | 9 | 10 => continue,
                other => panic!("unexpected websocket opcode {other}"),
            }
        }
    }
}

fn send_sigterm(pid: u32) {
    let status = Command::new("kill")
        .arg("-TERM")
        .arg(pid.to_string())
        .status()
        .expect("run kill");
    assert!(status.success(), "kill -TERM failed");
}

fn wait_for_exit(child: &mut Child, timeout: Duration) -> std::process::ExitStatus {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait().expect("try_wait") {
            Some(status) => return status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                panic!("order system did not exit within {timeout:?}");
            }
            None => std::thread::sleep(Duration::from_millis(25)),
        }
    }
}

#[test]
fn sigterm_drains_ready_rejects_new_requests_closes_sockets_and_exits_zero() {
    let targets = TempTargets::new();
    let main_addr = SocketAddr::from(([127, 0, 0, 1], free_port()));
    let health_addr = SocketAddr::from(([127, 0, 0, 1], free_port()));
    let mut child = Command::new(env!("CARGO_BIN_EXE_matchengine-raft-demo"))
        .arg("--addr")
        .arg(main_addr.to_string())
        .arg("--health-addr")
        .arg(health_addr.to_string())
        .arg("--workers")
        .arg("1")
        .arg("--targets")
        .arg(&targets.file)
        .arg("--drain-delay-ms")
        .arg(DRAIN_DELAY_MS.to_string())
        .arg("--shutdown-timeout-ms")
        .arg("5000")
        .env_remove("ORDER_TARGETS")
        .env_remove("ORDER_OPTIONS_TARGETS")
        .env_remove("ORDER_HEALTH_ADDR")
        .env_remove("ORDER_REQUIRE_SHARED_LISTEN_KEYS")
        .env_remove("ORDER_ENTRY_MODE")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn order system binary");
    let pid = child.id();
    let deadline = Instant::now() + Duration::from_secs(10);
    let ready = wait_for_ready(health_addr, deadline);
    assert!(ready.body.contains("\"ready\":true"), "{}", ready.body);
    wait_for_port(main_addr, deadline);

    // An unkeyed desk private socket exercises the limiter's drain broadcast
    // (no listen key or ledger is needed).
    let mut socket = WsClient::connect(main_addr, "/api/v1/private/stream?product=spot&user_id=7");

    send_sigterm(pid);
    let drain_deadline = Instant::now() + Duration::from_millis(DRAIN_DELAY_MS + 1_500);
    let mut draining = false;
    while Instant::now() < drain_deadline {
        let response = http_get(health_addr, "/ready", Duration::from_millis(500))
            .expect("probe draining readiness");
        if response.status == 503 && response.body.contains("\"draining\":true") {
            draining = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        draining,
        "/ready did not flip to 503 draining after SIGTERM"
    );
    let health = http_get(health_addr, "/health", Duration::from_millis(500))
        .expect("probe liveness during drain");
    assert_eq!(200, health.status, "{}", health.body);
    assert_eq!("{\"status\":\"ok\"}", health.body);

    // New non-probe requests during the drain window get a retryable 503
    // envelope rather than a dropped connection.
    let rejected =
        http_get(main_addr, "/api/v1/backends", Duration::from_secs(1)).expect("draining request");
    assert_eq!(503, rejected.status, "{}", rejected.body);
    assert_eq!(Some("1"), rejected.header("retry-after"));
    let body: serde_json::Value = serde_json::from_str(&rejected.body).expect("json error");
    assert_eq!(-1001, body["code"]);
    assert_eq!("draining", body["kind"]);
    assert_eq!(true, body["retryable"]);

    let (code, reason) = socket.wait_for_close();
    assert_eq!(1012, code);
    assert_eq!("server draining; reconnect", reason);

    let started = Instant::now();
    let status = wait_for_exit(
        &mut child,
        Duration::from_millis(DRAIN_DELAY_MS + 5_000 + 1_500),
    );
    assert!(status.success(), "exit status {status:?}");
    assert!(
        started.elapsed() < Duration::from_secs(7),
        "process took {:?} to exit after drain",
        started.elapsed()
    );
}
