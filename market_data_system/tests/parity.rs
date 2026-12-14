//! Multi-instance parity (#23 / FP-X1).
//!
//! Two service processes receive the same deterministic frames and serve the
//! same public trade/BBO/depth/kline payloads. The test also pins the stable
//! per-symbol metrics an operator can compare across replicas.

use std::time::Duration;

use futures_util::SinkExt;
use futures_util::StreamExt;
use matchengine_marketdata::BoxedSource;
use matchengine_marketdata::Config;
use matchengine_marketdata::RunningService;
use matchengine_marketdata::SymbolSpec;
use matchengine_marketdata::channel_source;
use matchengine_marketdata::start;
use matchengine_raft::market_data::BboRecord;
use matchengine_raft::market_data::DepthSnapshotRecord;
use matchengine_raft::market_data::LevelUpdate;
use matchengine_raft::market_data::MarketMessage;
use matchengine_raft::market_data::MessageBody;
use matchengine_raft::market_data::STREAM_BAR;
use matchengine_raft::market_data::STREAM_BBO;
use matchengine_raft::market_data::STREAM_DEPTH_DELTA;
use matchengine_raft::market_data::STREAM_DEPTH_SNAPSHOT;
use matchengine_raft::market_data::STREAM_TRADE;
use matchengine_raft::market_data::TradeRecord;
use matchengine_raft::market_data::flags;
use matchengine_raft::order_book::DepthLevel;
use matchengine_raft::order_book::FeeAsset;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::MatchErrors;
use matchengine_raft::order_book::OrderSide;
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

fn fixed(value: &str) -> Fixed {
    value.parse().unwrap()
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

fn snapshot() -> MarketMessage {
    message(
        STREAM_DEPTH_SNAPSHOT,
        flags::SNAPSHOT | flags::RESET,
        0,
        1_000,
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

fn bbo(seq: u64) -> MarketMessage {
    message(
        STREAM_BBO,
        0,
        seq,
        1_100,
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

fn trade(seq: u64) -> MarketMessage {
    message(
        STREAM_TRADE,
        0,
        seq,
        1_300,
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
            taker_sequence: seq,
            maker_sequence: 0,
        }]),
    )
}

fn delta(seq: u64, price: &str, volume: &str) -> MarketMessage {
    message(
        STREAM_DEPTH_DELTA,
        0,
        seq,
        1_200,
        MessageBody::DepthDelta(vec![LevelUpdate {
            side: OrderSide::Buy,
            level: DepthLevel {
                price: fixed(price),
                volume: fixed(volume),
                orders: 1,
            },
        }]),
    )
}

fn bar(seq: u64, window_start_ms: u64, close: &str, closed: bool) -> MarketMessage {
    let price = fixed(close);
    message(
        STREAM_BAR,
        if closed { flags::BAR_CLOSE } else { 0 },
        seq,
        window_start_ms + 1_000,
        MessageBody::Bar(matchengine_raft::market_data::BarRecord {
            interval_ms: 1_000,
            window_start_ms,
            last_ts_ms: window_start_ms + 900,
            open: price,
            high: price,
            low: price,
            close: price,
            volume: fixed("2"),
            trade_count: 1,
            bar_seq: seq,
        }),
    )
}

async fn start_instance(source: BoxedSource) -> RunningService {
    let config = Config::for_test("127.0.0.1:0");
    let spec: SymbolSpec = config.symbols[0].clone();
    start(config, vec![(spec, source)]).await.expect("start")
}

async fn http_get(addr: &str, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.expect("connect for GET");
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await
        .unwrap();
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response).await;
    let text = String::from_utf8_lossy(&response).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_string())
        .unwrap_or_default();
    (status, body)
}

