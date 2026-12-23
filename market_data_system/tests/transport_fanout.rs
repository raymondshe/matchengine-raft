//! Real NATS and Aeron ingestion fan-out parity (#18c).
//!
//! One deterministic four-stream load (trade, bookTicker, kline and reset
//! depth snapshot) is offered over both real transports into the service.
//! Every WebSocket subscriber must receive the same per-stream frames, byte
//! counts and bounded metrics through either transport.
//!
//! By default NATS uses an in-process Core protocol broker so CI stays
//! self-contained; set `NATS_URL` to exercise a real NATS server. With the
//! `aeron` feature, the combined test also runs the same load through an
//! embedded Aeron media driver and compares both observations.
//!
//! `TRANSPORT_FANOUT_CLIENTS` (default 8) and `TRANSPORT_FANOUT_CYCLES`
//! (default 256) scale the load for evidence runs.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use futures_util::SinkExt;
use futures_util::StreamExt;
use matchengine_marketdata::Config;
use matchengine_marketdata::NatsSpec;
use matchengine_marketdata::RunningService;
use matchengine_marketdata::nats_source;
use matchengine_marketdata::start_with_snapshot_requesters;
use matchengine_raft::market_data::BarRecord;
use matchengine_raft::market_data::BboRecord;
use matchengine_raft::market_data::DepthSnapshotRecord;
use matchengine_raft::market_data::MarketMessage;
use matchengine_raft::market_data::MessageBody;
use matchengine_raft::market_data::STREAM_BAR;
use matchengine_raft::market_data::STREAM_BBO;
use matchengine_raft::market_data::STREAM_DEPTH_SNAPSHOT;
use matchengine_raft::market_data::STREAM_TRADE;
use matchengine_raft::market_data::TradeRecord;
use matchengine_raft::market_data::flags;
use matchengine_raft::market_data::wire;
use matchengine_raft::order_book::DepthLevel;
use matchengine_raft::order_book::FeeAsset;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::MatchErrors;
use matchengine_raft::order_book::OrderSide;
use serde_json::Value;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

#[cfg(feature = "aeron")]
use matchengine_marketdata::AeronSpec;
#[cfg(feature = "aeron")]
use matchengine_marketdata::aeron_source_with_requester;
#[cfg(feature = "aeron")]
use rusteron_client::Aeron;
#[cfg(feature = "aeron")]
use rusteron_client::AeronContext;
#[cfg(feature = "aeron")]
use rusteron_client::AeronPublication;
#[cfg(feature = "aeron")]
use rusteron_client::cformat;
#[cfg(feature = "aeron")]
use rusteron_media_driver::testing::EmbeddedDriver;

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

const DEFAULT_CLIENTS: usize = 8;
const DEFAULT_CYCLES: usize = 256;
const SNAPSHOT_LEVELS: usize = 20;
const FRAMES_PER_CLIENT_PER_CYCLE: usize = 5;
const STREAMS: [&str; 4] = [
    "eurusd@trade",
    "eurusd@bookTicker",
    "eurusd@depth@100ms",
    "eurusd@kline_1s",
];

fn fixed(value: &str) -> Fixed {
    value.parse().unwrap()
}

fn env_size(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|value: &usize| *value > 0)
        .unwrap_or(default)
}

fn message(
    stream: u16,
    flags: u16,
    market_seq: u64,
    ts_ms: u64,
    body: MessageBody,
) -> MarketMessage {
    MarketMessage {
        stream,
        flags,
        market_seq,
        sub_seq: 0,
        log_index: market_seq + 1,
        ordinal: 0,
        epoch: 1,
        leader_id: 1,
        ts_ms,
        symbol_id: 0,
        body,
    }
}

fn snapshot(seq: u64, ts_ms: u64) -> MarketMessage {
    let bids = (0..SNAPSHOT_LEVELS)
        .map(|index| DepthLevel {
            price: fixed("1.085") - Fixed::from_units(index as i128 * 1_000_000_000_000),
            volume: fixed("10"),
            orders: 1,
        })
        .collect();
    let asks = (0..SNAPSHOT_LEVELS)
        .map(|index| DepthLevel {
            price: fixed("1.086") + Fixed::from_units(index as i128 * 1_000_000_000_000),
            volume: fixed("5"),
            orders: 2,
        })
        .collect();
    message(
        STREAM_DEPTH_SNAPSHOT,
        flags::SNAPSHOT | flags::RESET,
        seq,
        ts_ms,
        MessageBody::DepthSnapshot(DepthSnapshotRecord { bids, asks }),
    )
}

