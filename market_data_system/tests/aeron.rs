//! End-to-end Aeron transport test: publish engine wire frames over an embedded
//! media driver and consume them through the service's WebSocket API.

#![cfg(feature = "aeron")]

use std::time::Duration;

use futures_util::SinkExt;
use futures_util::StreamExt;
use matchengine_marketdata::AeronSpec;
use matchengine_marketdata::Config;
use matchengine_marketdata::aeron_source;
use matchengine_marketdata::aeron_source_with_requester;
use matchengine_marketdata::start;
use matchengine_marketdata::start_with_snapshot_requesters;
use matchengine_raft::market_data::BboRecord;
use matchengine_raft::market_data::DepthSnapshotRecord;
use matchengine_raft::market_data::HEARTBEAT_SUB_SEQ;
use matchengine_raft::market_data::LevelUpdate;
use matchengine_raft::market_data::MarketMessage;
use matchengine_raft::market_data::MessageBody;
use matchengine_raft::market_data::STREAM_BBO;
use matchengine_raft::market_data::STREAM_DEPTH_DELTA;
use matchengine_raft::market_data::STREAM_DEPTH_SNAPSHOT;
use matchengine_raft::market_data::STREAM_STATUS;
use matchengine_raft::market_data::STREAM_TRADE;
use matchengine_raft::market_data::StatusRecord;
use matchengine_raft::market_data::TradeRecord;
use matchengine_raft::market_data::flags;
use matchengine_raft::market_data::request;
use matchengine_raft::market_data::request::SnapshotRequest;
use matchengine_raft::market_data::wire;
use matchengine_raft::order_book::DepthLevel;
use matchengine_raft::order_book::FeeAsset;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::MatchErrors;
use matchengine_raft::order_book::OrderSide;
use rusteron_client::Aeron;
use rusteron_client::AeronContext;
use rusteron_client::AeronPublication;
use rusteron_client::Handlers;
use rusteron_client::cformat;
use rusteron_media_driver::testing::EmbeddedDriver;
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Embedded media drivers conflict when two tests start one at the same time.
static AERON_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Test clients must not inherit Aeron's default C error handler, which calls
/// `exit(EXIT_FAILURE)` if a media driver stops while teardown is racing.
fn test_context(dir: &str) -> AeronContext {
    let context = AeronContext::new().expect("context");
    context.set_dir(&cformat!("{dir}")).expect("set dir");
    context
        .set_error_handler(Some(|code: i32, message: &str| {
            eprintln!("Aeron test client error ({code}): {message}");
        }))
        .expect("error handler");
    context
}

fn fixed(value: &str) -> Fixed {
    value.parse().unwrap()
}

fn message(stream: u16, flags: u16, seq: u64, body: MessageBody) -> MarketMessage {
    MarketMessage {
        stream,
        flags,
        market_seq: seq,
        sub_seq: 0,
        log_index: seq + 1,
        ordinal: 0,
        epoch: 1,
        leader_id: 1,
        ts_ms: 1_000 + seq,
        symbol_id: 0,
        body,
    }
}

fn snapshot() -> MarketMessage {
    message(
        STREAM_DEPTH_SNAPSHOT,
        flags::SNAPSHOT | flags::RESET,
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
                orders: 1,
            }],
        }),
    )
}

fn large_snapshot(levels: usize) -> MarketMessage {
    let bids = (0..levels)
        .map(|index| DepthLevel {
            price: fixed("1.085") - Fixed::from_units(index as i128 * 1_000_000_000_000),
            volume: fixed("10"),
            orders: 1,
        })
        .collect();
    let asks = (0..levels)
        .map(|index| DepthLevel {
            price: fixed("1.086") + Fixed::from_units(index as i128 * 1_000_000_000_000),
            volume: fixed("5"),
            orders: 1,
        })
        .collect();
    message(
        STREAM_DEPTH_SNAPSHOT,
        flags::SNAPSHOT | flags::RESET,
        0,
        MessageBody::DepthSnapshot(DepthSnapshotRecord { bids, asks }),
    )
}

