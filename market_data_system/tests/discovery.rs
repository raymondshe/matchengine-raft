//! Runtime symbol discovery (`docs/MARKET_DATA_DISCOVERY.md`).
//!
//! The tests drive the watched-file and Kubernetes-registration transports
//! against channel sources, so a live symbol is added, served and retired
//! without restarting the process.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use matchengine_marketdata::BoxedSource;
use matchengine_marketdata::Config;
use matchengine_marketdata::DiscoveredSource;
use matchengine_marketdata::DiscoveryConfig;
use matchengine_marketdata::DiscoverySourceFactory;
use matchengine_marketdata::K8sDiscoveryConfig;
use matchengine_marketdata::RunningService;
use matchengine_marketdata::channel_source;
use matchengine_marketdata::source::Item;
use matchengine_marketdata::start;
use matchengine_raft::market_data::DepthSnapshotRecord;
use matchengine_raft::market_data::HEARTBEAT_SUB_SEQ;
use matchengine_raft::market_data::MarketMessage;
use matchengine_raft::market_data::MessageBody;
use matchengine_raft::market_data::STREAM_DEPTH_SNAPSHOT;
use matchengine_raft::market_data::STREAM_STATUS;
use matchengine_raft::market_data::STREAM_TRADE;
use matchengine_raft::market_data::StatusRecord;
use matchengine_raft::market_data::TradeRecord;
use matchengine_raft::market_data::flags;
use matchengine_raft::market_data::wire;
use matchengine_raft::order_book::DepthLevel;
use matchengine_raft::order_book::FeeAsset;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::MatchErrors;
use matchengine_raft::order_book::OrderSide;
use serde_json::Value;
use serde_json::json;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

const CELL: &str = "test-cell";
const SYMBOL: &str = "dynusd";
const SYMBOL_ID: u32 = 77;

/// A source factory that records the channel sender for each discovered symbol.
#[derive(Default)]
struct TestFactory {
    senders: Mutex<HashMap<String, mpsc::Sender<Item>>>,
}

impl TestFactory {
    fn sender(&self, symbol: &str) -> mpsc::Sender<Item> {
        self.senders
            .lock()
            .expect("factory lock")
            .get(symbol)
            .cloned()
            .expect("no source for symbol")
    }
}

impl DiscoverySourceFactory for TestFactory {
    fn create(
        &self,
        doc: matchengine_marketdata::RegistrationDoc,
    ) -> BoxFuture<'static, std::io::Result<DiscoveredSource>> {
        let (tx, frames): (mpsc::Sender<Item>, BoxedSource) = channel_source(32);
        self.senders
            .lock()
            .expect("factory lock")
            .insert(doc.symbol.clone(), tx);
        Box::pin(async move {
            Ok(DiscoveredSource {
                frames,
                requester: None,
            })
        })
    }
}

fn fixed(value: &str) -> Fixed {
    value.parse().unwrap()
}

fn registration(symbol: &str, symbol_id: u32, registration_id: &str) -> Value {
    json!({
        "schema": 1,
        "kind": "register",
        "registration_id": registration_id,
        "generation": 1,
        "cell": CELL,
        "family": "test-family",
        "product": "spot",
        "symbol": symbol,
        "symbol_id": symbol_id,
        "base_asset": "DYN",
        "quote_asset": "USD",
        "feed": {
            "transport": "nats",
            "subject_prefix": "md.test.dyn",
            "stream_base": 2001 + symbol_id as u16 * 10,
            "wire_version": wire::VERSION,
        },
        "heartbeat_ms": 1000,
    })
}

fn message(
    symbol_id: u32,
    stream: u16,
    flags: u16,
    market_seq: u64,
    sub_seq: u16,
    body: MessageBody,
) -> MarketMessage {
    MarketMessage {
        stream,
        flags,
        market_seq,
        sub_seq,
        log_index: market_seq + 1,
        ordinal: 0,
        epoch: 1,
        leader_id: 1,
        ts_ms: 1_000 + market_seq,
        symbol_id,
        body,
    }
}

fn snapshot() -> MarketMessage {
    message(
        SYMBOL_ID,
        STREAM_DEPTH_SNAPSHOT,
        flags::SNAPSHOT | flags::RESET,
        1,
        0,
        MessageBody::DepthSnapshot(DepthSnapshotRecord {
            bids: vec![DepthLevel {
                price: fixed("1.085"),
                volume: fixed("10"),
                orders: 1,
            }],
            asks: vec![DepthLevel {
                price: fixed("1.086"),
                volume: fixed("5"),
                orders: 2,
            }],
        }),
    )
}

