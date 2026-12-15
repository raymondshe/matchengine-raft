//! `/health`, `/ready` and `/metrics` on the perp-ledger status listener, plus
//! a real-binary SIGTERM drain check.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_perp_ledger::PerpCommand;
use matchengine_perp_ledger::PerpLogStore;
use matchengine_perp_ledger::PerpRaft;
use matchengine_perp_ledger::PerpStateMachine;
use matchengine_perp_ledger::api;
use matchengine_perp_ledger::client::ClientError;
use matchengine_perp_ledger::client::PerpLedgerClient;
use matchengine_perp_ledger::network::NoopNetworkFactory;
use matchengine_perp_ledger::read_budget::ReadBudget;
use matchengine_perp_ledger::read_budget::ReadBudgetConfig;
use matchengine_perp_ledger::status;
use matchengine_raft::order_book::Fixed;
use openraft::BasicNode;
use openraft::async_runtime::WatchReceiver;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "matchengine-perp-status-{label}-{}-{stamp}-{}",
        std::process::id(),
        NEXT_DIR.fetch_add(1, Ordering::Relaxed)
    ))
}

async fn spawn_node() -> (PerpRaft, PerpStateMachine, PathBuf) {
    let dir = unique_dir("raft");
    std::fs::create_dir_all(&dir).unwrap();
    let log =
        PerpLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = PerpStateMachine::open(dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "perp-status-test".to_string(),
        election_timeout_min: 200,
        election_timeout_max: 400,
        heartbeat_interval: 75,
        enable_pre_vote: Some(true),
        snapshot_policy: openraft::SnapshotPolicy::Never,
        ..Default::default()
    };
    let config = Arc::new(config.validate().unwrap());
    let raft = openraft::Raft::new(1, config, NoopNetworkFactory, log, state_machine.clone())
        .await
        .unwrap();
    (raft, state_machine, dir)
}

async fn fetch(addr: SocketAddr, path: &str) -> String {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nHost: perp-ledger\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    String::from_utf8_lossy(&response).into_owned()
}