fn bbo() -> MarketMessage {
    message(
        STREAM_BBO,
        0,
        1,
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

fn delta() -> MarketMessage {
    message(
        STREAM_DEPTH_DELTA,
        0,
        2,
        MessageBody::DepthDelta(vec![LevelUpdate {
            side: OrderSide::Buy,
            level: DepthLevel {
                price: fixed("1.084"),
                volume: fixed("3"),
                orders: 1,
            },
        }]),
    )
}

fn heartbeat(seq: u64) -> MarketMessage {
    let mut message = message(
        STREAM_STATUS,
        0,
        seq,
        MessageBody::Status(StatusRecord {
            last_log_index: seq + 1,
            last_ordinal: 0,
            last_market_seq: seq,
            last_sub_seq: 0,
            applied_index: seq + 1,
            book_sequence: seq,
            pending_stops: 0,
        }),
    );
    message.sub_seq = HEARTBEAT_SUB_SEQ;
    message.ts_ms = 1_500;
    message
}

fn trade(seq: u64) -> MarketMessage {
    message(
        STREAM_TRADE,
        0,
        seq,
        MessageBody::Trade(vec![TradeRecord {
            log_index: seq + 1,
            ordinal: 0,
            ts_ms: 1_000 + seq,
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

fn publication(aeron: &Aeron, stream: u16) -> AeronPublication {
    let poller = aeron
        .async_add_publication(&cformat!("aeron:ipc"), i32::from(stream))
        .expect("create publication");
    poller
        .poll_blocking(Duration::from_secs(5))
        .expect("resolve publication")
}

/// Waits until a subscriber image is connected to the publication.
async fn wait_connected(publication: &AeronPublication) {
    for _ in 0..1_000 {
        if publication.is_connected() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("Aeron publication never connected");
}

/// Offers until the subscription image is connected.
async fn publish(publication: &AeronPublication, message: &MarketMessage) {
    let payload = wire::encode(message);
    for _ in 0..2_000 {
        match publication.offer(&payload) {
            Ok(_) => return,
            Err(error) if error.is_retryable() => {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Err(error) => panic!("Aeron offer failed: {error}"),
        }
    }
    panic!("Aeron publication never connected");
}

async fn publish_bytes(publication: &AeronPublication, payload: &[u8]) {
    for _ in 0..2_000 {
        match publication.offer(payload) {
            Ok(_) => return,
            Err(error) if error.is_retryable() => {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Err(error) => panic!("Aeron offer failed: {error}"),
        }
    }
    panic!("Aeron publication never connected");
}

async fn http_get(addr: &str, path: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.expect("HTTP connect");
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

async fn wait_ready(addr: &str, expected: u16) {
    for _ in 0..200 {
        let (status, _) = http_get(addr, "/ready").await;
        if status == expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let (_, body) = http_get(addr, "/ready").await;
    let (_, metrics) = http_get(addr, "/metrics").await;
    panic!("readiness did not become {expected}: {body} {metrics}");
}

async fn next_json(ws: &mut Ws) -> Value {
    let frame = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .expect("websocket frame timed out")
        .expect("websocket closed")
        .expect("websocket error");
    match frame {
        Message::Text(text) => serde_json::from_str(text.as_str()).expect("valid JSON"),
        other => panic!("expected text frame, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn aeron_channel_feeds_the_service() {
    let _guard = AERON_TEST_LOCK.lock().await;
    let driver = EmbeddedDriver::launch().expect("embedded driver");
    let dir = driver.dir().to_string();

    // The service connects to the same driver through `aeron_dir` (no embedded
    // driver of its own) and subscribes to the seven feed streams.
    let config = Config::for_test("127.0.0.1:0");
    let aeron_spec = AeronSpec {
        channel: "aeron:ipc".to_string(),
        stream_base: 2001,
        dir: Some(dir.clone()),
        embedded: false,
    };
    let source = aeron_source(&aeron_spec).await.expect("Aeron source");
    let spec = config.symbols[0].clone();
    let running = start(config, vec![(spec, source)]).await.expect("service");

    // Publisher client on the same driver.
    let context = test_context(&dir);
    let aeron = Aeron::new(&context).expect("client");
    aeron.start().expect("start");
    let snapshot_publication = publication(&aeron, STREAM_DEPTH_SNAPSHOT);
    let bbo_publication = publication(&aeron, STREAM_BBO);
    let delta_publication = publication(&aeron, STREAM_DEPTH_DELTA);
    wait_connected(&snapshot_publication).await;
    wait_connected(&bbo_publication).await;
    wait_connected(&delta_publication).await;

    // Seed book state, then subscribe and verify snapshot-on-subscribe.
    publish(&snapshot_publication, &snapshot()).await;
    wait_ready(&running.addr, 200).await;
    // The readiness gate holds the BBO until the snapshot establishes the
    // generation, so publish it after readiness before subscribing.
    publish(&bbo_publication, &bbo()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", running.addr))
        .await
        .expect("connect");
    ws.send(Message::text(
        r#"{"method":"SUBSCRIBE","params":["eurusd@depth@100ms","eurusd@bookTicker"],"id":1}"#,
    ))
    .await
    .unwrap();
    let mut saw_depth = false;
    let mut saw_bbo = false;
    for _ in 0..4 {
        let frame = next_json(&mut ws).await;
        if frame["e"] == "depthSnapshot" {
            assert_eq!("1.085", frame["bids"][0][0], "{frame}");
            saw_depth = true;
        }
        if frame["b"] == "1.085" && frame["a"].is_string() && frame["e"].is_null() {
            saw_bbo = true;
        }
        if saw_depth && saw_bbo {
            break;
        }
    }
    assert!(saw_depth, "no Aeron depth snapshot reached the socket");
    assert!(saw_bbo, "no Aeron bookTicker reached the socket");

    // A delta published over Aeron is conflated and forwarded.
    publish(&delta_publication, &delta()).await;
    let update = loop {
        let frame = next_json(&mut ws).await;
        if frame["e"] == "depthUpdate" {
            break frame;
        }
    };
    assert!(
        update["b"]
            .as_array()
            .unwrap()
            .iter()
            .any(|level| level[0] == "1.084"),
        "unexpected Aeron depth update: {update}"
    );

    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fragmented_aeron_snapshot_is_reassembled_before_decode() {
    let _guard = AERON_TEST_LOCK.lock().await;
    let driver = EmbeddedDriver::launch().expect("embedded driver");
    let dir = driver.dir().to_string();
    let config = Config::for_test("127.0.0.1:0");
    let aeron_spec = AeronSpec {
        channel: "aeron:ipc".to_string(),
        stream_base: 2001,
        dir: Some(dir.clone()),
        embedded: false,
    };
    let source = aeron_source(&aeron_spec).await.expect("Aeron source");
    let spec = config.symbols[0].clone();
    let running = start(config, vec![(spec, source)]).await.expect("service");

    let context = test_context(&dir);
    let aeron = Aeron::new(&context).expect("client");
    aeron.start().expect("start");
    let snapshot_publication = publication(&aeron, STREAM_DEPTH_SNAPSHOT);
    wait_connected(&snapshot_publication).await;

    // 20 levels encode to ~1.5 KiB, exceeding Aeron's default MTU and
    // arriving as multiple fragments.
    let snapshot = large_snapshot(20);
    assert!(wire::encode(&snapshot).len() > 1_400);
    publish(&snapshot_publication, &snapshot).await;
    wait_ready(&running.addr, 200).await;

    let (mut ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/ws/eurusd@depth@100ms", running.addr))
            .await
            .expect("connect");
    let frame = next_json(&mut ws).await;
    assert_eq!("depthSnapshot", frame["e"]);
    assert_eq!(20, frame["bids"].as_array().expect("bids").len());
    assert_eq!(20, frame["asks"].as_array().expect("asks").len());
    let (_, metrics) = http_get(&running.addr, "/metrics").await;
    assert_eq!(0, metrics["decode_errors"]);
    assert_eq!(0, metrics["source_losses"]);

    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn malformed_aeron_frame_marks_stale_until_a_fresh_snapshot() {
    let _guard = AERON_TEST_LOCK.lock().await;
    let driver = EmbeddedDriver::launch().expect("embedded driver");
    let dir = driver.dir().to_string();
    let config = Config::for_test("127.0.0.1:0");
    let aeron_spec = AeronSpec {
        channel: "aeron:ipc".to_string(),
        stream_base: 2001,
        dir: Some(dir.clone()),
        embedded: false,
    };
    let source = aeron_source_with_requester(&aeron_spec, 0)
        .await
        .expect("Aeron source");
    let symbol = config.symbols[0].clone();
    let running = start_with_snapshot_requesters(
        config,
        vec![(symbol, source.frames)],
        std::collections::HashMap::from([("eurusd".to_string(), source.requester)]),
    )
    .await
    .expect("service");

    let context = test_context(&dir);
    let aeron = Aeron::new(&context).expect("client");
    aeron.start().expect("start");
    let snapshot_publication = publication(&aeron, STREAM_DEPTH_SNAPSHOT);
    let delta_publication = publication(&aeron, STREAM_DEPTH_DELTA);
    let status_publication = publication(&aeron, STREAM_STATUS);
    let _request_subscription = aeron
        .async_add_subscription(
            cformat!("aeron:ipc").as_c_str(),
            i32::from(2001 + request::STREAM_OFFSET),
            Handlers::NONE,
            Handlers::NONE,
        )
        .expect("create request subscription")
        .poll_blocking(Duration::from_secs(5))
        .expect("resolve request subscription");
    wait_connected(&snapshot_publication).await;
    wait_connected(&delta_publication).await;
    wait_connected(&status_publication).await;

    publish(&snapshot_publication, &snapshot()).await;
    wait_ready(&running.addr, 200).await;
    let (mut ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/ws/eurusd@depth@100ms", running.addr))
            .await
            .expect("connect");
    assert_eq!(
        "depthSnapshot",
        next_json(&mut ws).await["e"],
        "missing initial Aeron snapshot"
    );

    publish_bytes(&delta_publication, &[1, 2, 3]).await;
    let resync = loop {
        let frame = next_json(&mut ws).await;
        if frame["e"] == "resync" {
            break frame;
        }
    };
    assert_eq!("decode_error", resync["reason"]);
    wait_ready(&running.addr, 503).await;

    // Liveness from a valid heartbeat still cannot prove tape completeness.
    publish(&status_publication, &heartbeat(12)).await;
    let mut heartbeat_fresh = false;
    for _ in 0..100 {
        let (status, body) = http_get(&running.addr, "/ready").await;
        if body["symbols"]["eurusd"]["heartbeat_fresh"] == true {
            assert_eq!(503, status, "heartbeat hid Aeron decode loss: {body}");
            heartbeat_fresh = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(heartbeat_fresh, "Aeron heartbeat was not consumed");

    let mut fresh = snapshot();
    fresh.market_seq = 13;
    fresh.log_index = 14;
    fresh.ts_ms = 13_000;
    publish(&snapshot_publication, &fresh).await;
    wait_ready(&running.addr, 200).await;
    let fresh = loop {
        let frame = next_json(&mut ws).await;
        if frame["e"] == "depthSnapshot" {
            break frame;
        }
    };
    assert_eq!(13, fresh["lastUpdateId"]);
    let (_, metrics) = http_get(&running.addr, "/metrics").await;
    assert_eq!(1, metrics["decode_errors"]);
    assert_eq!(1, metrics["source_recoveries"]);
    running.shutdown().await;
}

async fn next_text(ws: &mut Ws) -> String {
    let frame = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .expect("websocket frame timed out")
        .expect("websocket closed")
        .expect("websocket error");
    match frame {
        Message::Text(text) => text.to_string(),
        other => panic!("expected text frame, got {other:?}"),
    }
}

async fn collect_text_frames(ws: &mut Ws, count: usize) -> Vec<String> {
    let mut frames = Vec::with_capacity(count);
    for _ in 0..count {
        frames.push(next_text(ws).await);
    }
    frames
}

async fn wait_ready_result(ws: &mut Ws, id: u64) {
    loop {
        let frame = next_json(ws).await;
        if frame["id"] == id {
            return;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_single_node_subscribers_receive_identical_frames_under_load() {
    let _guard = AERON_TEST_LOCK.lock().await;
    let driver = EmbeddedDriver::launch().expect("embedded driver");
    let dir = driver.dir().to_string();
    let aeron_spec = AeronSpec {
        channel: "aeron:ipc".to_string(),
        stream_base: 2001,
        dir: Some(dir.clone()),
        embedded: false,
    };
    let source_a = aeron_source(&aeron_spec).await.expect("Aeron source A");
    let source_b = aeron_source(&aeron_spec).await.expect("Aeron source B");
    let mut config_a = Config::for_test("127.0.0.1:0");
    let mut config_b = Config::for_test("127.0.0.1:0");
    // Plenty of headroom for a burst without dropping either subscriber's
    // WebSocket delivery.
    config_a.broadcast_capacity = 512;
    config_a.queue = 512;
    config_b.broadcast_capacity = 512;
    config_b.queue = 512;
    let spec_a = config_a.symbols[0].clone();
    let spec_b = config_b.symbols[0].clone();
    let running_a = start(config_a, vec![(spec_a, source_a)])
        .await
        .expect("service A");
    let running_b = start(config_b, vec![(spec_b, source_b)])
        .await
        .expect("service B");

    let context = test_context(&dir);
    let aeron = Aeron::new(&context).expect("client");
    aeron.start().expect("start");
    let snapshot_publication = publication(&aeron, STREAM_DEPTH_SNAPSHOT);
    let trade_publication = publication(&aeron, STREAM_TRADE);
    wait_connected(&snapshot_publication).await;
    wait_connected(&trade_publication).await;

    // Wait for both subscriber images to accept a snapshot before loading.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        publish(&snapshot_publication, &snapshot()).await;
        let a = http_get(&running_a.addr, "/ready").await.0;
        let b = http_get(&running_b.addr, "/ready").await.0;
        if a == 200 && b == 200 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "subscribers did not both become ready: A={a}, B={b}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let (mut ws_a, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/ws/eurusd@trade", running_a.addr))
            .await
            .expect("connect A");
    let (mut ws_b, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/ws/eurusd@trade", running_b.addr))
            .await
            .expect("connect B");
    ws_a.send(Message::text(r#"{"method":"LIST_SUBSCRIPTIONS","id":1}"#))
        .await
        .unwrap();
    ws_b.send(Message::text(r#"{"method":"LIST_SUBSCRIPTIONS","id":1}"#))
        .await
        .unwrap();
    wait_ready_result(&mut ws_a, 1).await;
    wait_ready_result(&mut ws_b, 1).await;

    const LOAD_FRAMES: u64 = 256;
    for seq in 1..=LOAD_FRAMES {
        publish(&trade_publication, &trade(seq)).await;
    }

    let (frames_a, frames_b) = tokio::join!(
        collect_text_frames(&mut ws_a, LOAD_FRAMES as usize),
        collect_text_frames(&mut ws_b, LOAD_FRAMES as usize),
    );
    assert_eq!(LOAD_FRAMES as usize, frames_a.len());
    assert_eq!(
        frames_a, frames_b,
        "single-node subscribers received different frames under load"
    );
    let parsed: Vec<Value> = frames_a
        .iter()
        .map(|raw| serde_json::from_str(raw).expect("valid JSON trade frame"))
        .collect();
    assert!(parsed.iter().all(|frame| frame["e"] == "trade"));
    assert!(
        parsed
            .windows(2)
            .all(|pair| { pair[0]["t"].as_u64().unwrap() < pair[1]["t"].as_u64().unwrap() }),
        "trade frame order differed"
    );

    for running in [&running_a, &running_b] {
        let (status, metrics) = http_get(&running.addr, "/metrics").await;
        assert_eq!(200, status);
        assert!(metrics["messages"].as_u64().unwrap() >= LOAD_FRAMES);
        assert_eq!(0, metrics["decode_errors"]);
        assert_eq!(0, metrics["source_losses"]);
        assert_eq!(0, metrics["gaps"]);
        assert_eq!(0, metrics["broadcast_lag"]);
    }

    running_a.shutdown().await;
    running_b.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_the_aeron_source_joins_the_worker_before_driver_teardown() {
    let _guard = AERON_TEST_LOCK.lock().await;
    let driver = EmbeddedDriver::launch().expect("embedded driver");
    let dir = driver.dir().to_string();
    let spec = AeronSpec {
        channel: "aeron:ipc".to_string(),
        stream_base: 2001,
        dir: Some(dir),
        embedded: false,
    };
    let source = aeron_source_with_requester(&spec, 7)
        .await
        .expect("Aeron source");
    let requester = source.requester;
    let frames = source.frames;
    drop(frames);
    // The stream drop joins the blocking worker, so its request queue is
    // already closed and no client survives into the driver teardown below.
    assert!(!requester.request(50));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshot_requests_publish_on_stream_2010() {
    let _guard = AERON_TEST_LOCK.lock().await;
    let driver = EmbeddedDriver::launch().expect("embedded driver");
    let dir = driver.dir().to_string();
    let spec = AeronSpec {
        channel: "aeron:ipc".to_string(),
        stream_base: 2001,
        dir: Some(dir.clone()),
        embedded: false,
    };
    let source = aeron_source_with_requester(&spec, 7)
        .await
        .expect("Aeron source");
    // Keep the frame receiver alive so the blocking source loop stays up.
    let _frames = source.frames;

    let context = test_context(&dir);
    let aeron = Aeron::new(&context).expect("client");
    aeron.start().expect("start");
    let request_stream = 2001 + request::STREAM_OFFSET;
    let subscription = aeron
        .async_add_subscription(
            cformat!("aeron:ipc").as_c_str(),
            i32::from(request_stream),
            Handlers::NONE,
            Handlers::NONE,
        )
        .expect("create subscription")
        .poll_blocking(Duration::from_secs(5))
        .expect("resolve subscription");

    let mut received = None;
    for _ in 0..100 {
        source.requester.request(50);
        subscription
            .poll_fn(
                |buffer, _header| {
                    if let Ok(request) = SnapshotRequest::decode(buffer) {
                        received = Some(request);
                    }
                },
                10,
            )
            .expect("poll request");
        if received.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let request = received.expect("snapshot request on stream 2010");
    assert_eq!(7, request.symbol_id);
    assert_eq!(50, request.depth_levels);
}