fn heartbeat(seq: u64) -> MarketMessage {
    message(
        SYMBOL_ID,
        STREAM_STATUS,
        0,
        seq,
        HEARTBEAT_SUB_SEQ,
        MessageBody::Status(StatusRecord {
            last_log_index: seq + 1,
            last_ordinal: 0,
            last_market_seq: seq,
            last_sub_seq: 0,
            applied_index: seq + 1,
            book_sequence: seq,
            pending_stops: 0,
        }),
    )
}

fn trade(seq: u64) -> MarketMessage {
    message(
        SYMBOL_ID,
        STREAM_TRADE,
        0,
        seq,
        0,
        MessageBody::Trade(vec![TradeRecord {
            log_index: seq + 1,
            ordinal: 0,
            ts_ms: 1_300,
            price: fixed("1.085"),
            volume: fixed("4"),
            quote_volume: fixed("4.34"),
            taker_fee: fixed("0.00868"),
            taker_fee_asset: Some(FeeAsset::Quote),
            maker_fee: fixed("0.004"),
            maker_fee_asset: Some(FeeAsset::Base),
            error: MatchErrors::NONE,
            taker_side: OrderSide::Buy,
            taker_sequence: 1,
            maker_sequence: 0,
        }]),
    )
}

async fn http_get(addr: &str, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.expect("http connect");
    let request = format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response).await;
    let text = String::from_utf8_lossy(&response);
    let status = text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
    (status, body)
}

