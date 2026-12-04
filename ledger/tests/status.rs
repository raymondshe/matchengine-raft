//! `/health`, `/ready` and `/metrics` on the optional status listener.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_ledger::LedgerCommand;
use matchengine_ledger::LedgerLogStore;
use matchengine_ledger::LedgerRaft;
use matchengine_ledger::LedgerStateMachine;
use matchengine_ledger::network::NoopNetworkFactory;
use matchengine_ledger::status;
use matchengine_raft::order_book::Fixed;
use openraft::BasicNode;
use openraft::async_runtime::WatchReceiver;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

fn unique_dir() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "matchengine-ledger-status-{}-{stamp}",
        std::process::id()
    ))
}

async fn spawn_node() -> (LedgerRaft, LedgerStateMachine, PathBuf) {
    let dir = unique_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let log =
        LedgerLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = LedgerStateMachine::open(dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "ledger-status-test".to_string(),
        election_timeout_min: 300,
        election_timeout_max: 600,
        heartbeat_interval: 100,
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
    let request = format!("GET {path} HTTP/1.1\r\nHost: ledger\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    String::from_utf8_lossy(&response).into_owned()
}

async fn wait_for_leader(raft: &LedgerRaft) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if raft.metrics().borrow_watched().current_leader == Some(1) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "ledger did not elect a leader"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_ready_and_metrics_report_the_raft_state() {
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

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let ready = loop {
        let ready = fetch(status.addr, "/ready").await;
        if ready.contains("200 OK") {
            break ready;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "ledger did not become ready: {ready}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert!(ready.contains("applied="), "{ready}");
    raft.client_write(LedgerCommand::Deposit {
        user: 7,
        asset: 1,
        amount: Fixed::from_units(10),
        external_ref: 1,
    })
    .await
    .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let metrics = loop {
        let metrics = fetch(status.addr, "/metrics").await;
        if metrics.contains("ledger_seq 1") {
            break metrics;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "ledger state did not reach seq 1: {metrics}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert!(metrics.contains("ledger_raft_term"), "{metrics}");
    assert!(metrics.contains("ledger_raft_voters 1"), "{metrics}");
    // The deposit posts to the external boundary and the user, so the ledger
    // has two balance rows.
    assert!(metrics.contains("ledger_account_rows 2"), "{metrics}");
    assert!(metrics.contains("ledger_holds 0"), "{metrics}");
    assert!(metrics.contains("ledger_outbox 0"), "{metrics}");

    let console = fetch(status.addr, "/console/").await;
    assert!(console.contains("200 OK"), "{console}");
    assert!(console.contains("Ledger Raft"), "{console}");
    let node = fetch(status.addr, "/console/api/node").await;
    assert!(node.contains("200 OK"), "{node}");
    assert!(node.contains("\"nodeId\":1"), "{node}");
    assert!(node.contains("\"ledger\""), "{node}");
    let ledger = fetch(status.addr, "/console/api/ledger").await;
    assert!(ledger.contains("200 OK"), "{ledger}");
    assert!(ledger.contains("\"accounts\""), "{ledger}");
    assert!(ledger.contains("\"internalAccounts\""), "{ledger}");
    assert!(ledger.contains("\"owner\":\"external\""), "{ledger}");
    assert!(ledger.contains("\"cursors\""), "{ledger}");
    let actions = fetch(status.addr, "/console/api/actions").await;
    assert!(actions.contains("200 OK"), "{actions}");
    assert!(actions.contains("[]"), "{actions}");
    let redirect = fetch(status.addr, "/console").await;
    assert!(
        redirect.contains("308 Permanent Redirect") || redirect.contains("301 Moved Permanently"),
        "{redirect}"
    );

    let missing = fetch(status.addr, "/missing").await;
    assert!(missing.contains("404 Not Found"), "{missing}");

    status.shutdown().await;
    raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}