/// Startup snapshot used while polling `/ready`. It deliberately omits RESET:
/// once the first seed is accepted, any duplicate seed published before the
/// readiness poll observes it is ignored by the feed instead of broadcasting a
/// late `resync` + `depthSnapshot` pair to clients that have just subscribed.
fn seed_snapshot() -> MarketMessage {
    let mut message = snapshot(0, 900);
    message.flags = flags::SNAPSHOT;
    message
}

fn bbo(seq: u64, ts_ms: u64) -> MarketMessage {
    message(
        STREAM_BBO,
        0,
        seq,
        ts_ms,
        MessageBody::Bbo(BboRecord {
            last_trade: Some(fixed("1.085")),
            bid: fixed("1.085"),
            bid_volume: fixed("10"),
            ask: fixed("1.086"),
            ask_volume: fixed("5"),
            mid: Some(fixed("1.0855")),
            spread: Some(fixed("0.001")),
        }),
    )
}

fn trade(seq: u64, ts_ms: u64) -> MarketMessage {
    message(
        STREAM_TRADE,
        0,
        seq,
        ts_ms,
        MessageBody::Trade(vec![TradeRecord {
            log_index: seq + 1,
            ordinal: 0,
            ts_ms,
            price: fixed("1.085"),
            volume: fixed("4"),
            quote_volume: fixed("4.34"),
            taker_fee: fixed("0.00868"),
            taker_fee_asset: Some(FeeAsset::Quote),
            maker_fee: fixed("0.004"),
            maker_fee_asset: Some(FeeAsset::Base),
            error: MatchErrors::NONE,
            taker_side: OrderSide::Buy,
            taker_sequence: seq,
            maker_sequence: 0,
        }]),
    )
}

fn bar(seq: u64, window_start_ms: u64) -> MarketMessage {
    let price = fixed("1.085");
    message(
        STREAM_BAR,
        flags::BAR_CLOSE,
        seq,
        window_start_ms + 900,
        MessageBody::Bar(BarRecord {
            interval_ms: 1_000,
            window_start_ms,
            last_ts_ms: window_start_ms + 900,
            open: price,
            high: price,
            low: price,
            close: price,
            volume: fixed("4"),
            trade_count: 1,
            bar_seq: seq,
        }),
    )
}

/// Four wire frames per cycle: trade/BBO/bar first, then a reset snapshot.
/// The test waits for the three non-snapshot outputs to drain before offering
/// snapshots so the shape does not depend on cross-stream polling order while
/// the snapshot stream itself is still each fragmented frame under load.
struct LoadPlan {
    streams: Vec<(u16, Vec<u8>)>,
    snapshots: Vec<(u16, Vec<u8>)>,
}

fn load_plan(cycles: usize) -> LoadPlan {
    let mut streams = Vec::with_capacity(cycles * 3);
    let mut snapshots = Vec::with_capacity(cycles);
    for cycle in 0..cycles {
        let base_ts = 10_000 + cycle as u64 * 10_000;
        let trade_seq = cycle as u64 * 4 + 1;
        let bbo_seq = trade_seq + 1;
        let bar_seq = trade_seq + 2;
        let snapshot_seq = trade_seq + 3;
        for message in [
            trade(trade_seq, base_ts),
            bbo(bbo_seq, base_ts + 1),
            // Keep the bar window disjoint from trade windows so the kline
            // payload does not depend on cross-stream processing order.
            bar(bar_seq, base_ts + 1_000),
        ] {
            streams.push((message.stream, wire::encode(&message)));
        }
        let message = snapshot(snapshot_seq, base_ts + 2_000);
        snapshots.push((message.stream, wire::encode(&message)));
    }
    LoadPlan { streams, snapshots }
}

