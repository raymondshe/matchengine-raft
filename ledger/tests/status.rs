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
use matchengine_ledger::types::OrderSide as LedgerSide;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use openraft::BasicNode;
use openraft::async_runtime::WatchReceiver;
use serde_json::json;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

fn unique_dir() -> PathBuf {
    use std::sync::atomic::AtomicU64;
    use std::sync::atomic::Ordering;

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "matchengine-ledger-status-{}-{stamp}-{}",
        std::process::id(),
        NEXT_DIR.fetch_add(1, Ordering::Relaxed)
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

async fn post_json(addr: SocketAddr, path: &str, body: serde_json::Value) -> String {
    let body = body.to_string();
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: ledger\r\nContent-Type: application/json\r\n\
         X-Console-Action: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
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
    let status = status::spawn(
        raft.clone(),
        state_machine,
        "127.0.0.1:0".parse().unwrap(),
        1,
    )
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn console_prunes_unbound_quarantined_submits_and_releases_holds() {
    let (raft, _state_machine, dir) = spawn_node().await;
    let status = status::spawn(
        raft.clone(),
        _state_machine,
        "127.0.0.1:0".parse().unwrap(),
        1,
    )
    .await
    .unwrap();
    raft.initialize(BTreeMap::from([(1, BasicNode::new("127.0.0.1:1"))]))
        .await
        .unwrap();
    wait_for_leader(&raft).await;

    raft.client_write(LedgerCommand::Deposit {
        user: 7,
        asset: 2,
        amount: Fixed::from_units(1_000),
        external_ref: 1,
    })
    .await
    .unwrap();
    let mut engine_order = Order::new(
        OrderSide::Buy,
        Fixed::from_units(100),
        Fixed::from_units(1),
        0,
    );
    engine_order.symbol_id = 1;
    raft.client_write(LedgerCommand::PlaceIntent {
        order_id: 100,
        client_key: 900,
        user: 7,
        target: 1,
        side: LedgerSide::Buy,
        base_asset: 1,
        quote_asset: 2,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        hold_id: 1_100,
        hold_asset: 2,
        hold_amount: Fixed::from_units(100),
        engine_order,
    })
    .await
    .unwrap();
    raft.client_write(LedgerCommand::QuarantineOutbox {
        order_id: 100,
        kind: matchengine_ledger::types::OutboxKind::Submit,
        reason: "engine submission evicted".to_string(),
    })
    .await
    .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let metrics = fetch(status.addr, "/metrics").await;
        if metrics.contains("ledger_outbox_quarantined_unbound 1") {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "quarantine was not visible: {metrics}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let console = fetch(status.addr, "/console/").await;
    assert!(
        console.contains("action-prune-quarantine"),
        "console page lacks the prune control: {console}"
    );
    let app = fetch(status.addr, "/console/app.js").await;
    assert!(
        app.contains("/console/api/ledger/prune-quarantined"),
        "console app lacks the prune action"
    );

    // Releasing a quarantined hold requires the explicit engine-absent
    // confirmation.
    let refused = post_json(
        status.addr,
        "/console/api/ledger/prune-quarantined",
        json!({"maxOrders": 128}),
    )
    .await;
    assert!(refused.contains("400 Bad Request"), "{refused}");

    let response = post_json(
        status.addr,
        "/console/api/ledger/prune-quarantined",
        json!({"engineAbsent": true, "maxOrders": 128}),
    )
    .await;
    assert!(response.contains("202 Accepted"), "{response}");
    assert!(response.to_lowercase().contains("rejected 1"), "{response}");
    assert!(response.contains("\"rejected\":1"), "{response}");
    assert!(response.contains("\"remainingUnbound\":0"), "{response}");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let metrics = loop {
        let metrics = fetch(status.addr, "/metrics").await;
        if metrics.contains("ledger_outbox_quarantined 0")
            && metrics.contains("ledger_holds 0")
            && metrics.contains("ledger_terminal_orders 1")
        {
            break metrics;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "quarantine cleanup did not apply: {metrics}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert!(
        metrics.contains("ledger_outbox_quarantined_unbound 0"),
        "{metrics}"
    );
    assert!(
        metrics.contains("ledger_outbox_quarantined_bound 0"),
        "{metrics}"
    );

    let order = fetch(status.addr, "/console/api/ledger/order?order_id=100").await;
    assert!(order.contains("200 OK"), "{order}");
    assert!(order.to_lowercase().contains("rejected"), "{order}");

    status.shutdown().await;
    raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn console_reconciles_or_rejects_a_pending_amend() {
    let (raft, state_machine, dir) = spawn_node().await;
    let status = status::spawn(
        raft.clone(),
        state_machine.clone(),
        "127.0.0.1:0".parse().unwrap(),
        1,
    )
    .await
    .unwrap();
    raft.initialize(BTreeMap::from([(1, BasicNode::new("127.0.0.1:1"))]))
        .await
        .unwrap();
    wait_for_leader(&raft).await;

    raft.client_write(LedgerCommand::Deposit {
        user: 7,
        asset: 2,
        amount: Fixed::from_units(200),
        external_ref: 1,
    })
    .await
    .unwrap();
    let mut engine_order = Order::new(
        OrderSide::Buy,
        Fixed::from_units(100),
        Fixed::from_units(1),
        0,
    );
    engine_order.symbol_id = 1;
    raft.client_write(LedgerCommand::PlaceIntent {
        order_id: 100,
        client_key: 900,
        user: 7,
        target: 1,
        side: LedgerSide::Buy,
        base_asset: 1,
        quote_asset: 2,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        hold_id: 1_100,
        hold_asset: 2,
        hold_amount: Fixed::from_units(100),
        engine_order,
    })
    .await
    .unwrap();
    raft.client_write(LedgerCommand::BindOrder {
        order_id: 100,
        engine_id: 7,
        engine_sequence: 10,
    })
    .await
    .unwrap();
    raft.client_write(LedgerCommand::AmendIntent {
        order_id: 100,
        new_price: Fixed::from_units(101),
        new_volume: Fixed::from_units(1),
        new_hold_amount: Fixed::from_units(101),
    })
    .await
    .unwrap();
    raft.client_write(LedgerCommand::AckAmendDispatch { order_id: 100 })
        .await
        .unwrap();

    let app = fetch(status.addr, "/console/app.js").await;
    assert!(app.contains("/console/api/ledger/reconcile-amend"), "{app}");
    assert!(app.contains("/console/api/ledger/reject-amend"), "{app}");

    let response = post_json(
        status.addr,
        "/console/api/ledger/reconcile-amend",
        json!({"orderId": "100", "sequence": 11}),
    )
    .await;
    assert!(response.contains("202 Accepted"), "{response}");
    let state = state_machine.state().await;
    let order = state.order(100).unwrap();
    assert_eq!(order.price, Fixed::from_units(101));
    assert_eq!(order.engine_sequence, Some(11));
    assert!(order.pending_amend.is_none());
    drop(state);

    raft.client_write(LedgerCommand::AmendIntent {
        order_id: 100,
        new_price: Fixed::from_units(102),
        new_volume: Fixed::from_units(1),
        new_hold_amount: Fixed::from_units(102),
    })
    .await
    .unwrap();
    let response = post_json(
        status.addr,
        "/console/api/ledger/reject-amend",
        json!({"orderId": "100"}),
    )
    .await;
    assert!(response.contains("202 Accepted"), "{response}");
    let state = state_machine.state().await;
    let order = state.order(100).unwrap();
    assert_eq!(order.price, Fixed::from_units(101));
    assert_eq!(order.hold_amount, Fixed::from_units(101));
    assert!(order.pending_amend.is_none());
    assert_eq!(
        state.order_view(100).unwrap().amend,
        Some(matchengine_ledger::types::OutboxState::Dead)
    );
    state.validate().unwrap();

    status.shutdown().await;
    raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}
