//! Shared helpers for the cluster integration tests.

use std::fmt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Child;
use std::process::Command;
use std::process::Stdio;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_raft::MatchEngineTypeConfig;
use openraft::type_config::TypeConfigExt;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Scales every wait deadline in the cluster tests. CI runners are markedly
/// slower and more contended than a dev laptop (a full run takes ~80 s there
/// versus ~33 s locally), so short fixed deadlines produce spurious failures
/// even though the cluster eventually converges. Set to `3` in CI; local runs
/// keep the default of `1` and stay fast.
pub const TIMEOUT_SCALE_ENV: &str = "MATCHENGINE_TEST_TIMEOUT_SCALE";

/// Returns a wait deadline with the CI timeout scale applied.
pub fn wait_secs(base: u64) -> Duration {
    let scale = std::env::var(TIMEOUT_SCALE_ENV)
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value >= 1 && *value <= 10)
        .unwrap_or(1);
    Duration::from_secs(base.saturating_mul(scale))
}

/// Environment variable that shifts every integration-test port.
pub const PORT_OFFSET_ENV: &str = "MATCHENGINE_TEST_PORT_OFFSET";

/// Offset added to the HTTP base port and the derived gRPC port.
pub fn port_offset() -> u16 {
    match std::env::var(PORT_OFFSET_ENV) {
        Ok(value) => value.parse().unwrap_or_else(|_| {
            panic!("{PORT_OFFSET_ENV} must be a non-negative integer, got {value:?}")
        }),
        Err(_) => 0,
    }
}

fn shifted(port: u32) -> u16 {
    let port = port + u32::from(port_offset());
    u16::try_from(port)
        .unwrap_or_else(|_| panic!("test port {port} exceeds 65535; lower {PORT_OFFSET_ENV}"))
}

/// Returns the loopback HTTP address for a test's base port.
pub fn http_addr(base: u16) -> String {
    format!("127.0.0.1:{}", shifted(u32::from(base)))
}

/// Returns the derived loopback gRPC address for a test's base HTTP port.
pub fn raft_addr(base: u16) -> String {
    format!("127.0.0.1:{}", shifted(u32::from(base) + 1000))
}

/// Returns an HTTP URL for a test's base port.
pub fn http_url(base: u16) -> String {
    format!("http://{}", http_addr(base))
}

/// Returns a gRPC URL for a test's base HTTP port.
pub fn raft_url(base: u16) -> String {
    format!("http://{}", raft_addr(base))
}

/// A test's base HTTP port, rendered as an address or URL with the global
/// `MATCHENGINE_TEST_PORT_OFFSET` applied.
///
/// Tests keep one `const ADDR: TestAddr = TestAddr::new(21933)` and use it in
/// `format!`/`.to_string()` as before; the offset is applied at render time, so
/// two test processes can run concurrently without editing every call site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TestAddr(u16);

impl TestAddr {
    /// Creates a test address from its unshifted HTTP base port.
    pub const fn new(base: u16) -> Self {
        Self(base)
    }

    /// The shifted loopback HTTP address.
    pub fn http(self) -> String {
        http_addr(self.0)
    }

    /// The shifted loopback gRPC address.
    pub fn raft(self) -> String {
        raft_addr(self.0)
    }

    /// The shifted HTTP URL.
    pub fn http_url(self) -> String {
        http_url(self.0)
    }

    /// The shifted gRPC URL.
    pub fn raft_url(self) -> String {
        raft_url(self.0)
    }
}

impl fmt::Display for TestAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.http())
    }
}

impl From<TestAddr> for String {
    fn from(addr: TestAddr) -> Self {
        addr.http()
    }
}

/// A unique temporary directory that is removed on drop.
///
/// Tests that start real nodes must not share a data directory across runs:
/// persisted Raft membership would make `init` fail on the next run.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "matchengine-test-{label}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Prints a standardized recovery timing line for a Raft edge-case acceptance
/// run. The line is informational and parsed by `scripts/raft-edge-acceptance.py`.
pub fn report_recovery_ms(case: &str, elapsed: Duration) {
    println!("{case} recovery_ms={:.3}", elapsed.as_secs_f64() * 1000.0);
}

/// A spawned node process that is killed and reaped when dropped.
pub struct ChildGuard(pub Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Waits until a spawned node answers `/health` successfully.
pub async fn wait_for_health(base: &str) {
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let deadline = Instant::now() + wait_secs(15);
    loop {
        if let Ok(response) = http.get(format!("{base}/health")).send().await
            && response.status().is_success()
        {
            return;
        }
        assert!(Instant::now() < deadline, "node HTTP API did not start");
        MatchEngineTypeConfig::sleep(Duration::from_millis(50)).await;
    }
}

/// Starts a real `matchengine-raft` process with every-append WAL fsync.
///
/// Tests that expect acknowledged writes to survive SIGKILL and use a
/// single-voter cluster take this path so the no-fsync four-voter floor does
/// not apply.
pub fn start_node_process(
    id: u64,
    addr: impl fmt::Display,
    data_dir: &Path,
    prefix: &str,
    envs: &[(&str, &str)],
) -> Child {
    let id = id.to_string();
    let addr = addr.to_string();
    Command::new(env!("CARGO_BIN_EXE_matchengine-raft"))
        .args([
            "--id",
            &id,
            "--http-addr",
            &addr,
            "--instance-prefix",
            prefix,
        ])
        .arg("--data-dir")
        .arg(data_dir)
        .env("RAFT_WAL_FSYNC_MS", "0")
        .envs(envs.iter().copied())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to start the matchengine-raft binary")
}

/// Starts a real `matchengine-raft` process with `RAFT_WAL_FSYNC_MS` unset.
///
/// Unset selects the binary's no-fsync production profile, which also enables
/// its four-voter floor.
pub fn start_node_process_no_fsync(
    id: u64,
    addr: impl fmt::Display,
    data_dir: &Path,
    prefix: &str,
    envs: &[(&str, &str)],
) -> Child {
    let id = id.to_string();
    let addr = addr.to_string();
    Command::new(env!("CARGO_BIN_EXE_matchengine-raft"))
        .args([
            "--id",
            &id,
            "--http-addr",
            &addr,
            "--instance-prefix",
            prefix,
        ])
        .arg("--data-dir")
        .arg(data_dir)
        .env_remove("RAFT_WAL_FSYNC_MS")
        .envs(envs.iter().copied())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to start the matchengine-raft binary")
}

/// Kills and reaps a process held in an `Option<ChildGuard>` slot.
pub fn stop_child_process(slot: &mut Option<ChildGuard>) {
    if let Some(mut child) = slot.take() {
        let _ = child.0.kill();
        let _ = child.0.wait();
    }
}