fn fanout_config(clients: usize, cycles: usize) -> Config {
    let mut config = Config::for_test("127.0.0.1:0");
    config.max_connections = clients + 4;
    config.max_subscriptions = clients * STREAMS.len() * 2 + 32;
    config.max_streams = STREAMS.len() + 4;
    config.fast_max_streams = STREAMS.len() + 4;
    config.queue = cycles
        .saturating_mul(FRAMES_PER_CLIENT_PER_CYCLE)
        .max(1_024);
    config.max_queue_bytes = 32 * 1_024 * 1_024;
    config.max_total_queue_bytes = 256 * 1_024 * 1_024;
    config.broadcast_capacity = cycles.max(1_024) + 64;
    config.snapshot_levels = SNAPSHOT_LEVELS;
    // Exact mode: latest-value streams are not wall-clock conflated, so every
    // transport produces the same deterministic per-stream frames.
    config.terminal_conflation_ms = 0;
    config.terminal_max_frames_per_second = 0;
    config
}

async fn http_get(addr: &str, path: &str) -> (u16, Value) {
    let mut stream = tokio::net::TcpStream::connect(addr)
        .await
        .expect("HTTP connect");
    let request = format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let text = String::from_utf8_lossy(&response);
    let status = text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("");
    (status, serde_json::from_str(body).expect("HTTP JSON"))
}

