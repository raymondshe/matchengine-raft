//! `MATCHENGINE_HTTP_WRITES=0` makes the gRPC application API the only order
//! mutation path while keeping operator configuration on HTTP.

use std::process::Stdio;
use std::time::Duration;
use std::time::Instant;

use reqwest::Client;
use tokio::process::Command;
use tonic::transport::Endpoint;

use matchengine_raft::network::grpc::app::decode_engine_write_result;
use matchengine_raft::network::grpc::pb::WriteCommand;
use matchengine_raft::network::grpc::pb::match_engine_api_client::MatchEngineApiClient;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use matchengine_raft::order_book::SymbolConfig;
use matchengine_raft::store::MatchEngineRequest;

use crate::common::TempDir;
use crate::common::TestAddr;

const ADDR: TestAddr = TestAddr::new(21943);

async fn wait_for(client: &Client, url: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(response) = client
            .get(url)
            .timeout(Duration::from_millis(500))
            .send()
            .await
            && response.status().is_success()
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

#[tokio::test]
async fn http_writes_disabled_keeps_grpc_order_entry() {
    let dir = TempDir::new("http-writes-disabled");
    let mut child = Command::new(env!("CARGO_BIN_EXE_matchengine-raft"))
        .args([
            "--id",
            "1",
            "--http-addr",
            &ADDR.http(),
            "--instance-prefix",
            "http-writes-disabled",
        ])
        .arg("--data-dir")
        .arg(dir.path())
        .env("RAFT_WAL_FSYNC_MS", "0")
        .env("MATCHENGINE_HTTP_WRITES", "0")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("start engine binary");

    let client = Client::new();
    assert!(
        wait_for(
            &client,
            &format!("{}/health", ADDR.http_url()),
            crate::common::wait_secs(20),
        )
        .await,
        "engine did not answer /health"
    );
    let init = client
        .post(format!("{}/init", ADDR.http_url()))
        .header("content-type", "application/json")
        .body("[]")
        .send()
        .await
        .expect("init request");
    assert!(init.status().is_success(), "init: {}", init.status());
    assert!(
        wait_for(
            &client,
            &format!("{}/ready", ADDR.http_url()),
            crate::common::wait_secs(20),
        )
        .await,
        "engine did not become ready"
    );

    // ConfigureSymbol remains available so the operator can provision a
    // fresh shard before any BFF/dispatcher client exists.
    let config = SymbolConfig::new(1, 2, 4).unwrap();
    let configured = client
        .post(format!("{}/write", ADDR.http_url()))
        .json(&MatchEngineRequest::ConfigureSymbol { config })
        .send()
        .await
        .expect("configure request");
    assert_eq!(
        configured.status(),
        reqwest::StatusCode::OK,
        "ConfigureSymbol must stay enabled"
    );

    let mut order = Order::new(
        OrderSide::Buy,
        Fixed::from_units(100),
        Fixed::from_units(1),
        0,
    );
    order.symbol_id = 1;
    let place = MatchEngineRequest::Place {
        order,
        client_order_id: Some("http-writes-disabled-http".to_string()),
    };
    let rejected = client
        .post(format!("{}/write", ADDR.http_url()))
        .json(&place)
        .send()
        .await
        .expect("http place request");
    assert_eq!(
        rejected.status(),
        reqwest::StatusCode::FORBIDDEN,
        "HTTP order writes must be disabled"
    );

    let channel = Endpoint::from_shared(ADDR.raft_url())
        .unwrap()
        .connect()
        .await
        .expect("gRPC channel");
    let mut api = MatchEngineApiClient::new(channel);
    let placed = api
        .write(WriteCommand {
            request: postcard::to_allocvec(&place).unwrap(),
        })
        .await
        .expect("gRPC place")
        .into_inner();
    let placed = decode_engine_write_result(&placed.response).unwrap();
    assert!(
        placed.response.error.is_none(),
        "{:?}",
        placed.response.error
    );
    assert_eq!(placed.response.sequence, Some(0));

    let pid = child.id().expect("child pid") as i32;
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    let status = tokio::time::timeout(crate::common::wait_secs(10), child.wait())
        .await
        .expect("engine ignored SIGTERM")
        .expect("wait for engine");
    assert!(status.success(), "engine exited with {status:?}");
}