async fn wait_until<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if check().await {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("timed out waiting for {what}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn info_has_symbol(running: &RunningService, symbol: &str) -> bool {
    let (status, body) = http_get(&running.addr, "/info").await;
    if status != 200 {
        return false;
    }
    let value: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    value["symbols"]
        .as_array()
        .is_some_and(|symbols| symbols.iter().any(|entry| entry["symbol"] == symbol))
}

async fn discovery_state(running: &RunningService, symbol: &str) -> Option<Value> {
    let (_, body) = http_get(&running.addr, "/discovery/status").await;
    let value: Value = serde_json::from_str(&body).ok()?;
    value["symbols"].get(symbol).cloned()
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "md-discovery-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).expect("temp dir");
    path
}

async fn start_file_service(path: std::path::PathBuf, factory: Arc<TestFactory>) -> RunningService {
    let mut config = Config::for_discovery_test("127.0.0.1:0");
    config.discovery = DiscoveryConfig {
        enabled: true,
        cell: CELL.to_string(),
        file: Some(path),
        source_factory: Some(factory),
        ttl_ms: 300,
        grace_ms: 600,
        file_poll_ms: 50,
        max_symbols: 8,
        ..DiscoveryConfig::default()
    };
    start(config, Vec::new()).await.expect("start service")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn file_discovery_adds_serves_and_retires_a_symbol() {
    let dir = temp_dir("file");
    let path = dir.join("registrations.json");
    let factory = Arc::new(TestFactory::default());
    let running = start_file_service(path.clone(), factory.clone()).await;

    // Discovery-only deployment: nothing is ready until a registration lands.
    let (status, _) = http_get(&running.addr, "/ready").await;
    assert_eq!(503, status);

    std::fs::write(
        &path,
        serde_json::to_vec(&vec![registration(SYMBOL, SYMBOL_ID, "reg-dynusd")]).unwrap(),
    )
    .unwrap();
    wait_until("the discovered symbol in /info", || async {
        info_has_symbol(&running, SYMBOL).await
    })
    .await;
    let live = discovery_state(&running, SYMBOL)
        .await
        .expect("status entry");
    assert_eq!("subscribed", live["state"]);
    assert_eq!("reg-dynusd", live["registration_id"]);

    let tx = factory.sender(SYMBOL);
    tx.send(Ok(snapshot())).await.unwrap();
    tx.send(Ok(heartbeat(2))).await.unwrap();
    wait_until("the discovered symbol to become ready", || async {
        discovery_state(&running, SYMBOL)
            .await
            .is_some_and(|live| live["state"] == "ready")
    })
    .await;
    let live = discovery_state(&running, SYMBOL)
        .await
        .expect("status entry");
    assert_eq!("ready", live["state"]);
    assert_eq!(true, live["history_ready"]);

    let (mut ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/ws/{SYMBOL}@trade", running.addr))
            .await
            .expect("websocket connect");
    // The URL form subscribes during the handshake and sends no ack; give the
    // session a moment to register before publishing a live frame.
    tokio::time::sleep(Duration::from_millis(100)).await;
    tx.send(Ok(trade(10))).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let frame = loop {
        if tokio::time::Instant::now() >= deadline {
            panic!("trade frame timed out");
        }
        let frame = next_json(&mut ws).await;
        if frame["s"] == SYMBOL && frame["p"] == "1.085" {
            break frame;
        }
    };
    assert_eq!(SYMBOL, frame["s"]);
    assert_eq!("1.085", frame["p"]);

    // Removing the document retires the live runtime; the retired record keeps
    // the identity reserved for the audit/history read model.
    std::fs::write(&path, b"[]").unwrap();
    wait_until("the symbol to leave /info", || async {
        !info_has_symbol(&running, SYMBOL).await
    })
    .await;
    let (_, body) = http_get(&running.addr, "/discovery/status").await;
    let status: Value = serde_json::from_str(&body).unwrap();
    assert!(status["retired"].get(SYMBOL).is_some(), "{status}");
    assert_eq!(0, status["live"].as_u64().unwrap());

    // Re-registering the same identity after retirement is allowed.
    std::fs::write(
        &path,
        serde_json::to_vec(&vec![registration(SYMBOL, SYMBOL_ID, "reg-dynusd")]).unwrap(),
    )
    .unwrap();
    wait_until("the re-registered symbol", || async {
        info_has_symbol(&running, SYMBOL).await
    })
    .await;
    let (_, body) = http_get(&running.addr, "/discovery/status").await;
    let status: Value = serde_json::from_str(&body).unwrap();
    assert!(status["retired"].get(SYMBOL).is_none(), "{status}");
    assert_eq!(1, status["live"].as_u64().unwrap());

    running.shutdown().await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn conflicting_registrations_are_quarantined_without_a_partial_runtime() {
    let dir = temp_dir("conflicts");
    let path = dir.join("registrations.json");
    let factory = Arc::new(TestFactory::default());
    let running = start_file_service(path.clone(), factory.clone()).await;

    let mut bad_wire = registration("badwire", 88, "reg-badwire");
    bad_wire["feed"]["wire_version"] = json!(wire::VERSION + 1);
    std::fs::write(
        &path,
        serde_json::to_vec(&vec![
            registration(SYMBOL, SYMBOL_ID, "reg-dynusd"),
            registration("other", SYMBOL_ID, "reg-other"),
            bad_wire,
        ])
        .unwrap(),
    )
    .unwrap();

    wait_until("the accepted symbol", || async {
        info_has_symbol(&running, SYMBOL).await
    })
    .await;
    wait_until("two quarantine records", || async {
        let (_, body) = http_get(&running.addr, "/discovery/status").await;
        let value: Value = serde_json::from_str(&body).unwrap();
        value["quarantined"]
            .as_array()
            .is_some_and(|records| records.len() >= 2)
    })
    .await;
    let (_, body) = http_get(&running.addr, "/discovery/status").await;
    let value: Value = serde_json::from_str(&body).unwrap();
    let reasons = value["quarantined"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|record| record["reason"].as_str())
        .collect::<Vec<_>>();
    assert!(
        reasons.iter().any(|reason| reason.contains("symbol_id")),
        "{reasons:?}"
    );
    assert!(
        reasons.iter().any(|reason| reason.contains("wire version")),
        "{reasons:?}"
    );
    assert!(!info_has_symbol(&running, "other").await);
    assert!(!info_has_symbol(&running, "badwire").await);
    assert_eq!(1, value["live"].as_u64().unwrap());

    running.shutdown().await;
    std::fs::remove_dir_all(dir).ok();
}

/// Minimal HTTP/1.1 server that returns the registration list response.
async fn spawn_registration_api(body: Arc<Mutex<String>>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind API mock");
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let body = body.lock().expect("mock body").clone();
            tokio::spawn(async move {
                let mut buffer = vec![0u8; 4096];
                let read = socket.read(&mut buffer).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buffer[..read]);
                let first = request.lines().next().unwrap_or_default();
                if !first.contains("/apis/matching.io/v1/namespaces/test/marketdataregistrations") {
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    return;
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    addr
}

async fn next_json(ws: &mut Ws) -> Value {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("websocket frame timed out")
            .expect("websocket closed")
            .expect("websocket error");
        if let Message::Text(text) = frame {
            return serde_json::from_str(&text).expect("JSON frame");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kubernetes_registration_crs_are_discovered_through_the_api_server() {
    let factory = Arc::new(TestFactory::default());
    let body = Arc::new(Mutex::new(
        json!({
            "items": [{
                "metadata": { "name": "reg-dynusd" },
                "spec": registration(SYMBOL, SYMBOL_ID, "reg-dynusd"),
            }]
        })
        .to_string(),
    ));
    let api = spawn_registration_api(body.clone()).await;

    let mut config = Config::for_discovery_test("127.0.0.1:0");
    config.discovery = DiscoveryConfig {
        enabled: true,
        cell: CELL.to_string(),
        k8s: Some(K8sDiscoveryConfig {
            api_url: format!("http://{api}"),
            namespace: "test".to_string(),
            token_file: "/nonexistent/token".to_string(),
            ca_file: None,
            poll_ms: 50,
            label_selector: None,
        }),
        source_factory: Some(factory.clone()),
        ttl_ms: 300,
        grace_ms: 600,
        max_symbols: 8,
        ..DiscoveryConfig::default()
    };
    let running = start(config, Vec::new()).await.expect("start service");

    wait_until("the CR symbol in /info", || async {
        info_has_symbol(&running, SYMBOL).await
    })
    .await;
    let live = discovery_state(&running, SYMBOL)
        .await
        .expect("status entry");
    assert_eq!("reg-dynusd", live["registration_id"]);

    // Deleting the CR retires the symbol; the API list is authoritative.
    *body.lock().unwrap() = json!({ "items": [] }).to_string();
    wait_until("the CR symbol to be retired", || async {
        !info_has_symbol(&running, SYMBOL).await
    })
    .await;

    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_malformed_file_keeps_the_last_accepted_set() {
    let dir = temp_dir("malformed");
    let path = dir.join("registrations.json");
    let factory = Arc::new(TestFactory::default());
    let running = start_file_service(path.clone(), factory).await;
    std::fs::write(
        &path,
        serde_json::to_vec(&vec![registration(SYMBOL, SYMBOL_ID, "reg-dynusd")]).unwrap(),
    )
    .unwrap();
    wait_until("the discovered symbol", || async {
        info_has_symbol(&running, SYMBOL).await
    })
    .await;

    let (_, body) = http_get(&running.addr, "/discovery/status").await;
    let before: Value = serde_json::from_str(&body).unwrap();
    let errors_before = before["counters"]["parse_errors_total"].as_u64().unwrap();

    std::fs::write(&path, b"{ not json").unwrap();
    wait_until("a file parse error counter", || async {
        let (_, body) = http_get(&running.addr, "/discovery/status").await;
        let value: Value = serde_json::from_str(&body).unwrap();
        value["counters"]["parse_errors_total"]
            .as_u64()
            .is_some_and(|errors| errors > errors_before)
    })
    .await;
    assert!(info_has_symbol(&running, SYMBOL).await);
    let (_, body) = http_get(&running.addr, "/discovery/status").await;
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(1, value["live"].as_u64().unwrap());

    running.shutdown().await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn identity_changes_are_quarantined_and_a_generation_bump_restarts_the_runtime() {
    let dir = temp_dir("generation");
    let path = dir.join("registrations.json");
    let factory = Arc::new(TestFactory::default());
    let running = start_file_service(path.clone(), factory).await;
    std::fs::write(
        &path,
        serde_json::to_vec(&vec![registration(SYMBOL, SYMBOL_ID, "reg-dynusd")]).unwrap(),
    )
    .unwrap();
    wait_until("the first generation", || async {
        info_has_symbol(&running, SYMBOL).await
    })
    .await;

    let mut changed = registration(SYMBOL, SYMBOL_ID, "reg-dynusd");
    changed["feed"]["stream_base"] = json!(9999);
    std::fs::write(&path, serde_json::to_vec(&vec![changed]).unwrap()).unwrap();
    wait_until("the identity-change quarantine", || async {
        let (_, body) = http_get(&running.addr, "/discovery/status").await;
        let value: Value = serde_json::from_str(&body).unwrap();
        value["quarantined"].as_array().is_some_and(|records| {
            records.iter().any(|record| {
                record["reason"]
                    .as_str()
                    .is_some_and(|reason| reason.contains("identity/feed changes"))
            })
        })
    })
    .await;
    let live = discovery_state(&running, SYMBOL).await.expect("live");
    assert_eq!(1, live["generation"]);
    assert_eq!("reg-dynusd", live["registration_id"]);

    let mut next = registration(SYMBOL, SYMBOL_ID, "reg-dynusd");
    next["generation"] = json!(2);
    std::fs::write(&path, serde_json::to_vec(&vec![next]).unwrap()).unwrap();
    wait_until("the generation bump", || async {
        discovery_state(&running, SYMBOL)
            .await
            .is_some_and(|live| live["generation"] == 2)
    })
    .await;
    assert!(info_has_symbol(&running, SYMBOL).await);

    running.shutdown().await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discovered_and_static_symbols_coexist_in_info_and_metrics() {
    let dir = temp_dir("coexist");
    let path = dir.join("registrations.json");
    let factory = Arc::new(TestFactory::default());
    let mut config = Config::for_test("127.0.0.1:0");
    config.discovery = DiscoveryConfig {
        enabled: true,
        cell: CELL.to_string(),
        file: Some(path.clone()),
        source_factory: Some(factory),
        ttl_ms: 300,
        grace_ms: 600,
        file_poll_ms: 50,
        max_symbols: 8,
        ..DiscoveryConfig::default()
    };
    let static_spec = config.symbols[0].clone();
    let (_static_tx, static_source) = channel_source(16);
    let running = start(config, vec![(static_spec, static_source)])
        .await
        .expect("start service");
    std::fs::write(
        &path,
        serde_json::to_vec(&vec![registration(SYMBOL, SYMBOL_ID, "reg-dynusd")]).unwrap(),
    )
    .unwrap();
    wait_until("both symbols in /info", || async {
        let (_, body) = http_get(&running.addr, "/info").await;
        let value: Value = serde_json::from_str(&body).unwrap();
        let symbols = value["symbols"].as_array().cloned().unwrap_or_default();
        symbols.iter().any(|entry| entry["symbol"] == "eurusd")
            && symbols.iter().any(|entry| entry["symbol"] == SYMBOL)
            && symbols
                .iter()
                .any(|entry| entry["symbol"] == SYMBOL && entry["discovered"] == true)
            && symbols
                .iter()
                .any(|entry| entry["symbol"] == "eurusd" && entry["discovered"] == false)
    })
    .await;
    let (_, body) = http_get(&running.addr, "/metrics").await;
    let metrics: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(1, metrics["discovery"]["live"].as_u64().unwrap());
    assert_eq!(
        1,
        metrics["discovery"]["states"]["subscribed"]
            .as_u64()
            .unwrap()
    );

    running.shutdown().await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disabled_discovery_reports_an_empty_registry() {
    let config = Config::for_test("127.0.0.1:0");
    let (_tx, source) = channel_source(16);
    let spec = config.symbols[0].clone();
    let running = start(config, vec![(spec, source)]).await.expect("start");
    let (status, body) = http_get(&running.addr, "/discovery/status").await;
    assert_eq!(200, status);
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(false, value["enabled"]);
    assert_eq!(0, value["live"].as_u64().unwrap());
    let (_, info) = http_get(&running.addr, "/info").await;
    let info: Value = serde_json::from_str(&info).unwrap();
    assert!(info["discovery"].is_null());
    assert_eq!(false, info["symbols"][0]["discovered"]);
    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_discovered_symbol_limit_is_enforced() {
    let dir = temp_dir("limit");
    let path = dir.join("registrations.json");
    let factory = Arc::new(TestFactory::default());
    let mut config = Config::for_discovery_test("127.0.0.1:0");
    config.discovery = DiscoveryConfig {
        enabled: true,
        cell: CELL.to_string(),
        file: Some(path.clone()),
        source_factory: Some(factory),
        ttl_ms: 300,
        grace_ms: 600,
        file_poll_ms: 50,
        max_symbols: 1,
        ..DiscoveryConfig::default()
    };
    let running = start(config, Vec::new()).await.expect("start");
    std::fs::write(
        &path,
        serde_json::to_vec(&vec![
            registration(SYMBOL, SYMBOL_ID, "reg-dynusd"),
            registration("other", 88, "reg-other"),
        ])
        .unwrap(),
    )
    .unwrap();
    wait_until("the first accepted symbol", || async {
        info_has_symbol(&running, SYMBOL).await
    })
    .await;
    wait_until("the symbol-limit quarantine", || async {
        let (_, body) = http_get(&running.addr, "/discovery/status").await;
        let value: Value = serde_json::from_str(&body).unwrap();
        value["quarantined"].as_array().is_some_and(|records| {
            records.iter().any(|record| {
                record["reason"]
                    .as_str()
                    .is_some_and(|reason| reason.contains("limit 1"))
            })
        })
    })
    .await;
    assert!(!info_has_symbol(&running, "other").await);
    running.shutdown().await;
    std::fs::remove_dir_all(dir).ok();
}