async fn wait_ready(addr: &str) {
    for _ in 0..200 {
        if http_get(addr, "/ready").await.0 == 200 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (_, metrics) = http_get(addr, "/metrics").await;
    panic!("transport fanout service did not become ready: {metrics}");
}

async fn wait_frames_encoded(addr: &str, expected: u64) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let (_, metrics) = http_get(addr, "/metrics").await;
        if metrics["frames_encoded"].as_u64().unwrap_or_default() >= expected {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {expected} encoded frames: {metrics}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn classify(raw: &str) -> Result<(&'static str, Value), String> {
    let value: Value =
        serde_json::from_str(raw).map_err(|error| format!("invalid JSON frame: {error}"))?;
    let kind = match value["e"].as_str() {
        Some("trade") => "trade",
        Some("kline") => "kline",
        Some("depthSnapshot") => "depthSnapshot",
        Some("resync") => "resync",
        _ if value["e"].is_null() && value["b"].is_string() && value["a"].is_string() => {
            "bookTicker"
        }
        _ => return Err(format!("unexpected frame: {raw}")),
    };
    Ok((kind, value))
}

struct ClientCapture {
    frames: BTreeMap<String, Vec<String>>,
    bytes: usize,
    max_frame_bytes: usize,
}

async fn next_text(ws: &mut Ws) -> Result<String, String> {
    let frame = tokio::time::timeout(Duration::from_secs(10), ws.next())
        .await
        .map_err(|_| "websocket frame timed out".to_string())?
        .ok_or_else(|| "websocket closed".to_string())?
        .map_err(|error| format!("websocket error: {error}"))?;
    match frame {
        Message::Text(text) => Ok(text.to_string()),
        other => Err(format!("expected text frame, got {other:?}")),
    }
}

async fn run_client(
    addr: String,
    expected: usize,
    ready: oneshot::Sender<()>,
) -> Result<ClientCapture, String> {
    let (mut ws, _) = tokio::time::timeout(
        Duration::from_secs(10),
        tokio_tungstenite::connect_async(format!("ws://{addr}/ws")),
    )
    .await
    .map_err(|_| "websocket connect timed out".to_string())?
    .map_err(|error| format!("websocket connect failed: {error}"))?;
    let params: Vec<String> = STREAMS
        .iter()
        .map(|stream| format!("\"{stream}\""))
        .collect();
    let subscribe = format!(
        r#"{{"method":"SUBSCRIBE","params":[{}],"id":1}}"#,
        params.join(",")
    );
    ws.send(Message::text(subscribe))
        .await
        .map_err(|error| format!("subscribe failed: {error}"))?;
    // Subscribe-time cached snapshots precede the control result; discard
    // them so the captured shape contains only the post-subscribe load.
    loop {
        let raw = next_text(&mut ws).await?;
        let value: Value = serde_json::from_str(&raw).map_err(|error| error.to_string())?;
        if value["id"] == 1 {
            break;
        }
    }
    let _ = ready.send(());
    let mut frames = BTreeMap::new();
    let mut bytes = 0usize;
    let mut max_frame_bytes = 0usize;
    for index in 0..expected {
        let raw = next_text(&mut ws).await.map_err(|error| {
            let counts: BTreeMap<String, usize> = frames
                .iter()
                .map(|(kind, values): (&String, &Vec<String>)| (kind.clone(), values.len()))
                .collect();
            format!("frame {index}/{expected} after {counts:?}: {error}")
        })?;
        let (kind, _) = classify(&raw)?;
        bytes += raw.len();
        max_frame_bytes = max_frame_bytes.max(raw.len());
        frames
            .entry(kind.to_string())
            .or_insert_with(Vec::new)
            .push(raw);
    }
    Ok(ClientCapture {
        frames,
        bytes,
        max_frame_bytes,
    })
}

type ClientTask = JoinHandle<Result<ClientCapture, String>>;

struct SpawnedClients {
    ready: Vec<oneshot::Receiver<()>>,
    handles: Vec<ClientTask>,
}

fn spawn_clients(addr: String, clients: usize, cycles: usize) -> SpawnedClients {
    let expected = cycles * FRAMES_PER_CLIENT_PER_CYCLE;
    let mut ready = Vec::with_capacity(clients);
    let mut handles = Vec::with_capacity(clients);
    for _ in 0..clients {
        let (ready_tx, ready_rx) = oneshot::channel();
        ready.push(ready_rx);
        handles.push(tokio::spawn(run_client(addr.clone(), expected, ready_tx)));
    }
    SpawnedClients { ready, handles }
}

async fn await_clients(ready: Vec<oneshot::Receiver<()>>) {
    let all = async move {
        for rx in ready {
            let _ = rx.await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), all)
        .await
        .expect("clients did not subscribe in time");
}

async fn collect_clients(
    handles: Vec<JoinHandle<Result<ClientCapture, String>>>,
) -> Result<Vec<ClientCapture>, String> {
    let mut captures = Vec::with_capacity(handles.len());
    for handle in handles {
        let joined = tokio::time::timeout(Duration::from_secs(30), handle)
            .await
            .map_err(|_| "client collection timed out".to_string())?
            .map_err(|error| format!("client task panicked: {error}"))?;
        captures.push(joined?);
    }
    Ok(captures)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FanoutShape {
    clients: usize,
    cycles: usize,
    frames_per_client: usize,
    bytes_per_client: usize,
    max_frame_bytes: usize,
    kind_counts: BTreeMap<String, usize>,
    kind_bytes: BTreeMap<String, usize>,
    frames_encoded: u64,
    published: u64,
}

struct Observation {
    shape: FanoutShape,
    frames: BTreeMap<String, Vec<String>>,
    queue_peak: u64,
    metrics: Value,
    elapsed_ms: u128,
}

async fn finish_observation(
    running: RunningService,
    clients: usize,
    cycles: usize,
    captures: Vec<ClientCapture>,
) -> Observation {
    assert_eq!(clients, captures.len());
    let expected_per_kind = cycles;
    let expected_total = cycles * FRAMES_PER_CLIENT_PER_CYCLE;
    let first = &captures[0];
    let mut kind_counts = BTreeMap::new();
    let mut kind_bytes = BTreeMap::new();
    for (kind, frames) in &first.frames {
        kind_counts.insert(kind.clone(), frames.len());
        kind_bytes.insert(kind.clone(), frames.iter().map(String::len).sum::<usize>());
    }
    assert_eq!(
        kind_counts.len(),
        FRAMES_PER_CLIENT_PER_CYCLE,
        "unexpected frame kinds: {kind_counts:?}"
    );
    for (kind, count) in &kind_counts {
        assert_eq!(
            expected_per_kind, *count,
            "{kind} frame count differed from the exact-mode load shape"
        );
    }
    assert_eq!(
        expected_total,
        first.frames.values().map(Vec::len).sum::<usize>()
    );

    for (index, capture) in captures.iter().enumerate().skip(1) {
        assert_eq!(
            first.frames, capture.frames,
            "client {index} received different per-stream frames"
        );
        assert_eq!(first.bytes, capture.bytes);
        assert_eq!(first.max_frame_bytes, capture.max_frame_bytes);
    }

    let (status, metrics) = http_get(&running.addr, "/metrics").await;
    assert_eq!(200, status);
    for key in [
        "decode_errors",
        "source_losses",
        "gaps",
        "broadcast_lag",
        "terminal_conflated",
        "terminal_throttled",
        "slow_closes",
        "close_code_1013",
    ] {
        assert_eq!(0, metrics[key], "{key} must stay zero: {metrics}");
    }
    let expected_encoded = (clients * expected_total) as u64;
    assert_eq!(
        expected_encoded,
        metrics["frames_encoded"].as_u64().expect("frames_encoded"),
        "ingested frames were not fanned out exactly once per client"
    );
    assert_eq!(
        (cycles * FRAMES_PER_CLIENT_PER_CYCLE) as u64,
        metrics["published"].as_u64().expect("published"),
        "service publication shape differed from the load shape"
    );
    let queue_peak = metrics["queue_peak"].as_u64().unwrap_or_default();
    assert!(
        queue_peak <= cycles as u64 * FRAMES_PER_CLIENT_PER_CYCLE as u64,
        "queue peak {queue_peak} exceeded the configured bound"
    );

    let shape = FanoutShape {
        clients,
        cycles,
        frames_per_client: expected_total,
        bytes_per_client: first.bytes,
        max_frame_bytes: first.max_frame_bytes,
        kind_counts,
        kind_bytes,
        frames_encoded: metrics["frames_encoded"].as_u64().unwrap_or_default(),
        published: metrics["published"].as_u64().unwrap_or_default(),
    };
    running.shutdown().await;
    Observation {
        shape,
        frames: first.frames.clone(),
        queue_peak,
        metrics,
        elapsed_ms: 0,
    }
}

fn assert_shape(label: &str, observation: &Observation, clients: usize, cycles: usize) {
    let shape = &observation.shape;
    assert_eq!(clients, shape.clients);
    assert_eq!(cycles, shape.cycles);
    assert_eq!(
        cycles * FRAMES_PER_CLIENT_PER_CYCLE,
        shape.frames_per_client
    );
    assert!(shape.max_frame_bytes > 0);
    assert_eq!(
        FRAMES_PER_CLIENT_PER_CYCLE,
        observation.frames.len(),
        "per-stream frame set is incomplete"
    );
    for (kind, frames) in &observation.frames {
        assert_eq!(Some(&frames.len()), shape.kind_counts.get(kind));
    }
    assert_eq!(0, observation.metrics["decode_errors"]);
    println!(
        "transport_fanout {label}: clients={} cycles={} frames_per_client={} total_frames={} bytes_per_client={} max_frame={} queue_peak={} elapsed_ms={} kinds={:?}",
        shape.clients,
        shape.cycles,
        shape.frames_per_client,
        shape.frames_encoded,
        shape.bytes_per_client,
        shape.max_frame_bytes,
        observation.queue_peak,
        observation.elapsed_ms,
        shape.kind_counts
    );
}

// --- NATS transport -------------------------------------------------------

struct FakeNatsSubscriber {
    conn: u64,
    sid: String,
    subject: String,
    writer: Arc<tokio::sync::Mutex<tokio::net::tcp::OwnedWriteHalf>>,
}

#[derive(Default)]
struct FakeNatsState {
    next_conn: AtomicU64,
    subscribers: tokio::sync::Mutex<Vec<FakeNatsSubscriber>>,
}

struct FakeNatsBroker {
    url: String,
    task: JoinHandle<()>,
}

impl Drop for FakeNatsBroker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn nats_subject_matches(pattern: &str, subject: &str) -> bool {
    let pattern: Vec<&str> = pattern.split('.').collect();
    let subject: Vec<&str> = subject.split('.').collect();
    for (index, token) in pattern.iter().enumerate() {
        if *token == ">" {
            return true;
        }
        let Some(actual) = subject.get(index) else {
            return false;
        };
        if *token != "*" && token != actual {
            return false;
        }
    }
    pattern.len() == subject.len()
}

async fn fake_nats_connection(conn: u64, stream: tokio::net::TcpStream, state: Arc<FakeNatsState>) {
    let (reader, writer) = stream.into_split();
    let writer = Arc::new(tokio::sync::Mutex::new(writer));
    {
        let mut writer = writer.lock().await;
        let _ = writer
            .write_all(
                b"INFO {\"server_id\":\"test\",\"server_name\":\"test\",\"version\":\"2.10.0\",\"proto\":1,\"host\":\"127.0.0.1\",\"port\":4222,\"headers\":false,\"auth_required\":false,\"tls_required\":false,\"max_payload\":1048576}\r\n",
            )
            .await;
    }
    let mut reader = tokio::io::BufReader::new(reader);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if let Some(rest) = trimmed.strip_prefix("PUB ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            let Some(subject) = parts.first() else {
                break;
            };
            let Some(size) = parts.last().and_then(|size| size.parse::<usize>().ok()) else {
                break;
            };
            let mut payload = vec![0u8; size];
            if reader.read_exact(&mut payload).await.is_err() {
                break;
            }
            let mut crlf = [0u8; 2];
            if reader.read_exact(&mut crlf).await.is_err() {
                break;
            }
            let targets: Vec<(String, _)> = {
                let subscribers = state.subscribers.lock().await;
                subscribers
                    .iter()
                    .filter(|subscriber| nats_subject_matches(&subscriber.subject, subject))
                    .map(|subscriber| (subscriber.sid.clone(), subscriber.writer.clone()))
                    .collect()
            };
            for (sid, writer) in targets {
                let mut writer = writer.lock().await;
                let header = format!("MSG {subject} {sid} {size}\r\n");
                if writer.write_all(header.as_bytes()).await.is_err()
                    || writer.write_all(&payload).await.is_err()
                    || writer.write_all(b"\r\n").await.is_err()
                {
                    break;
                }
            }
        } else if let Some(rest) = trimmed.strip_prefix("SUB ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() >= 2
                && let (Some(subject), Some(sid)) = (parts.first(), parts.last())
            {
                state.subscribers.lock().await.push(FakeNatsSubscriber {
                    conn,
                    sid: sid.to_string(),
                    subject: subject.to_string(),
                    writer: writer.clone(),
                });
            }
        } else if let Some(rest) = trimmed.strip_prefix("UNSUB ") {
            let sid = rest.split_whitespace().next().unwrap_or("");
            state
                .subscribers
                .lock()
                .await
                .retain(|subscriber| subscriber.conn != conn || subscriber.sid != sid);
        } else if trimmed.starts_with("PING") {
            let _ = writer.lock().await.write_all(b"PONG\r\n").await;
        }
    }
    state
        .subscribers
        .lock()
        .await
        .retain(|subscriber| subscriber.conn != conn);
}

async fn spawn_fake_nats_broker() -> FakeNatsBroker {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(FakeNatsState::default());
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let conn = state.next_conn.fetch_add(1, Ordering::Relaxed);
            let state = state.clone();
            tokio::spawn(fake_nats_connection(conn, stream, state));
        }
    });
    FakeNatsBroker {
        url: format!("nats://{addr}"),
        task,
    }
}

