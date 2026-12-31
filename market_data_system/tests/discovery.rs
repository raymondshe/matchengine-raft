//! Runtime symbol discovery (`docs/MARKET_DATA_DISCOVERY.md`).
//!
//! The tests drive the watched-file and Kubernetes-registration transports
//! against channel sources, so a live symbol is added, served and retired
//! without restarting the process.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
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
    failures_remaining: AtomicUsize,
    creates: AtomicUsize,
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

    fn fail_next(&self, count: usize) {
        self.failures_remaining.store(count, Ordering::Release);
    }

    fn creates(&self) -> usize {
        self.creates.load(Ordering::Acquire)
    }
}

impl DiscoverySourceFactory for TestFactory {
    fn create(
        &self,
        doc: matchengine_marketdata::RegistrationDoc,
    ) -> BoxFuture<'static, std::io::Result<DiscoveredSource>> {
        self.creates.fetch_add(1, Ordering::AcqRel);
        let mut remaining = self.failures_remaining.load(Ordering::Acquire);
        let failed = loop {
            if remaining == 0 {
                break false;
            }
            match self.failures_remaining.compare_exchange_weak(
                remaining,
                remaining - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break true,
                Err(actual) => remaining = actual,
            }
        };
        if failed {
            return Box::pin(async { Err(std::io::Error::other("TDengine unavailable")) });
        }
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
        "target_id": format!("{symbol}-target"),
        "market_data_symbol": symbol,
        "api_symbol": symbol.to_ascii_uppercase(),
        "base_asset": "DYN",
        "quote_asset": "USD",
        "price_decimals": 5,
        "price_tick": "0.00001",
        "quantity_decimals": 2,
        "quantity_step": "0.01",
        "quote_decimals": 6,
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

async fn wait_until_for<F, Fut>(what: &str, timeout: Duration, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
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

async fn start_file_service_with_state(
    path: std::path::PathBuf,
    state_file: std::path::PathBuf,
    factory: Arc<TestFactory>,
) -> RunningService {
    let mut config = Config::for_discovery_test("127.0.0.1:0");
    config.discovery = DiscoveryConfig {
        enabled: true,
        cell: CELL.to_string(),
        file: Some(path),
        state_file: Some(state_file),
        source_factory: Some(factory),
        ttl_ms: 5_000,
        grace_ms: 60_000,
        file_poll_ms: 50,
        max_symbols: 8,
        ..DiscoveryConfig::default()
    };
    start(config, Vec::new()).await.expect("start service")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discovery_state_snapshot_preloads_before_the_transport_reconnects() {
    let dir = temp_dir("state-snapshot");
    let registrations = dir.join("registrations.json");
    let state_path = dir.join("discovery-state.json");
    let factory = Arc::new(TestFactory::default());
    let running =
        start_file_service_with_state(registrations.clone(), state_path.clone(), factory.clone())
            .await;

    std::fs::write(
        &registrations,
        serde_json::to_vec(&vec![registration(SYMBOL, SYMBOL_ID, "reg-dynusd")]).unwrap(),
    )
    .unwrap();
    wait_until("the discovered symbol in /info", || async {
        info_has_symbol(&running, SYMBOL).await
    })
    .await;
    let (_, info_body) = http_get(&running.addr, "/info").await;
    let info: Value = serde_json::from_str(&info_body).unwrap();
    let entry = info["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["symbol"] == SYMBOL)
        .unwrap();
    // #63g: canonical feed identity/precision metadata alongside the legacy
    // snake_case fields; `symbol` stays the WS topic key and `apiSymbol` maps
    // to exchangeInfo.
    assert_eq!(entry["symbol"], SYMBOL);
    assert_eq!(entry["marketDataSymbol"], SYMBOL);
    assert_eq!(entry["targetId"], format!("{SYMBOL}-target"));
    assert_eq!(entry["apiSymbol"], SYMBOL.to_ascii_uppercase());
    assert!(entry["contractId"].is_null());
    assert_eq!(entry["priceDecimals"], 5);
    assert_eq!(entry["priceTick"], "0.00001");
    assert_eq!(entry["quantityDecimals"], 2);
    assert_eq!(entry["quantityStep"], "0.01");
    assert_eq!(entry["quoteDecimals"], 6);
    assert_eq!(entry["price_decimals"], 5);
    assert_eq!(entry["price_tick"], "0.00001");
    assert_eq!(entry["quantity_decimals"], 2);
    assert_eq!(entry["quantity_step"], "0.01");
    assert_eq!(entry["quote_decimals"], 6);
    assert_eq!(
        entry["registration"]["api_symbol"],
        SYMBOL.to_ascii_uppercase()
    );
    assert_eq!(
        entry["registration"]["target_id"],
        format!("{SYMBOL}-target")
    );
    assert_eq!(entry["registration"]["quote_decimals"], 6);
    let tx = factory.sender(SYMBOL);
    tx.send(Ok(snapshot())).await.unwrap();
    tx.send(Ok(heartbeat(2))).await.unwrap();
    wait_until("the persisted discovery snapshot", || async {
        std::fs::read(&state_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<Value>>(&bytes).ok())
            .is_some_and(|docs| docs.iter().any(|doc| doc["symbol"] == SYMBOL))
    })
    .await;
    running.shutdown().await;

    // A fresh replica starts with an empty watched file but the same durable
    // snapshot; the symbol must be available immediately, before the empty
    // file set is reconciled.
    let empty = dir.join("empty-registrations.json");
    std::fs::write(&empty, b"[]").unwrap();
    let restarted =
        start_file_service_with_state(empty, state_path, Arc::new(TestFactory::default())).await;
    wait_until("the preloaded symbol in /info", || async {
        info_has_symbol(&restarted, SYMBOL).await
    })
    .await;
    let live = discovery_state(&restarted, SYMBOL)
        .await
        .expect("preloaded status entry");
    assert_eq!("reg-dynusd", live["registration_id"]);
    restarted.shutdown().await;
}

/// Manual D4 KV acceptance: requires a NATS JetStream server via `NATS_URL`.
/// It writes one key, restarts the service (the key must reload) and deletes
/// the key (the symbol must retire). Run with:
/// `NATS_URL=nats://127.0.0.1:4222 cargo test --test discovery nats_kv_registry_restart_and_retire -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a NATS JetStream server via NATS_URL"]
async fn nats_kv_registry_restart_and_retire() {
    let url = std::env::var("NATS_URL").expect("NATS_URL must point at a JetStream server");
    let bucket = format!(
        "md-registry-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    let symbol = "kvusd";
    let key = format!("{CELL}.{symbol}");
    let client = async_nats::connect(&url).await.expect("NATS connect");
    let jetstream = async_nats::jetstream::new(client);
    let store = jetstream
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: bucket.clone(),
            history: 1,
            ..Default::default()
        })
        .await
        .expect("create KV bucket");
    let doc = serde_json::to_vec(&registration(symbol, 88, "reg-kvusd")).unwrap();
    store
        .put(key.clone(), doc.into())
        .await
        .expect("put KV key");

    let start_kv = |factory: Arc<TestFactory>| {
        let bucket = bucket.clone();
        let url = url.clone();
        async move {
            let mut config = Config::for_discovery_test("127.0.0.1:0");
            config.discovery = DiscoveryConfig {
                enabled: true,
                cell: CELL.to_string(),
                nats_kv_url: Some(url),
                nats_kv_bucket: Some(bucket),
                nats_kv_replicas: 1,
                source_factory: Some(factory),
                max_symbols: 8,
                ..DiscoveryConfig::default()
            };
            start(config, Vec::new()).await.expect("start KV service")
        }
    };

    let first = start_kv(Arc::new(TestFactory::default())).await;
    wait_until_for(
        "the KV symbol on the first start",
        Duration::from_secs(10),
        || {
            let first = &first;
            async move { live_count(first).await == 1 }
        },
    )
    .await;
    first.shutdown().await;

    let second = start_kv(Arc::new(TestFactory::default())).await;
    wait_until_for(
        "the KV symbol to reload after restart",
        Duration::from_secs(10),
        || {
            let second = &second;
            async move { live_count(second).await == 1 }
        },
    )
    .await;

    store.delete(key).await.expect("delete KV key");
    wait_until_for(
        "the deleted KV symbol to retire",
        Duration::from_secs(10),
        || {
            let second = &second;
            async move { live_count(second).await == 0 }
        },
    )
    .await;
    second.shutdown().await;
    let _ = jetstream.delete_key_value(&bucket).await;
}

/// Manual D4 soak: 1,000 discovered symbols in one reconciliation set,
/// followed by a full removal. Run with:
/// `cargo test --test discovery thousand_symbol_discovery_soak -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "manual 1,000-symbol discovery soak"]
async fn thousand_symbol_discovery_soak() {
    let dir = temp_dir("soak-1000");
    let path = dir.join("registrations.json");
    let factory = Arc::new(TestFactory::default());
    let mut config = Config::for_discovery_test("127.0.0.1:0");
    config.discovery = DiscoveryConfig {
        enabled: true,
        cell: CELL.to_string(),
        file: Some(path.clone()),
        source_factory: Some(factory),
        ttl_ms: 60_000,
        grace_ms: 60_000,
        file_poll_ms: 50,
        max_symbols: 1_000,
        ..DiscoveryConfig::default()
    };
    let running = start(config, Vec::new()).await.expect("start service");
    let docs: Vec<Value> = (0..1_000)
        .map(|index| {
            registration(
                &format!("soak{index}"),
                1_000 + index,
                &format!("reg-soak-{index}"),
            )
        })
        .collect();
    std::fs::write(&path, serde_json::to_vec(&docs).unwrap()).unwrap();
    wait_until("1,000 discovered symbols", || async {
        let (_, body) = http_get(&running.addr, "/discovery/status").await;
        let value: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        value
            .get("symbols")
            .and_then(Value::as_object)
            .map(|symbols| symbols.len() == 1_000)
            .unwrap_or(false)
    })
    .await;
    let (_, body) = http_get(&running.addr, "/discovery/status").await;
    let value: Value = serde_json::from_str(&body).unwrap();
    assert!(
        value
            .get("quarantined")
            .and_then(Value::as_array)
            .is_none_or(|rows| rows.is_empty()),
        "unexpected quarantine: {value}"
    );
    std::fs::write(&path, b"[]").unwrap();
    wait_until_for(
        "the 1,000 symbols to retire",
        Duration::from_secs(60),
        || async {
            let (_, body) = http_get(&running.addr, "/discovery/status").await;
            let value: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            value
                .get("symbols")
                .and_then(Value::as_object)
                .is_none_or(|symbols| symbols.is_empty())
        },
    )
    .await;
    running.shutdown().await;
}

async fn start_file_service_with_limit(
    path: std::path::PathBuf,
    factory: Arc<TestFactory>,
    max_symbols: usize,
) -> RunningService {
    let mut config = Config::for_discovery_test("127.0.0.1:0");
    config.discovery = DiscoveryConfig {
        enabled: true,
        cell: CELL.to_string(),
        file: Some(path),
        source_factory: Some(factory),
        ttl_ms: 60_000,
        grace_ms: 60_000,
        file_poll_ms: 50,
        max_symbols,
        ..DiscoveryConfig::default()
    };
    start(config, Vec::new()).await.expect("start service")
}

async fn live_count(running: &RunningService) -> usize {
    let (_, body) = http_get(&running.addr, "/discovery/status").await;
    let value: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    value.get("live").and_then(Value::as_u64).unwrap_or(0) as usize
}

/// Manual D4 multi-replica restart soak: 100 discovered symbols on two
/// replicas, with the standby restarted three times while the first replica
/// stays live. Run with:
/// `cargo test --test discovery multi_replica_discovery_restart_soak -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "manual multi-replica discovery restart soak"]
async fn multi_replica_discovery_restart_soak() {
    let dir = temp_dir("soak-multi");
    let path = dir.join("registrations.json");
    let docs: Vec<Value> = (0..100)
        .map(|index| {
            registration(
                &format!("soak{index}"),
                1_000 + index,
                &format!("reg-soak-{index}"),
            )
        })
        .collect();
    std::fs::write(&path, serde_json::to_vec(&docs).unwrap()).unwrap();

    let first =
        start_file_service_with_limit(path.clone(), Arc::new(TestFactory::default()), 128).await;
    wait_until_for(
        "replica A to load 100 symbols",
        Duration::from_secs(30),
        || {
            let first = &first;
            async move { live_count(first).await == 100 }
        },
    )
    .await;

    let mut standby =
        start_file_service_with_limit(path.clone(), Arc::new(TestFactory::default()), 128).await;
    wait_until_for(
        "replica B to load 100 symbols",
        Duration::from_secs(30),
        || {
            let standby = &standby;
            async move { live_count(standby).await == 100 }
        },
    )
    .await;

    for round in 0..3 {
        standby.shutdown().await;
        standby =
            start_file_service_with_limit(path.clone(), Arc::new(TestFactory::default()), 128)
                .await;
        wait_until_for(
            &format!("restarted replica to reload 100 symbols (round {round})"),
            Duration::from_secs(30),
            || {
                let standby = &standby;
                async move { live_count(standby).await == 100 }
            },
        )
        .await;
        assert_eq!(100, live_count(&first).await, "replica A stayed live");
        println!("round {round}: replica A=100, restarted replica=100");
    }

    std::fs::write(&path, b"[]").unwrap();
    wait_until_for(
        "both replicas to retire the set",
        Duration::from_secs(30),
        || {
            let first = &first;
            let standby = &standby;
            async move { live_count(first).await == 0 && live_count(standby).await == 0 }
        },
    )
    .await;
    first.shutdown().await;
    standby.shutdown().await;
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

type RegistrationPages = Arc<Mutex<(String, Option<String>)>>;

/// Minimal paginated API mock: page one is always served, and requests that
/// carry `continue=p2` receive page two (or a 500 when it is `None`).
async fn spawn_paginated_registration_api(pages: RegistrationPages) -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind paginated API mock");
    let addr = listener.local_addr().unwrap().to_string();
    let requests = Arc::new(AtomicUsize::new(0));
    let task_requests = requests.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let pages = pages.clone();
            let requests = task_requests.clone();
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
                requests.fetch_add(1, Ordering::SeqCst);
                let (status, body) = {
                    let pages = pages.lock().expect("mock pages");
                    if first.contains("continue=p2") {
                        match pages.1.clone() {
                            Some(body) => ("200 OK", body),
                            None => ("500 Internal Server Error", "{}".to_string()),
                        }
                    } else {
                        ("200 OK", pages.0.clone())
                    }
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    (addr, requests)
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
async fn kubernetes_registration_pagination_assembles_every_page_before_reconciling() {
    const SECOND_SYMBOL: &str = "dynpage2";
    let factory = Arc::new(TestFactory::default());
    let page_one = json!({
        "metadata": { "continue": "p2" },
        "items": [{
            "metadata": { "name": "reg-dynusd" },
            "spec": registration(SYMBOL, SYMBOL_ID, "reg-dynusd"),
        }]
    })
    .to_string();
    let page_two = json!({
        "items": [{
            "metadata": { "name": "reg-dynpage2" },
            "spec": registration(SECOND_SYMBOL, SYMBOL_ID + 1, "reg-dynpage2"),
        }]
    })
    .to_string();
    let pages = Arc::new(Mutex::new((page_one.clone(), Some(page_two.clone()))));
    let (api, requests) = spawn_paginated_registration_api(pages.clone()).await;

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
        source_factory: Some(factory),
        ttl_ms: 300,
        grace_ms: 600,
        max_symbols: 8,
        ..DiscoveryConfig::default()
    };
    let running = start(config, Vec::new()).await.expect("start service");

    wait_until("both symbols across two registration pages", || async {
        info_has_symbol(&running, SYMBOL).await && info_has_symbol(&running, SECOND_SYMBOL).await
    })
    .await;
    assert!(
        requests.load(Ordering::SeqCst) >= 2,
        "the list must request both pages"
    );

    let (_, body) = http_get(&running.addr, "/discovery/status").await;
    let status: Value = serde_json::from_str(&body).unwrap();
    let errors_before = status["counters"]["parse_errors_total"]
        .as_u64()
        .unwrap_or(0);

    // A failed continuation page is an incomplete list: keep the previous
    // complete set instead of treating the symbols on later pages as removed.
    *pages.lock().unwrap() = (page_one.clone(), None);
    wait_until("the failed continuation page to be reported", || async {
        let (_, body) = http_get(&running.addr, "/discovery/status").await;
        let value: Value = serde_json::from_str(&body).unwrap();
        value["counters"]["parse_errors_total"]
            .as_u64()
            .is_some_and(|errors| errors > errors_before)
    })
    .await;
    assert!(info_has_symbol(&running, SYMBOL).await);
    assert!(info_has_symbol(&running, SECOND_SYMBOL).await);

    // Only a complete list that omits the second page retires its symbol.
    let complete_without_second = json!({
        "items": [{
            "metadata": { "name": "reg-dynusd" },
            "spec": registration(SYMBOL, SYMBOL_ID, "reg-dynusd"),
        }]
    })
    .to_string();
    *pages.lock().unwrap() = (complete_without_second, Some(page_two));
    wait_until(
        "the symbol omitted from the complete list to retire",
        || async { !info_has_symbol(&running, SECOND_SYMBOL).await },
    )
    .await;
    assert!(info_has_symbol(&running, SYMBOL).await);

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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transient_feed_start_failure_retries_with_backoff_and_recovers() {
    let dir = temp_dir("retry-recover");
    let path = dir.join("registrations.json");
    let factory = Arc::new(TestFactory::default());
    factory.fail_next(2);
    let mut config = Config::for_discovery_test("127.0.0.1:0");
    config.discovery = DiscoveryConfig {
        enabled: true,
        cell: CELL.to_string(),
        file: Some(path.clone()),
        source_factory: Some(factory.clone()),
        ttl_ms: 500,
        grace_ms: 1_000,
        file_poll_ms: 50,
        max_symbols: 8,
        retry_ms: 60,
        retry_max_ms: 120,
        ..DiscoveryConfig::default()
    };
    let running = start(config, Vec::new()).await.expect("start service");
    std::fs::write(
        &path,
        serde_json::to_vec(&vec![registration(SYMBOL, SYMBOL_ID, "reg-dynusd")]).unwrap(),
    )
    .unwrap();

    wait_until("the retryable quarantine", || async {
        let (_, body) = http_get(&running.addr, "/discovery/status").await;
        let value: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        value["quarantined"].as_array().is_some_and(|records| {
            records.iter().any(|record| {
                record["symbol"] == SYMBOL
                    && record["reason"]
                        .as_str()
                        .is_some_and(|reason| reason.contains("source start failed"))
            })
        })
    })
    .await;
    let (_, body) = http_get(&running.addr, "/discovery/status").await;
    let discovery: Value = serde_json::from_str(&body).unwrap();
    let record = discovery["quarantined"]
        .as_array()
        .unwrap()
        .iter()
        .find(|record| record["symbol"] == SYMBOL)
        .expect("quarantine record");
    assert_eq!(true, record["retryable"]);
    assert!(record["attempts"].as_u64().unwrap_or(0) >= 1);
    assert!(record["next_retry_ms"].is_u64());
    assert_eq!(1, discovery["quarantined_count"]);

    // /ready exposes the same quarantined symbol as not ready instead of
    // leaving it invisible while the discovery view reports it.
    let (status, body) = http_get(&running.addr, "/ready").await;
    assert_eq!(503, status);
    let ready: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(false, ready["ready"]);
    assert_eq!(1, ready["discovery"]["quarantined"]);
    assert_eq!(1, ready["quarantined"].as_array().unwrap().len());
    let entry = &ready["symbols"][SYMBOL];
    assert_eq!(false, entry["ready"]);
    assert_eq!(true, entry["quarantined"]);
    assert_eq!("quarantined", entry["state"]);
    assert!(
        entry["quarantine_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("source start failed"))
    );
    let (_, body) = http_get(&running.addr, "/metrics").await;
    let metrics: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(1, metrics["discovery"]["quarantined"]);
    assert_eq!(false, metrics["symbols"][SYMBOL]["ready"]);
    assert_eq!(true, metrics["symbols"][SYMBOL]["quarantined"]);

    wait_until("the recovered live symbol", || async {
        let (_, status_body) = http_get(&running.addr, "/discovery/status").await;
        let status: Value = serde_json::from_str(&status_body).unwrap_or(Value::Null);
        status["quarantined"].as_array().is_some_and(Vec::is_empty)
            && status["counters"]["quarantine_recovered_total"].as_u64() == Some(1)
            && info_has_symbol(&running, SYMBOL).await
    })
    .await;
    let (_, body) = http_get(&running.addr, "/discovery/status").await;
    let discovery: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(0, discovery["quarantined_count"]);
    assert!(
        discovery["counters"]["retry_attempts_total"]
            .as_u64()
            .unwrap()
            >= 2
    );
    assert!(discovery["counters"]["rejected_total"].as_u64().unwrap() >= 2);
    let (_, body) = http_get(&running.addr, "/ready").await;
    let ready: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(0, ready["discovery"]["quarantined"]);
    assert!(ready["quarantined"].as_array().unwrap().is_empty());
    assert_eq!(false, ready["symbols"][SYMBOL]["quarantined"]);

    let tx = factory.sender(SYMBOL);
    tx.send(Ok(snapshot())).await.unwrap();
    tx.send(Ok(heartbeat(2))).await.unwrap();
    wait_until("the recovered symbol ready", || async {
        let (_, body) = http_get(&running.addr, "/ready").await;
        let ready: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        ready["symbols"][SYMBOL]["ready"] == true
            && ready["symbols"][SYMBOL]["quarantined"] == false
    })
    .await;
    assert!(factory.creates() >= 3);

    running.shutdown().await;
    std::fs::remove_dir_all(dir).ok();
}