async fn wait_ready(addr: &str) {
    for _ in 0..100 {
        if http_get(addr, "/ready").await.0 == 200 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("service did not become ready");
}

async fn wait_last_ts(addr: &str, ts_ms: u64) {
    for _ in 0..200 {
        let (_, body) = http_get(addr, "/metrics").await;
        let metrics: Value = serde_json::from_str(&body).expect("metrics JSON");
        if metrics["symbols"]["eurusd"]["last_ts_ms"]
            .as_u64()
            .is_some_and(|value| value >= ts_ms)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("service did not reach ts {ts_ms}");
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

async fn collect_until(ws: &mut Ws, mut done: impl FnMut(&[Value]) -> bool) -> Vec<Value> {
    let mut frames = Vec::new();
    loop {
        if done(&frames) {
            return frames;
        }
        frames.push(next_json(ws).await);
    }
}

fn has_result(frames: &[Value]) -> bool {
    frames.iter().any(|frame| frame["id"] == 7)
}

fn has_book_ticker(frames: &[Value]) -> bool {
    frames
        .iter()
        .any(|frame| frame["e"].is_null() && frame["b"].is_string() && frame["a"].is_string())
}

fn has_live(frames: &[Value], event: &str) -> bool {
    frames.iter().any(|frame| frame["e"] == event)
}

fn has_kline_window(frames: &[Value], window: u64) -> bool {
    frames
        .iter()
        .any(|frame| frame["e"] == "kline" && frame["k"]["t"].as_u64() == Some(window))
}

fn frames_of(frames: &[Value], predicate: impl Fn(&Value) -> bool) -> Vec<String> {
    let mut rows: Vec<String> = frames
        .iter()
        .filter(|frame| predicate(frame))
        .map(|frame| serde_json::to_string(frame).unwrap())
        .collect();
    rows.sort();
    rows
}

fn parity_metrics(metrics: &Value) -> Value {
    let symbol = &metrics["symbols"]["eurusd"];
    serde_json::json!({
        "ready": symbol["ready"],
        "snapshot_seen": symbol["snapshot_seen"],
        "source_generation": symbol["source_generation"],
        "source_ready": symbol["source_ready"],
        "depth_stale": symbol["depth_stale"],
        "last_ts_ms": symbol["last_ts_ms"],
        "event_watermark_ms": symbol["event_watermark_ms"],
        "streams": symbol["streams"],
        "subscribers": symbol["subscribers"],
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_instances_serve_identical_frames_and_replica_metrics() {
    let (tx_a, source_a) = channel_source(64);
    let (tx_b, source_b) = channel_source(64);
    for message in [snapshot(), bbo(1), bar(2, 1_000, "1.085", true)] {
        tx_a.send(Ok(message.clone())).await.unwrap();
        tx_b.send(Ok(message)).await.unwrap();
    }
    let service_a = start_instance(source_a).await;
    let service_b = start_instance(source_b).await;
    wait_ready(&service_a.addr).await;
    wait_ready(&service_b.addr).await;
    wait_last_ts(&service_a.addr, 2_000).await;
    wait_last_ts(&service_b.addr, 2_000).await;

    let (mut ws_a, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", service_a.addr))
        .await
        .expect("connect A");
    let (mut ws_b, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", service_b.addr))
        .await
        .expect("connect B");
    let subscribe = r#"{"method":"SUBSCRIBE","params":["eurusd@trade","eurusd@bookTicker","eurusd@depth@100ms","eurusd@kline_1s"],"id":7}"#;
    ws_a.send(Message::text(subscribe)).await.unwrap();
    ws_b.send(Message::text(subscribe)).await.unwrap();

    let mut frames_a = collect_until(&mut ws_a, |frames| {
        has_result(frames) && has_book_ticker(frames) && has_live(frames, "depthSnapshot")
    })
    .await;
    let mut frames_b = collect_until(&mut ws_b, |frames| {
        has_result(frames) && has_book_ticker(frames) && has_live(frames, "depthSnapshot")
    })
    .await;

    for message in [
        trade(3),
        bbo(4),
        delta(5, "1.084", "3"),
        bar(6, 2_000, "1.09", false),
    ] {
        tx_a.send(Ok(message.clone())).await.unwrap();
        tx_b.send(Ok(message)).await.unwrap();
    }

    frames_a.extend(
        collect_until(&mut ws_a, |frames| {
            has_live(frames, "trade")
                && has_live(frames, "depthUpdate")
                && has_kline_window(frames, 2_000)
                && frames.iter().any(|frame| {
                    frame["e"].is_null()
                        && frame["b"].is_string()
                        && frame["u"].as_u64().is_some_and(|u| u >= 5)
                })
        })
        .await,
    );
    frames_b.extend(
        collect_until(&mut ws_b, |frames| {
            has_live(frames, "trade")
                && has_live(frames, "depthUpdate")
                && has_kline_window(frames, 2_000)
                && frames.iter().any(|frame| {
                    frame["e"].is_null()
                        && frame["b"].is_string()
                        && frame["u"].as_u64().is_some_and(|u| u >= 5)
                })
        })
        .await,
    );

    // Every public payload class must be byte-identical across replicas.
    for (name, predicate) in [
        (
            "subscription result",
            (|frame: &Value| frame["id"] == 7) as fn(&Value) -> bool,
        ),
        (
            "depth snapshot",
            (|frame: &Value| frame["e"] == "depthSnapshot") as fn(&Value) -> bool,
        ),
        (
            "trade",
            (|frame: &Value| frame["e"] == "trade") as fn(&Value) -> bool,
        ),
        (
            "depth update",
            (|frame: &Value| frame["e"] == "depthUpdate") as fn(&Value) -> bool,
        ),
        (
            "kline",
            (|frame: &Value| frame["e"] == "kline") as fn(&Value) -> bool,
        ),
        (
            "book ticker",
            (|frame: &Value| frame["e"].is_null() && frame["b"].is_string()) as fn(&Value) -> bool,
        ),
    ] {
        let left = frames_of(&frames_a, predicate);
        let right = frames_of(&frames_b, predicate);
        assert!(!left.is_empty(), "replica A did not emit {name}");
        assert_eq!(left, right, "{name} payloads differ across replicas");
    }

    let (status_a, body_a) = http_get(&service_a.addr, "/metrics").await;
    let (status_b, body_b) = http_get(&service_b.addr, "/metrics").await;
    assert_eq!(200, status_a);
    assert_eq!(200, status_b);
    let metrics_a: Value = serde_json::from_str(&body_a).expect("metrics A");
    let metrics_b: Value = serde_json::from_str(&body_b).expect("metrics B");
    assert_eq!(
        parity_metrics(&metrics_a),
        parity_metrics(&metrics_b),
        "stable per-symbol replica metrics differ"
    );

    service_a.shutdown().await;
    service_b.shutdown().await;
}