async fn run_nats(clients: usize, cycles: usize) -> Observation {
    let started = std::time::Instant::now();
    let configured = std::env::var("NATS_URL").ok();
    let broker = if configured.is_some() {
        None
    } else {
        Some(spawn_fake_nats_broker().await)
    };
    let url = configured.unwrap_or_else(|| broker.as_ref().expect("broker").url.clone());
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let prefix = format!("md.test.fanout.{}.{}", std::process::id(), nanos);
    let spec = NatsSpec {
        url: url.clone(),
        subject_prefix: prefix.clone(),
        stream_base: 2001,
    };
    let source = nats_source(&spec, 0);
    let config = fanout_config(clients, cycles);
    let symbol = config.symbols[0].clone();
    let running = start_with_snapshot_requesters(
        config,
        vec![(symbol.clone(), source.frames)],
        HashMap::from([(symbol.symbol.clone(), source.requester)]),
    )
    .await
    .expect("start NATS service");

    let publisher = async_nats::connect(&url)
        .await
        .expect("connect NATS publisher");
    let seed = wire::encode(&seed_snapshot());
    let seed_subject = format!("{prefix}.{STREAM_DEPTH_SNAPSHOT}");
    let addr = running.addr.clone();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let _ = publisher
            .publish(seed_subject.clone(), seed.clone().into())
            .await;
        let _ = publisher.flush().await;
        if http_get(&addr, "/ready").await.0 == 200 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "NATS transport did not deliver a startup snapshot"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    wait_ready(&addr).await;

    let plan = load_plan(cycles);
    let spawned = spawn_clients(addr.clone(), clients, cycles);
    await_clients(spawned.ready).await;
    for (stream, payload) in &plan.streams {
        publisher
            .publish(format!("{prefix}.{stream}"), payload.clone().into())
            .await
            .expect("NATS publish");
    }
    publisher.flush().await.expect("NATS flush");
    wait_frames_encoded(&addr, (clients * cycles * 3) as u64).await;
    for (stream, payload) in &plan.snapshots {
        publisher
            .publish(format!("{prefix}.{stream}"), payload.clone().into())
            .await
            .expect("NATS snapshot publish");
    }
    publisher.flush().await.expect("NATS snapshot flush");
    let captures = match collect_clients(spawned.handles).await {
        Ok(captures) => captures,
        Err(error) => {
            let (_, metrics) = http_get(&running.addr, "/metrics").await;
            panic!("NATS clients failed: {error}; metrics={metrics}");
        }
    };
    let mut observation = finish_observation(running, clients, cycles, captures).await;
    observation.elapsed_ms = started.elapsed().as_millis();
    drop(broker);
    observation
}