async fn fetch_until(addr: SocketAddr, path: &str, needle: &str, label: &str) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(mut stream) = TcpStream::connect(addr).await {
            let request =
                format!("GET {path} HTTP/1.1\r\nHost: perp-ledger\r\nConnection: close\r\n\r\n");
            if stream.write_all(request.as_bytes()).await.is_ok() {
                let mut response = Vec::new();
                let _ = stream.read_to_end(&mut response).await;
                let text = String::from_utf8_lossy(&response).into_owned();
                if text.contains(needle) {
                    return text;
                }
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{label} did not become visible at {addr}{path}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn wait_for_leader(raft: &PerpRaft) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if raft.metrics().borrow_watched().current_leader == Some(1) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "perp ledger did not elect a leader"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_ready_and_metrics_report_the_perp_raft_state() {
    let (raft, state_machine, dir) = spawn_node().await;
    let status = status::spawn(raft.clone(), state_machine, "127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();

    let health = fetch(status.addr, "/health").await;
    assert!(health.contains("200 OK"), "{health}");
    let before = fetch(status.addr, "/ready").await;
    assert!(before.contains("503 Service Unavailable"), "{before}");

    raft.initialize(BTreeMap::from([(1, BasicNode::new("127.0.0.1:1"))]))
        .await
        .unwrap();
    wait_for_leader(&raft).await;
    let ready = fetch_until(status.addr, "/ready", "200 OK", "readiness").await;
    assert!(ready.contains("applied="), "{ready}");

    raft.client_write(PerpCommand::CreditCollateral {
        transfer_id: 1,
        user: 7,
        asset: 2,
        amount: Fixed::from_units(100),
    })
    .await
    .unwrap();
    let metrics = fetch_until(status.addr, "/metrics", "perp_state_seq 1", "state seq 1").await;
    for key in [
        "perp_raft_term",
        "perp_raft_last_applied",
        "perp_raft_has_leader 1",
        "perp_raft_voters 1",
        "perp_accounts",
        "perp_pending_outbox 0",
        "perp_submit_batches",
        "perp_await_pending_waits",
    ] {
        assert!(metrics.contains(key), "missing {key}:\n{metrics}");
    }
    // The read-only console shares the status listener and exposes no writes.
    let console = fetch(status.addr, "/console/").await;
    assert!(
        console.contains("200 OK") && console.contains("Read-only Console"),
        "{console}"
    );
    let summary = fetch(status.addr, "/console/api/summary").await;
    assert!(summary.contains("200 OK"), "{summary}");
    assert!(summary.contains("\"product\":\"perp\""), "{summary}");
    assert!(summary.contains("\"owner\""), "{summary}");
    let account = fetch(status.addr, "/console/api/lookup?key=account:7:2").await;
    assert!(
        account.contains("200 OK") && account.contains("\"available\""),
        "{account}"
    );
    let bad = fetch(status.addr, "/console/api/lookup?key=nope").await;
    assert!(bad.contains("400 Bad Request"), "{bad}");

    raft.shutdown().await.unwrap();
    let stopped = loop {
        let health = fetch(status.addr, "/health").await;
        if health.contains("503 Service Unavailable") {
            break health;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert!(stopped.contains("raft stopped"), "{stopped}");
    let not_ready = fetch(status.addr, "/ready").await;
    assert!(not_ready.contains("503 Service Unavailable"), "{not_ready}");

    status.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_budget_admits_point_reads_and_rejects_over_budget_pages() {
    let (raft, state_machine, dir) = spawn_node().await;
    let budget = Arc::new(ReadBudget::new(ReadBudgetConfig {
        max_inflight_reads: 2,
        max_inflight_units: 4,
        units_per_sec: 0,
    }));
    let api = api::spawn_at_with_read_budget(
        raft.clone(),
        state_machine.clone(),
        "127.0.0.1:0".parse().unwrap(),
        1,
        Arc::clone(&budget),
    )
    .await
    .unwrap();
    let status = status::spawn_with_read_budget(
        raft.clone(),
        state_machine,
        "127.0.0.1:0".parse().unwrap(),
        budget,
    )
    .await
    .unwrap();
    let client = PerpLedgerClient::connect_lazy_uri(&api.addr.to_string()).unwrap();

    // Point reads cost one unit and fit the cell budget.
    let account = client.account(7, 2).await.unwrap();
    assert_eq!(account.available, Fixed::ZERO);
    let account = client.account(7, 2).await.unwrap();
    assert_eq!(account.held, Fixed::ZERO);

    // A 4096-row triggerable page costs 65 units and is rejected before it
    // reaches the state machine. Aggregate operator reads are also weighted.
    let error = client
        .triggerable(1, Fixed::from_units(100), 4096)
        .await
        .expect_err("page over the unit budget must be rejected");
    match error {
        ClientError::Status(status) => {
            assert_eq!(status.code(), tonic::Code::ResourceExhausted);
            assert!(status.message().contains("read budget"), "{status}");
            assert_eq!(
                status
                    .metadata()
                    .get("retry-after-ms")
                    .and_then(|value| value.to_str().ok()),
                Some("10")
            );
        }
        other => panic!("expected ResourceExhausted, got {other:?}"),
    }
    let error = client
        .read_json("stats")
        .await
        .expect_err("aggregate read over the unit budget must be rejected");
    assert!(matches!(
        error,
        ClientError::Status(status) if status.code() == tonic::Code::ResourceExhausted
    ));

    let metrics = fetch_until(
        status.addr,
        "/metrics",
        "perp_read_budget_admitted 2",
        "read budget admitted",
    )
    .await;
    for line in [
        "perp_read_budget_requests_limit 2",
        "perp_read_budget_units_limit 4",
        "perp_read_budget_units_per_sec 0",
        "perp_read_budget_inflight_reads 0",
        "perp_read_budget_peak_reads 1",
        "perp_read_budget_inflight_units 0",
        "perp_read_budget_peak_units 1",
        "perp_read_budget_admitted 2",
        "perp_read_budget_rejected 2",
    ] {
        assert!(metrics.contains(line), "missing {line}:\n{metrics}");
    }
    let summary = fetch(status.addr, "/console/api/summary").await;
    assert!(
        summary.contains("200 OK") && summary.contains("\"read_budget\""),
        "{summary}"
    );

    api.shutdown().await;
    status.shutdown().await;
    raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sigterm_drains_the_real_binary_within_two_seconds() {
    let dir = unique_dir("bin");
    std::fs::create_dir_all(&dir).unwrap();
    let status_addr: SocketAddr = "127.0.0.1:25043".parse().unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_perp-ledger"))
        .args([
            "--id",
            "1",
            "--api-addr",
            "127.0.0.1:25041",
            "--raft-addr",
            "127.0.0.1:25042",
            "--status-addr",
            "127.0.0.1:25043",
            "--data-dir",
            dir.to_str().unwrap(),
            "--instance-prefix",
            "status-bin",
            "--snapshot-interval-ms",
            "0",
            "--init",
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn perp-ledger");

    let health = fetch_until(status_addr, "/health", "200 OK", "binary health").await;
    assert!(health.contains("ok"), "{health}");
    ready_until_leader(status_addr).await;

    let pid = child.id();
    let term = std::process::Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .expect("send SIGTERM");
    assert!(term.success(), "kill -TERM failed");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait().expect("wait for perp-ledger") {
            Some(exit) => {
                assert!(exit.success(), "perp-ledger exited with {exit}");
                break;
            }
            None if tokio::time::Instant::now() >= deadline => {
                let _ = std::process::Command::new("kill")
                    .args(["-KILL", &pid.to_string()])
                    .status();
                panic!("perp-ledger did not exit within 2s of SIGTERM");
            }
            None => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

async fn ready_until_leader(addr: SocketAddr) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let ready = fetch(addr, "/ready").await;
        if ready.contains("200 OK") {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "perp-ledger never became ready: {ready}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}
