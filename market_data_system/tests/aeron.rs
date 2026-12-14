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
use matchengine_raft::market_data::StatusRecord;
use matchengine_raft::market_data::flags;
use matchengine_raft::market_data::request;
use matchengine_raft::market_data::request::SnapshotRequest;
use matchengine_raft::market_data::wire;
use matchengine_raft::order_book::DepthLevel;
use matchengine_raft::order_book::Fixed;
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
    let context = AeronContext::new().expect("context");
    context.set_dir(&cformat!("{dir}")).expect("set dir");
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
    drop(driver);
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

    let context = AeronContext::new().expect("context");
    context.set_dir(&cformat!("{dir}")).expect("set dir");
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
    drop(driver);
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

    let context = AeronContext::new().expect("context");
    context.set_dir(&cformat!("{dir}")).expect("set dir");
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