// --- Aeron transport ------------------------------------------------------

#[cfg(feature = "aeron")]
fn test_aeron_context(dir: &str) -> AeronContext {
    let context = AeronContext::new().expect("Aeron context");
    context.set_dir(&cformat!("{dir}")).expect("set Aeron dir");
    context
        .set_error_handler(Some(|code: i32, message: &str| {
            eprintln!("Aeron test client error ({code}): {message}");
        }))
        .expect("Aeron error handler");
    context
}

#[cfg(feature = "aeron")]
fn aeron_publication(aeron: &Aeron, stream: u16) -> AeronPublication {
    let poller = aeron
        .async_add_publication(&cformat!("aeron:ipc"), i32::from(stream))
        .expect("create Aeron publication");
    poller
        .poll_blocking(Duration::from_secs(5))
        .expect("resolve Aeron publication")
}

#[cfg(feature = "aeron")]
async fn wait_aeron_connected(publication: &AeronPublication) {
    for _ in 0..1_000 {
        if publication.is_connected() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("Aeron publication never connected");
}

#[cfg(feature = "aeron")]
async fn offer_aeron(publication: &AeronPublication, payload: &[u8]) {
    for _ in 0..20_000 {
        match publication.offer(payload) {
            Ok(position) if position >= payload.len() as i64 => return,
            Ok(_) => {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            Err(error) if error.is_retryable() => {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            Err(error) => panic!("Aeron offer failed: {error}"),
        }
    }
    panic!("Aeron publication stayed backpressured");
}

#[cfg(feature = "aeron")]
async fn run_aeron(clients: usize, cycles: usize) -> Observation {
    let started = std::time::Instant::now();
    let driver = EmbeddedDriver::launch().expect("embedded Aeron driver");
    let dir = driver.dir().to_string();
    let spec = AeronSpec {
        channel: "aeron:ipc".to_string(),
        stream_base: 2001,
        dir: Some(dir.clone()),
        embedded: false,
    };
    let source = aeron_source_with_requester(&spec, 0)
        .await
        .expect("Aeron source");
    let config = fanout_config(clients, cycles);
    let symbol = config.symbols[0].clone();
    let running = start_with_snapshot_requesters(
        config,
        vec![(symbol.clone(), source.frames)],
        HashMap::from([(symbol.symbol.clone(), source.requester)]),
    )
    .await
    .expect("start Aeron service");

    let context = test_aeron_context(&dir);
    let aeron = Aeron::new(&context).expect("Aeron client");
    aeron.start().expect("start Aeron client");
    let snapshot_publication = aeron_publication(&aeron, STREAM_DEPTH_SNAPSHOT);
    let bbo_publication = aeron_publication(&aeron, STREAM_BBO);
    let trade_publication = aeron_publication(&aeron, STREAM_TRADE);
    let bar_publication = aeron_publication(&aeron, STREAM_BAR);
    for publication in [
        &snapshot_publication,
        &bbo_publication,
        &trade_publication,
        &bar_publication,
    ] {
        wait_aeron_connected(publication).await;
    }

    let addr = running.addr.clone();
    let seed = wire::encode(&seed_snapshot());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        offer_aeron(&snapshot_publication, &seed).await;
        if http_get(&addr, "/ready").await.0 == 200 {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            let (status, ready) = http_get(&addr, "/ready").await;
            let (_, metrics) = http_get(&addr, "/metrics").await;
            panic!(
                "Aeron transport did not deliver a startup snapshot (ready={status} {ready}, metrics={metrics})"
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    wait_ready(&addr).await;

    let plan = load_plan(cycles);
    let spawned = spawn_clients(addr.clone(), clients, cycles);
    await_clients(spawned.ready).await;
    for (stream, payload) in &plan.streams {
        let publication = match *stream {
            STREAM_TRADE => &trade_publication,
            STREAM_BBO => &bbo_publication,
            STREAM_BAR => &bar_publication,
            other => panic!("unexpected load stream {other}"),
        };
        offer_aeron(publication, payload).await;
    }
    wait_frames_encoded(&addr, (clients * cycles * 3) as u64).await;
    for (stream, payload) in &plan.snapshots {
        assert_eq!(*stream, STREAM_DEPTH_SNAPSHOT);
        offer_aeron(&snapshot_publication, payload).await;
    }
    let captures = match collect_clients(spawned.handles).await {
        Ok(captures) => captures,
        Err(error) => {
            let (_, metrics) = http_get(&running.addr, "/metrics").await;
            panic!("Aeron clients failed: {error}; metrics={metrics}");
        }
    };
    let mut observation = finish_observation(running, clients, cycles, captures).await;
    observation.elapsed_ms = started.elapsed().as_millis();
    observation
}

#[cfg(not(feature = "aeron"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nats_source_passes_fanout_shape_under_load() {
    let clients = env_size("TRANSPORT_FANOUT_CLIENTS", DEFAULT_CLIENTS);
    let cycles = env_size("TRANSPORT_FANOUT_CYCLES", DEFAULT_CYCLES);
    let observation = run_nats(clients, cycles).await;
    assert_shape("nats", &observation, clients, cycles);
}

#[cfg(feature = "aeron")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nats_and_aeron_ingestion_pass_the_same_fanout_shape_under_load() {
    let clients = env_size("TRANSPORT_FANOUT_CLIENTS", DEFAULT_CLIENTS);
    let cycles = env_size("TRANSPORT_FANOUT_CYCLES", DEFAULT_CYCLES);
    println!("transport_fanout: running NATS load ({clients} clients x {cycles} cycles)");
    let nats = run_nats(clients, cycles).await;
    println!("transport_fanout: running Aeron load ({clients} clients x {cycles} cycles)");
    let aeron = run_aeron(clients, cycles).await;
    assert_shape("nats", &nats, clients, cycles);
    assert_shape("aeron", &aeron, clients, cycles);
    assert_eq!(
        nats.shape, aeron.shape,
        "NATS and Aeron fan-out shapes differ"
    );
    assert_eq!(
        nats.frames, aeron.frames,
        "NATS and Aeron delivered different per-stream frames"
    );
    println!(
        "transport_fanout parity: NATS and Aeron match ({} frames, {} bytes/client, max_frame={} B)",
        nats.shape.frames_encoded, nats.shape.bytes_per_client, nats.shape.max_frame_bytes
    );
    let _ = (&nats.metrics, &aeron.metrics);
}
