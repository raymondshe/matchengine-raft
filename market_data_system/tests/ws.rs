//! End-to-end WebSocket tests driven by a channel source.

use std::time::Duration;

use futures_util::SinkExt;
use futures_util::StreamExt;
use matchengine_marketdata::BoxedSource;
use matchengine_marketdata::Config;
use matchengine_marketdata::RunningService;
use matchengine_marketdata::SnapshotRequester;
use matchengine_marketdata::SymbolSpec;
use matchengine_marketdata::channel_source;
use matchengine_marketdata::jsonl_source;
use matchengine_marketdata::source::SourceError;
use matchengine_marketdata::source::SourceErrorKind;
use matchengine_marketdata::start;
use matchengine_marketdata::start_with_snapshot_requesters;
use matchengine_raft::market_data::BboRecord;
use matchengine_raft::market_data::DepthSnapshotRecord;
use matchengine_raft::market_data::GapRecord;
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
use matchengine_raft::order_book::DepthLevel;
use matchengine_raft::order_book::FeeAsset;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::MatchErrors;
use matchengine_raft::order_book::OrderSide;
use serde_json::Value;
use serde_json::json;
use tokio::fs::OpenOptions;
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
    sub_seq: u16,
    ts_ms: u64,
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
        ts_ms,
        symbol_id: 0,
        body,
    }
}

fn heartbeat(seq: u64) -> MarketMessage {
    message(
        STREAM_STATUS,
        0,
        seq,
        HEARTBEAT_SUB_SEQ,
        1_500,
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

fn snapshot(boundary: u64) -> MarketMessage {
    snapshot_for(0, boundary)
}

fn snapshot_for(symbol_id: u32, boundary: u64) -> MarketMessage {
    let mut message = message(
        STREAM_DEPTH_SNAPSHOT,
        flags::SNAPSHOT | flags::RESET,
        boundary,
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
    );
    message.symbol_id = symbol_id;
    message
}

fn large_snapshot(boundary: u64, levels: usize) -> MarketMessage {
    let bids = (0..levels)
        .map(|index| DepthLevel {
            price: Fixed::from_units(1_085_000_000_000_000_000 - index as i128 * 1_000_000_000_000),
            volume: Fixed::from_units(10),
            orders: 1,
        })
        .collect();
    let asks = (0..levels)
        .map(|index| DepthLevel {
            price: Fixed::from_units(1_086_000_000_000_000_000 + index as i128 * 1_000_000_000_000),
            volume: Fixed::from_units(5),
            orders: 2,
        })
        .collect();
    message(
        STREAM_DEPTH_SNAPSHOT,
        flags::SNAPSHOT | flags::RESET,
        boundary,
        0,
        1_000,
        MessageBody::DepthSnapshot(DepthSnapshotRecord { bids, asks }),
    )
}

fn bbo(seq: u64) -> MarketMessage {
    message(
        STREAM_BBO,
        0,
        seq,
        0,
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

fn gap(seq: u64, dropped: u32) -> MarketMessage {
    message(
        STREAM_STATUS,
        0,
        seq,
        0,
        1_500,
        MessageBody::Gap(GapRecord {
            last_good_log_index: seq,
            last_good_ordinal: 0,
            dropped,
        }),
    )
}

fn delta(seq: u64, price: &str, volume: &str) -> MarketMessage {
    message(
        STREAM_DEPTH_DELTA,
        0,
        seq,
        0,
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

fn empty_delta(seq: u64) -> MarketMessage {
    message(
        STREAM_DEPTH_DELTA,
        0,
        seq,
        0,
        1_200,
        MessageBody::DepthDelta(Vec::new()),
    )
}

fn bar(seq: u64, window_start_ms: u64, close: &str, closed: bool) -> MarketMessage {
    let price = fixed(close);
    message(
        matchengine_raft::market_data::STREAM_BAR,
        if closed { flags::BAR_CLOSE } else { 0 },
        seq,
        0,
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

fn trade(seq: u64) -> MarketMessage {
    message(
        STREAM_TRADE,
        0,
        seq,
        0,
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
            taker_sequence: 1,
            maker_sequence: 0,
        }]),
    )
}

async fn append_jsonl_record(path: &std::path::Path, message: &MarketMessage) {
    let mut value = serde_json::to_value(message).expect("serialize market message");
    value
        .as_object_mut()
        .expect("market message object")
        .insert("node_id".to_string(), json!(0));
    let mut bytes = serde_json::to_vec(&value).expect("serialize JSONL record");
    bytes.push(b'\n');
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .await
        .expect("open JSONL fixture");
    file.write_all(&bytes).await.expect("append JSONL record");
    file.flush().await.expect("flush JSONL record");
}

async fn start_single(config: Config, source: BoxedSource) -> RunningService {
    let spec = config.symbols[0].clone();
    start(config, vec![(spec, source)]).await.unwrap()
}

/// Wait until the session has registered its connect-time subscriptions. A
/// subscription that is set up after the first BBO has already updated shared
/// state emits a cached snapshot frame as well as the live frame; tests that
/// assert on exact frame counts must not race that setup.
async fn wait_for_streams(addr: &str, expected: u64) {
    for _ in 0..100 {
        let (_, body) = http_get(addr, "/metrics").await;
        let metrics: Value = serde_json::from_str(&body).unwrap();
        if metrics["streams"].as_u64().unwrap_or(0) >= expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("session did not register {expected} stream(s)");
}

async fn next_json(ws: &mut Ws) -> Value {
    let frame = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("websocket frame timed out")
        .expect("websocket closed")
        .expect("websocket error");
    match frame {
        Message::Text(text) => serde_json::from_str(text.as_str()).expect("valid JSON"),
        other => panic!("expected text frame, got {other:?}"),
    }
}

async fn next_text(ws: &mut Ws) -> String {
    let frame = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("websocket frame timed out")
        .expect("websocket closed")
        .expect("websocket error");
    match frame {
        Message::Text(text) => text.to_string(),
        other => panic!("expected text frame, got {other:?}"),
    }
}

async fn get_body(addr: &str, path: &str) -> String {
    let mut stream = TcpStream::connect(addr).await.expect("connect for GET");
    let request = format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response).await;
    String::from_utf8_lossy(&response).into_owned()
}

/// `/metrics` carries the per-symbol `last_ts_ms`, which advances for every
/// applied frame, so a test can wait until the service has consumed a message
/// instead of sleeping.
async fn wait_last_ts(addr: &str, symbol: &str, ts_ms: u64) {
    for _ in 0..200 {
        let body = get_body(addr, "/metrics").await;
        if let Some(start) = body.find("\r\n\r\n") {
            let parsed: Value = serde_json::from_str(&body[start + 4..]).expect("metrics JSON");
            if parsed["symbols"][symbol]["last_ts_ms"]
                .as_u64()
                .is_some_and(|value| value >= ts_ms)
            {
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("symbol {symbol} did not reach ts {ts_ms}");
}

async fn wait_ready(addr: &str) {
    for _ in 0..100 {
        if let Ok(mut stream) = TcpStream::connect(addr).await {
            let _ = stream
                .write_all(b"GET /ready HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n")
                .await;
            let mut response = Vec::new();
            let _ = stream.read_to_end(&mut response).await;
            if String::from_utf8_lossy(&response).starts_with("HTTP/1.1 200") {
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("service did not become ready");
}

async fn wait_metric(addr: &str, key: &str, minimum: u64) -> Value {
    for _ in 0..200 {
        let (_, body) = http_get(addr, "/metrics").await;
        let metrics: Value = serde_json::from_str(&body).expect("metrics JSON");
        if metrics[key].as_u64().unwrap_or(0) >= minimum {
            return metrics;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("metric {key} did not reach {minimum}");
}

async fn wait_unhealthy(addr: &str) -> (u16, Value) {
    for _ in 0..200 {
        let (status, body) = http_get(addr, "/health").await;
        let value: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        if status == 503 {
            return (status, value);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("service did not become unhealthy");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serves_snapshots_streams_and_conflated_depth() {
    let config = Config::for_test("127.0.0.1:0");
    let (tx, source) = channel_source(64);
    tx.send(Ok(snapshot(0))).await.unwrap();
    tx.send(Ok(bbo(1))).await.unwrap();
    let running = start_single(config, source).await;
    wait_ready(&running.addr).await;

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", running.addr))
        .await
        .expect("connect");
    ws.send(Message::text(
        r#"{"method":"SUBSCRIBE","params":["eurusd@bookTicker","eurusd@depth@100ms","eurusd@trade"],"id":7}"#,
    ))
    .await
    .unwrap();

    let mut frames = Vec::new();
    for _ in 0..3 {
        frames.push(next_json(&mut ws).await);
    }
    assert!(
        frames
            .iter()
            .any(|frame| frame["result"].is_null() && frame["id"] == 7),
        "missing subscription result: {frames:?}"
    );
    assert!(
        frames.iter().any(|frame| frame["b"] == "1.085"
            && frame["a"].is_string()
            && frame["u"].is_number()
            && frame["e"].is_null()),
        "missing bookTicker snapshot: {frames:?}"
    );
    assert!(
        frames
            .iter()
            .any(|frame| frame["e"] == "depthSnapshot" && frame["bids"][0][0] == "1.085"),
        "missing depth snapshot: {frames:?}"
    );
    let (_, ready_body) = http_get(&running.addr, "/ready").await;
    let ready: Value = serde_json::from_str(&ready_body).expect("ready JSON");
    let symbol = &ready["symbols"]["eurusd"];
    assert_eq!(false, symbol["synthetic"]);
    assert!(symbol.get("symbol_id").is_some());
    assert!(
        symbol["subscribers"].as_u64().unwrap_or(0) >= 1,
        "ready must expose active subscribers: {symbol}"
    );
    assert!(
        symbol["streams"].as_u64().unwrap_or(0) >= 1,
        "ready must expose active streams: {symbol}"
    );

    // A depth delta is conflated into one depthUpdate within ~100 ms.
    tx.send(Ok(delta(2, "1.084", "3"))).await.unwrap();
    let update = loop {
        let frame = next_json(&mut ws).await;
        if frame["e"] == "depthUpdate" {
            break frame;
        }
    };
    assert_eq!("eurusd", update["s"]);
    assert!(update["u"].as_u64().unwrap() >= update["U"].as_u64().unwrap());
    assert!(
        update["b"]
            .as_array()
            .unwrap()
            .iter()
            .any(|level| level[0] == "1.084" && level[1] == "3"),
        "unexpected depth levels: {update}"
    );

    // Trades use the public Binance spot trade shape: no fees or execution
    // details, just the fill and the buyer-maker flag.
    tx.send(Ok(trade(3))).await.unwrap();
    let fill = loop {
        let frame = next_json(&mut ws).await;
        if frame["e"] == "trade" {
            break frame;
        }
    };
    assert_eq!("1.085", fill["p"]);
    assert_eq!("4", fill["q"]);
    assert_eq!(false, fill["m"]);
    assert!(fill["t"].as_u64().unwrap() > 0, "missing trade id: {fill}");
    assert!(fill["tf"].is_null(), "fee must not be public: {fill}");
    assert!(
        fill["S"].is_null(),
        "internal symbol id must not be public: {fill}"
    );

    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_trade_subscribe_replays_the_last_fifty_trades_oldest_first() {
    let config = Config::for_test("127.0.0.1:0");
    let (tx, source) = channel_source(128);
    tx.send(Ok(snapshot(0))).await.unwrap();
    let running = start_single(config, source).await;

    for seq in 1..=60 {
        tx.send(Ok(trade(seq))).await.unwrap();
    }
    // The heartbeat is processed after every queued trade, so its timestamp
    // proves the cache is complete without racing the feed task.
    tx.send(Ok(heartbeat(61))).await.unwrap();
    wait_last_ts(&running.addr, "eurusd", 1_500).await;

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", running.addr))
        .await
        .expect("connect");
    ws.send(Message::text(
        r#"{"method":"SUBSCRIBE","params":["eurusd@trade"],"id":1}"#,
    ))
    .await
    .unwrap();

    // Replayed trades precede the control result and are chronological, the
    // same ordering as Binance's `trades.recent`.
    let mut ids = Vec::new();
    loop {
        let frame = next_json(&mut ws).await;
        if frame["id"] == 1 {
            break;
        }
        if frame["e"] == "trade" {
            assert_eq!("1.085", frame["p"]);
            assert_eq!("4", frame["q"]);
            assert_eq!(true, frame["snapshot"]);
            ids.push(frame["t"].as_u64().expect("trade id"));
        }
    }
    assert_eq!(50, ids.len(), "{ids:?}");
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]), "{ids:?}");
    // trade(seq) has log_index seq + 1, so the oldest cached id is 12e9.
    assert_eq!(12_000_000_000, ids[0]);
    assert_eq!(61_000_000_000, *ids.last().unwrap());

    // A live print still follows the replay.
    tx.send(Ok(trade(61))).await.unwrap();
    let live = next_json(&mut ws).await;
    assert_eq!("trade", live["e"]);
    assert_eq!(62_000_000_000, live["t"].as_u64().unwrap());
    assert!(live["snapshot"].is_null(), "{live}");

    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fast_trade_subscribe_stays_live_only() {
    let config = Config::for_test("127.0.0.1:0");
    let (tx, source) = channel_source(128);
    tx.send(Ok(snapshot(0))).await.unwrap();
    let running = start_single(config, source).await;

    for seq in 1..=60 {
        tx.send(Ok(trade(seq))).await.unwrap();
    }
    // The heartbeat is processed after every queued trade, so its timestamp
    // proves the cache is complete without racing the feed task.
    tx.send(Ok(heartbeat(61))).await.unwrap();
    wait_last_ts(&running.addr, "eurusd", 1_500).await;

    let (mut ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/ws/eurusd@trade", running.addr))
            .await
            .expect("connect");
    ws.send(Message::text(r#"{"method":"LIST_SUBSCRIPTIONS","id":2}"#))
        .await
        .unwrap();
    assert_eq!(2, wait_result(&mut ws, 2).await["id"]);

    tx.send(Ok(trade(61))).await.unwrap();
    let live = next_json(&mut ws).await;
    assert_eq!("trade", live["e"]);
    assert_eq!(62_000_000_000, live["t"].as_u64().unwrap());
    assert!(live["snapshot"].is_null(), "{live}");

    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_depth_messages_advance_contiguity_without_a_frame() {
    let config = Config::for_test("127.0.0.1:0");
    let (tx, source) = channel_source(16);
    let running = start_single(config, source).await;
    tx.send(Ok(snapshot(0))).await.unwrap();
    wait_ready(&running.addr).await;

    let (mut ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/ws/eurusd@depth@100ms", running.addr))
            .await
            .expect("connect");
    assert_eq!("depthSnapshot", next_json(&mut ws).await["e"]);

    tx.send(Ok(delta(2, "1.084", "3"))).await.unwrap();
    let first = loop {
        let frame = next_json(&mut ws).await;
        if frame["e"] == "depthUpdate" {
            break frame;
        }
    };
    assert_eq!(3, first["u"]);

    // The engine emits one depth message per entry; a no-op must advance the
    // sequence range without publishing an empty WS frame.
    tx.send(Ok(empty_delta(3))).await.unwrap();
    let silent = tokio::time::timeout(Duration::from_millis(250), ws.next()).await;
    assert!(
        silent.is_err(),
        "an empty depth delta must not produce a depthUpdate"
    );

    tx.send(Ok(delta(4, "1.083", "2"))).await.unwrap();
    let next = loop {
        let frame = next_json(&mut ws).await;
        if frame["e"] == "depthUpdate" {
            break frame;
        }
    };
    assert_eq!(4, next["U"], "the no-op sequence must stay contiguous");
    assert_eq!(5, next["u"]);

    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_subscribes_keep_the_depth_boundary_during_feed_updates() {
    let config = Config::for_test("127.0.0.1:0");
    let (tx, source) = channel_source(256);
    tx.send(Ok(snapshot(0))).await.unwrap();
    let running = start_single(config, source).await;
    wait_ready(&running.addr).await;

    let feeder = tokio::spawn(async move {
        let mut seq = 0u64;
        loop {
            seq = seq.wrapping_add(1);
            let price = if seq.is_multiple_of(2) {
                "1.084"
            } else {
                "1.085"
            };
            let volume = (seq % 5 + 1).to_string();
            if tx.send(Ok(delta(seq, price, &volume))).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });

    let mut clients = Vec::new();
    for _ in 0..8 {
        let addr = running.addr.clone();
        clients.push(tokio::spawn(async move {
            let (mut ws, _) =
                tokio_tungstenite::connect_async(format!("ws://{addr}/ws/eurusd@depth@100ms"))
                    .await
                    .expect("connect");
            let snapshot = loop {
                let frame = next_json(&mut ws).await;
                if frame["e"] == "depthSnapshot" {
                    break frame;
                }
            };
            let boundary = snapshot["lastUpdateId"].as_u64().expect("lastUpdateId");
            // The snapshot is captured after the receiver is registered, so the
            // first diff that advances the book may be a duplicate of the
            // snapshot (dropped by U/u) but it must never start after it.
            let update = loop {
                let frame = next_json(&mut ws).await;
                if frame["e"] == "depthUpdate" && frame["u"].as_u64().unwrap_or(0) > boundary {
                    break frame;
                }
            };
            let first = update["U"].as_u64().expect("U");
            assert!(
                first <= boundary + 1,
                "diff starts after the snapshot boundary: snapshot={snapshot} update={update}"
            );
            assert!(update["u"].as_u64().unwrap() > boundary);
        }));
    }
    for client in clients {
        tokio::time::timeout(Duration::from_secs(10), client)
            .await
            .expect("client timed out")
            .expect("client failed");
    }
    feeder.abort();
    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn combined_streams_wrap_payloads() {
    let config = Config::for_test("127.0.0.1:0");
    let (tx, source) = channel_source(64);
    tx.send(Ok(snapshot(0))).await.unwrap();
    let running = start_single(config, source).await;

    let (mut ws, _) = tokio_tungstenite::connect_async(format!(
        "ws://{}/stream?streams=eurusd@bookTicker",
        running.addr
    ))
    .await
    .expect("connect");
    tx.send(Ok(bbo(2))).await.unwrap();
    let frame = loop {
        let frame = next_json(&mut ws).await;
        if frame["stream"].is_string() {
            break frame;
        }
    };
    assert_eq!("eurusd@bookTicker", frame["stream"]);
    assert_eq!("1.085", frame["data"]["b"]);
    assert_eq!("1.086", frame["data"]["a"]);

    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn market_aliases_accept_option_stream_names() {
    let config = Config::for_test("127.0.0.1:0");
    let (tx, source) = channel_source(64);
    tx.send(Ok(snapshot(0))).await.unwrap();
    let running = start_single(config, source).await;

    let (mut ws, _) = tokio_tungstenite::connect_async(format!(
        "ws://{}/market/stream?streams=EURUSD@optionBookTicker",
        running.addr
    ))
    .await
    .expect("connect");
    tx.send(Ok(bbo(2))).await.unwrap();
    let frame = loop {
        let frame = next_json(&mut ws).await;
        if frame["stream"].is_string() {
            break frame;
        }
    };
    assert_eq!("eurusd@optionBookTicker", frame["stream"]);
    assert_eq!("1.085", frame["data"]["b"]);

    let (mut public, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/public/stream", running.addr))
            .await
            .expect("connect");
    public
        .send(Message::text(
            r#"{"method":"SUBSCRIBE","params":["eurusd@optionTrade"],"id":3}"#,
        ))
        .await
        .unwrap();
    let result = loop {
        let frame = next_json(&mut public).await;
        if frame["id"] == 3 {
            break frame;
        }
    };
    assert!(result["result"].is_null());

    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_streams_are_rejected() {
    let config = Config::for_test("127.0.0.1:0");
    let (_tx, source) = channel_source(8);
    let running = start_single(config, source).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", running.addr))
        .await
        .expect("connect");
    ws.send(Message::text(
        r#"{"method":"SUBSCRIBE","params":["eurusd@nope"],"id":9}"#,
    ))
    .await
    .unwrap();
    let frame = next_json(&mut ws).await;
    assert_eq!(0, frame["code"]);
    assert_eq!("unknown stream", frame["msg"]);
    assert_eq!(9, frame["id"]);
    running.shutdown().await;
}

async fn http_get(addr: &str, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.expect("http connect");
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
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
    (status, body)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serves_the_test_page_and_info() {
    let config = Config::for_test("127.0.0.1:0");
    let (_tx, source) = channel_source(8);
    let running = start_single(config, source).await;

    let (status, page) = http_get(&running.addr, "/").await;
    assert_eq!(200, status);
    assert!(
        page.contains("WebSocket test page"),
        "unexpected page: {page}"
    );
    assert!(
        page.contains("/lightweight-charts.js") && page.contains("kline-chart"),
        "page is missing the kline chart: {page}"
    );

    let (status, js) = http_get(&running.addr, "/app.js").await;
    assert_eq!(200, status);
    assert!(js.contains("new WebSocket"));
    assert!(
        js.contains("CandlestickSeries"),
        "kline chart wiring missing"
    );

    let (status, chart) = http_get(&running.addr, "/lightweight-charts.js").await;
    assert_eq!(200, status);
    assert!(
        chart.contains("TradingView Lightweight Charts"),
        "unexpected chart bundle"
    );

    let (status, css) = http_get(&running.addr, "/app.css").await;
    assert_eq!(200, status);
    assert!(css.contains(".topbar"));

    let (status, info) = http_get(&running.addr, "/info").await;
    assert_eq!(200, status);
    let info: Value = serde_json::from_str(&info).expect("info json");
    assert_eq!("eurusd", info["symbols"][0]["symbol"]);
    assert_eq!(true, info["extensions"]);
    let streams = info["streams"].as_array().expect("stream list");
    for expected in ["trade", "bookTicker", "depth@100ms", "kline_1s", "sweep"] {
        assert!(
            streams.iter().any(|stream| stream == expected),
            "missing {expected} in {streams:?}"
        );
    }
    assert_eq!(0, info["symbols"][0]["symbol_id"]);
    assert_eq!("EUR", info["symbols"][0]["base_asset"]);
    assert_eq!("USD", info["symbols"][0]["quote_asset"]);
    // #63g canonical identity: `symbol` is the feed key, `apiSymbol` maps to
    // exchangeInfo, and `symbol_id` stays opaque.
    assert_eq!("eurusd", info["symbols"][0]["symbol"]);
    assert_eq!("eurusd", info["symbols"][0]["marketDataSymbol"]);
    assert_eq!("eurusd", info["symbols"][0]["targetId"]);
    assert_eq!("EURUSD", info["symbols"][0]["apiSymbol"]);
    assert!(info["symbols"][0]["priceTick"].is_null());
    assert!(info["symbols"][0]["priceDecimals"].is_null());
    assert!(
        info["streams"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s == "kline_1s")
    );

    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn public_info_hides_extension_streams() {
    let mut config = Config::for_test("127.0.0.1:0");
    config.extensions = false;
    config.lifecycle = false;
    let (_tx, source) = channel_source(8);
    let running = start_single(config, source).await;

    let (status, info) = http_get(&running.addr, "/info").await;
    assert_eq!(200, status);
    let info: Value = serde_json::from_str(&info).expect("info json");
    assert_eq!(false, info["extensions"]);
    let streams = info["streams"].as_array().expect("stream list");
    assert!(streams.iter().any(|stream| stream == "trade"));
    assert!(streams.iter().any(|stream| stream == "bookTicker"));
    for hidden in ["sweep", "status", "lifecycle"] {
        assert!(
            !streams.iter().any(|stream| stream == hidden),
            "public catalogue must not expose {hidden}: {streams:?}"
        );
    }

    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_connection_switches_between_two_symbols() {
    let mut config = Config::for_test("127.0.0.1:0");
    config.symbols.push(SymbolSpec {
        symbol: "btcusdt".to_string(),
        symbol_id: 1,
        base_asset: "BTC".to_string(),
        quote_asset: "USDT".to_string(),
    });
    let (eur_tx, eur_source) = channel_source(16);
    let (btc_tx, btc_source) = channel_source(16);
    eur_tx.send(Ok(snapshot(0))).await.unwrap();
    btc_tx.send(Ok(snapshot_for(1, 0))).await.unwrap();
    let running = start(
        config.clone(),
        vec![
            (config.symbols[0].clone(), eur_source),
            (config.symbols[1].clone(), btc_source),
        ],
    )
    .await
    .unwrap();

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", running.addr))
        .await
        .expect("connect");
    ws.send(Message::text(
        r#"{"method":"SUBSCRIBE","params":["eurusd@bookTicker"],"id":1}"#,
    ))
    .await
    .unwrap();
    // Only the control result is sent: there is no BBO snapshot yet.
    assert_eq!(1, wait_result(&mut ws, 1).await["id"]);

    eur_tx.send(Ok(bbo(2))).await.unwrap();
    let eur = wait_symbol_frame(&mut ws, "eurusd").await;
    assert_eq!("eurusd", eur["s"]);

    // Switch symbols on the same socket: unsubscribe the old topics, subscribe
    // the new ones. No reconnect.
    ws.send(Message::text(
        r#"{"method":"UNSUBSCRIBE","params":["eurusd@bookTicker"],"id":2}"#,
    ))
    .await
    .unwrap();
    assert_eq!(2, wait_result(&mut ws, 2).await["id"]);
    ws.send(Message::text(
        r#"{"method":"SUBSCRIBE","params":["btcusdt@bookTicker"],"id":3}"#,
    ))
    .await
    .unwrap();
    assert_eq!(3, wait_result(&mut ws, 3).await["id"]);

    let mut btc = bbo(3);
    btc.symbol_id = 1;
    btc_tx.send(Ok(btc)).await.unwrap();
    let frame = wait_symbol_frame(&mut ws, "btcusdt").await;
    assert_eq!("btcusdt", frame["s"]);

    // Binance-style LIST_SUBSCRIPTIONS reflects the switch on the same socket.
    ws.send(Message::text(r#"{"method":"LIST_SUBSCRIPTIONS","id":4}"#))
        .await
        .unwrap();
    let list = wait_result(&mut ws, 4).await;
    assert_eq!(json!(["btcusdt@bookTicker"]), list["result"]);

    // One connection served both symbols; only the new stream remains.
    let (_, metrics) = http_get(&running.addr, "/metrics").await;
    let metrics: Value = serde_json::from_str(&metrics).unwrap();
    assert_eq!(1, metrics["connections"]);
    assert_eq!(1, metrics["streams"]);

    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_connection_holds_two_symbols_at_once() {
    let mut config = Config::for_test("127.0.0.1:0");
    config.symbols.push(SymbolSpec {
        symbol: "btcusdt".to_string(),
        symbol_id: 1,
        base_asset: "BTC".to_string(),
        quote_asset: "USDT".to_string(),
    });
    let (eur_tx, eur_source) = channel_source(16);
    let (btc_tx, btc_source) = channel_source(16);
    eur_tx.send(Ok(snapshot(0))).await.unwrap();
    btc_tx.send(Ok(snapshot_for(1, 0))).await.unwrap();
    let running = start(
        config.clone(),
        vec![
            (config.symbols[0].clone(), eur_source),
            (config.symbols[1].clone(), btc_source),
        ],
    )
    .await
    .unwrap();

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", running.addr))
        .await
        .expect("connect");
    ws.send(Message::text(
        r#"{"method":"SUBSCRIBE","params":["eurusd@bookTicker","btcusdt@bookTicker"],"id":1}"#,
    ))
    .await
    .unwrap();
    assert_eq!(1, wait_result(&mut ws, 1).await["id"]);

    eur_tx.send(Ok(bbo(2))).await.unwrap();
    let mut btc = bbo(3);
    btc.symbol_id = 1;
    btc_tx.send(Ok(btc)).await.unwrap();

    let mut seen = std::collections::BTreeMap::new();
    while seen.len() < 2 {
        let frame = next_json(&mut ws).await;
        if let Some(symbol) = frame["s"].as_str() {
            seen.insert(symbol.to_string(), frame);
        }
    }
    assert_eq!("eurusd", seen["eurusd"]["s"]);
    assert_eq!(3, seen["eurusd"]["u"]);
    assert_eq!("btcusdt", seen["btcusdt"]["s"]);
    assert_eq!(4, seen["btcusdt"]["u"]);

    ws.send(Message::text(r#"{"method":"LIST_SUBSCRIPTIONS","id":2}"#))
        .await
        .unwrap();
    let list = wait_result(&mut ws, 2).await;
    assert_eq!(
        json!(["btcusdt@bookTicker", "eurusd@bookTicker"]),
        list["result"]
    );

    let (_, metrics) = http_get(&running.addr, "/metrics").await;
    let metrics: Value = serde_json::from_str(&metrics).unwrap();
    assert_eq!(1, metrics["connections"]);
    assert_eq!(2, metrics["streams"]);

    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fast_connection_is_single_symbol() {
    let mut config = Config::for_test("127.0.0.1:0");
    config.symbols.push(SymbolSpec {
        symbol: "btcusdt".to_string(),
        symbol_id: 1,
        base_asset: "BTC".to_string(),
        quote_asset: "USDT".to_string(),
    });
    let (eur_tx, eur_source) = channel_source(16);
    let (btc_tx, btc_source) = channel_source(16);
    let running = start(
        config.clone(),
        vec![
            (config.symbols[0].clone(), eur_source),
            (config.symbols[1].clone(), btc_source),
        ],
    )
    .await
    .unwrap();

    let (mut ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/ws/eurusd@bookTicker", running.addr))
            .await
            .expect("connect");
    // The fast profile is pinned to the symbol in the path.
    ws.send(Message::text(
        r#"{"method":"SUBSCRIBE","params":["btcusdt@bookTicker"],"id":1}"#,
    ))
    .await
    .unwrap();
    let error = next_json(&mut ws).await;
    assert_eq!(2, error["code"], "{error}");
    assert!(
        error["msg"]
            .as_str()
            .unwrap_or_default()
            .contains("single-symbol"),
        "{error}"
    );
    assert_eq!(1, error["id"]);

    // Same-symbol streams are still allowed on the fast connection.
    ws.send(Message::text(
        r#"{"method":"SUBSCRIBE","params":["eurusd@trade"],"id":2}"#,
    ))
    .await
    .unwrap();
    assert_eq!(2, wait_result(&mut ws, 2).await["id"]);

    let (_, metrics) = http_get(&running.addr, "/metrics").await;
    let metrics: Value = serde_json::from_str(&metrics).unwrap();
    assert_eq!(1, metrics["fast_connections"]);
    assert_eq!(0, metrics["terminal_connections"]);

    // A fast connection never reads the other symbol's feed.
    let mut btc = bbo(3);
    btc.symbol_id = 1;
    btc_tx.send(Ok(btc)).await.unwrap();
    let none = tokio::time::timeout(Duration::from_millis(200), ws.next()).await;
    assert!(none.is_err(), "fast connection received another symbol");
    drop(eur_tx);

    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_conflates_latest_value_streams_but_fast_does_not() {
    let mut config = Config::for_test("127.0.0.1:0");
    config.terminal_conflation_ms = 1_000;
    let (tx, source) = channel_source(16);
    tx.send(Ok(snapshot(0))).await.unwrap();
    let running = start_single(config, source).await;

    let (mut terminal, _) = tokio_tungstenite::connect_async(format!(
        "ws://{}/stream?streams=eurusd@bookTicker",
        running.addr
    ))
    .await
    .expect("connect");
    wait_for_streams(&running.addr, 1).await;
    // A subscription established after shared state has a BBO also emits a
    // cached snapshot frame; drop it so the timed assertions below see only
    // live frames.
    let _ = tokio::time::timeout(Duration::from_millis(50), terminal.next()).await;
    // Send both updates before reading so the conflation check cannot depend on
    // how long the test takes to process the first frame.
    tx.send(Ok(bbo(2))).await.unwrap();
    tx.send(Ok(bbo(3))).await.unwrap();
    let first = next_json(&mut terminal).await;
    // The feed's BBO update id is market_seq + 1, matching the other tests.
    assert_eq!(3, first["data"]["u"], "{first}");

    let early = tokio::time::timeout(Duration::from_millis(200), terminal.next()).await;
    assert!(
        early.is_err(),
        "terminal profile should hold the second bookTicker until its window"
    );
    // With no further feed traffic the held newest value must still arrive at
    // the conflation deadline. It is bbo(3), not the older bbo(2).
    let pending = next_json(&mut terminal).await;
    assert_eq!(4, pending["data"]["u"], "{pending}");

    let (_, metrics) = http_get(&running.addr, "/metrics").await;
    let metrics: Value = serde_json::from_str(&metrics).unwrap();
    assert!(metrics["terminal_conflated"].as_u64().unwrap() >= 1);

    // The fast profile is exact: two quick updates both arrive.
    let (mut fast, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/ws/eurusd@bookTicker", running.addr))
            .await
            .expect("connect");
    // Wait for the initial subscription before feeding the fast connection.
    fast.send(Message::text(r#"{"method":"LIST_SUBSCRIPTIONS","id":10}"#))
        .await
        .unwrap();
    assert_eq!(10, wait_result(&mut fast, 10).await["id"]);
    tx.send(Ok(bbo(5))).await.unwrap();
    assert_eq!(6, next_json(&mut fast).await["u"]);
    tx.send(Ok(bbo(6))).await.unwrap();
    assert_eq!(7, next_json(&mut fast).await["u"]);

    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_frame_budget_flushes_the_newest_pending_value() {
    let mut config = Config::for_test("127.0.0.1:0");
    // Isolate the per-second budget from conflation.
    config.terminal_conflation_ms = 0;
    config.terminal_max_frames_per_second = 1;
    let (tx, source) = channel_source(16);
    tx.send(Ok(snapshot(0))).await.unwrap();
    let running = start_single(config, source).await;

    let (mut terminal, _) = tokio_tungstenite::connect_async(format!(
        "ws://{}/stream?streams=eurusd@bookTicker",
        running.addr
    ))
    .await
    .expect("connect");
    wait_for_streams(&running.addr, 1).await;

    // The first frame consumes the only slot in this one-second window.
    tx.send(Ok(bbo(1))).await.unwrap();
    let first = next_json(&mut terminal).await;
    assert_eq!(2, first["data"]["u"], "{first}");

    // Neither later value fits the current window. The forwarder must hold the
    // newest one and flush it when the budget refills, rather than dropping it.
    tx.send(Ok(bbo(2))).await.unwrap();
    tx.send(Ok(bbo(3))).await.unwrap();
    let early = tokio::time::timeout(Duration::from_millis(200), terminal.next()).await;
    assert!(
        early.is_err(),
        "frame budget must hold the newest value briefly"
    );
    let pending = next_json(&mut terminal).await;
    assert_eq!(4, pending["data"]["u"], "{pending}");

    let (_, metrics) = http_get(&running.addr, "/metrics").await;
    let metrics: Value = serde_json::from_str(&metrics).unwrap();
    assert!(metrics["terminal_throttled"].as_u64().unwrap() >= 1);

    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_budget_flushes_pending_streams_without_starvation() {
    let mut config = Config::for_test("127.0.0.1:0");
    config.terminal_conflation_ms = 0;
    config.terminal_max_frames_per_second = 1;
    config.symbols.push(SymbolSpec {
        symbol: "btcusdt".to_string(),
        symbol_id: 1,
        base_asset: "BTC".to_string(),
        quote_asset: "USDT".to_string(),
    });
    let (eur_tx, eur_source) = channel_source(16);
    let (btc_tx, btc_source) = channel_source(16);
    eur_tx.send(Ok(snapshot(0))).await.unwrap();
    btc_tx.send(Ok(snapshot_for(1, 0))).await.unwrap();
    let running = start(
        config.clone(),
        vec![
            (config.symbols[0].clone(), eur_source),
            (config.symbols[1].clone(), btc_source),
        ],
    )
    .await
    .unwrap();

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", running.addr))
        .await
        .expect("connect");
    ws.send(Message::text(
        r#"{"method":"SUBSCRIBE","params":["eurusd@bookTicker","btcusdt@bookTicker"],"id":1}"#,
    ))
    .await
    .unwrap();
    assert_eq!(1, wait_result(&mut ws, 1).await["id"]);

    // One shared slot in this window; the other stream must be held and then
    // flushed at the next window rather than starved or dropped.
    eur_tx.send(Ok(bbo(1))).await.unwrap();
    let mut btc = bbo(2);
    btc.symbol_id = 1;
    btc_tx.send(Ok(btc)).await.unwrap();

    let first = next_json(&mut ws).await;
    let second = next_json(&mut ws).await;
    let seen = [
        first["u"].as_u64().expect("first u"),
        second["u"].as_u64().expect("second u"),
    ];
    assert!(
        seen.contains(&2) && seen.contains(&3),
        "both streams must arrive once: {first} {second}"
    );

    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_unsubscribe_releases_a_held_value_before_the_ack() {
    let mut config = Config::for_test("127.0.0.1:0");
    config.terminal_conflation_ms = 1_000;
    let (tx, source) = channel_source(16);
    tx.send(Ok(snapshot(0))).await.unwrap();
    let running = start_single(config, source).await;

    let (mut ws, _) = tokio_tungstenite::connect_async(format!(
        "ws://{}/stream?streams=eurusd@bookTicker",
        running.addr
    ))
    .await
    .expect("connect");
    wait_for_streams(&running.addr, 1).await;
    let _ = tokio::time::timeout(Duration::from_millis(50), ws.next()).await;

    // The first update is admitted; the second is held for the conflation
    // window and must reserve its bytes while it waits.
    tx.send(Ok(bbo(2))).await.unwrap();
    assert_eq!(3, next_json(&mut ws).await["data"]["u"]);
    tx.send(Ok(bbo(3))).await.unwrap();
    let mut held = Value::Null;
    for _ in 0..200 {
        let (_, body) = http_get(&running.addr, "/metrics").await;
        let metrics: Value = serde_json::from_str(&body).unwrap();
        if metrics["terminal_conflated"].as_u64().unwrap_or(0) >= 1
            && metrics["queue_bytes"].as_u64().unwrap_or(0) > 0
        {
            held = metrics;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        held["queue_bytes"].as_u64().unwrap_or(0) > 0,
        "a held latest value must be counted in queue_bytes: {held}"
    );

    ws.send(Message::text(
        r#"{"method":"UNSUBSCRIBE","params":["eurusd@bookTicker"],"id":2}"#,
    ))
    .await
    .unwrap();
    assert_eq!(2, wait_result(&mut ws, 2).await["id"]);

    // Removal is acknowledged only after the forwarder dropped the held value.
    // Its conflation deadline passes inside this window, so a late frame would
    // mean the unsubscribe raced the pending flush.
    let late = tokio::time::timeout(Duration::from_millis(1_300), ws.next()).await;
    assert!(
        late.is_err(),
        "held frame arrived after the unsubscribe acknowledgement"
    );

    let (_, body) = http_get(&running.addr, "/metrics").await;
    let metrics: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(0, metrics["queue_bytes"], "{metrics}");
    assert_eq!(0, metrics["streams"], "{metrics}");

    running.shutdown().await;
}

async fn wait_result(ws: &mut Ws, id: u64) -> Value {
    loop {
        let frame = next_json(ws).await;
        if frame["id"] == id {
            return frame;
        }
    }
}

async fn wait_symbol_frame(ws: &mut Ws, symbol: &str) -> Value {
    loop {
        let frame = next_json(ws).await;
        if frame["s"] == symbol && frame["e"].is_null() {
            return frame;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn readiness_requires_a_fresh_frame_or_heartbeat() {
    let mut config = Config::for_test("127.0.0.1:0");
    config.heartbeat_timeout = Duration::from_millis(150);
    let (tx, source) = channel_source(8);
    let running = start_single(config, source).await;

    let (status, _) = http_get(&running.addr, "/ready").await;
    assert_eq!(503, status, "no snapshot yet");

    tx.send(Ok(snapshot(0))).await.unwrap();
    wait_ready(&running.addr).await;

    // Silence beyond the timeout drains the instance.
    tokio::time::sleep(Duration::from_millis(250)).await;
    let (status, body) = http_get(&running.addr, "/ready").await;
    assert_eq!(503, status, "stale heartbeat: {body}");
    assert_eq!(
        false,
        serde_json::from_str::<Value>(&body).unwrap()["symbols"]["eurusd"]["heartbeat_fresh"]
    );

    // The next frame (including an idle STATUS heartbeat) restores readiness.
    tx.send(Ok(bbo(1))).await.unwrap();
    wait_ready(&running.addr).await;
    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn source_loss_requires_a_fresh_snapshot_before_ready() {
    let config = Config::for_test("127.0.0.1:0");
    let spec = config.symbols[0].clone();
    let (tx, source) = channel_source(64);
    let (requester, mut requests) = SnapshotRequester::tokio_channel(spec.symbol_id);
    let running = start_with_snapshot_requesters(
        config,
        vec![(spec, source)],
        std::collections::HashMap::from([("eurusd".to_string(), requester)]),
    )
    .await
    .unwrap();
    tx.send(Ok(snapshot(0))).await.unwrap();
    wait_ready(&running.addr).await;
    // Ignore startup/immediate startup-retry requests; only a later request
    // proves that the loss path requested recovery.
    while requests.try_recv().is_ok() {}
    let (_, metrics) = http_get(&running.addr, "/metrics").await;
    let metrics: Value = serde_json::from_str(&metrics).unwrap();
    let baseline_snapshot_requests = metrics["snapshot_requests"].as_u64().unwrap();
    let (mut ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/ws/eurusd@depth@100ms", running.addr))
            .await
            .expect("connect");
    assert_eq!(
        "depthSnapshot",
        next_json(&mut ws).await["e"],
        "missing initial depth snapshot"
    );

    tx.send(Ok(delta(11, "1.084", "3"))).await.unwrap();
    let update = loop {
        let frame = next_json(&mut ws).await;
        if frame["e"] == "depthUpdate" {
            break frame;
        }
    };
    assert_eq!(12, update["u"]);

    tx.send(Err(SourceError::reconnect("nats", "disconnected")
        .with_symbol_id(0)
        .into_io_error()))
        .await
        .unwrap();
    tx.send(Err(SourceError::reconnected(
        "nats",
        "reconnected; snapshot required",
    )
    .with_symbol_id(0)
    .into_io_error()))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), requests.recv())
        .await
        .expect("source loss must request a fresh snapshot")
        .expect("snapshot requester open");
    let resync = loop {
        let frame = next_json(&mut ws).await;
        if frame["e"] == "resync" {
            break frame;
        }
    };
    assert_eq!("eurusd", resync["s"]);
    assert_eq!("source_reconnect", resync["reason"]);

    // A heartbeat is held with every other non-snapshot frame: it must not
    // publish, refresh readiness, or complete the lost tape.
    tx.send(Ok(heartbeat(12))).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (status, body) = http_get(&running.addr, "/ready").await;
    assert_eq!(503, status, "heartbeat hid source loss: {body}");
    assert_eq!(
        true,
        serde_json::from_str::<Value>(&body).unwrap()["symbols"]["eurusd"]["depth_stale"]
    );
    let (mut late, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/ws/eurusd@trade", running.addr))
            .await
            .expect("late connect");
    let late_resync = next_json(&mut late).await;
    assert_eq!("resync", late_resync["e"]);
    assert_eq!("awaiting_snapshot", late_resync["reason"]);

    // A post-reconnect delta is observed but not applied to the stale book. It
    // raises the recovery boundary to 14 (the snapshot carries the next seq).
    tx.send(Ok(delta(13, "1.083", "2"))).await.unwrap();

    // A delayed pre-loss snapshot is not a continuity proof for delta 11/13.
    tx.send(Ok(snapshot(10))).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (status, body) = http_get(&running.addr, "/ready").await;
    assert_eq!(503, status, "stale snapshot completed recovery: {body}");
    tx.send(Ok(snapshot(13))).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (status, body) = http_get(&running.addr, "/ready").await;
    assert_eq!(
        503, status,
        "snapshot boundary 13 does not include observed frame 13: {body}"
    );

    // A snapshot at/after the lost frontier re-establishes a complete book.
    tx.send(Ok(snapshot(14))).await.unwrap();
    wait_ready(&running.addr).await;
    let fresh = loop {
        let frame = next_json(&mut ws).await;
        if frame["e"] == "depthSnapshot" {
            break frame;
        }
    };
    assert_eq!(14, fresh["lastUpdateId"]);
    tx.send(Ok(delta(14, "1.082", "1"))).await.unwrap();
    let update = loop {
        let frame = next_json(&mut ws).await;
        if frame["e"] == "depthUpdate" {
            break frame;
        }
    };
    assert_eq!(
        15, update["u"],
        "first valid post-snapshot delta was deduped"
    );
    let (_, metrics) = http_get(&running.addr, "/metrics").await;
    let metrics: Value = serde_json::from_str(&metrics).unwrap();
    assert_eq!(1, metrics["source_losses"]);
    assert_eq!(1, metrics["source_reconnects"]);
    assert_eq!(1, metrics["source_reconnect_successes"]);
    assert_eq!(0, metrics["source_loss_coalesced"]);
    assert_eq!(0, metrics["decode_errors"]);
    assert_eq!(1, metrics["source_recoveries"]);
    assert_eq!(
        baseline_snapshot_requests + 1,
        metrics["snapshot_requests"],
        "reconnect signals must coalesce"
    );
    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn malformed_items_from_every_source_use_the_same_resync_path() {
    for (source, stream_id) in [("nats", 2001), ("jsonl", 2001), ("aeron", 2001)] {
        let config = Config::for_test("127.0.0.1:0");
        let spec = config.symbols[0].clone();
        let (tx, source_stream) = channel_source(64);
        let (requester, mut requests) = SnapshotRequester::tokio_channel(spec.symbol_id);
        let running = start_with_snapshot_requesters(
            config,
            vec![(spec, source_stream)],
            std::collections::HashMap::from([("eurusd".to_string(), requester)]),
        )
        .await
        .unwrap();
        tx.send(Ok(snapshot(0))).await.unwrap();
        wait_ready(&running.addr).await;
        while requests.try_recv().is_ok() {}
        let (mut ws, _) =
            tokio_tungstenite::connect_async(format!("ws://{}/ws/eurusd@trade", running.addr))
                .await
                .expect("connect");
        // Wait for the connect-time subscription before publishing; otherwise
        // the trade can be broadcast before the session registers its receiver.
        wait_for_streams(&running.addr, 1).await;
        tx.send(Ok(trade(11))).await.unwrap();
        assert_eq!("trade", next_json(&mut ws).await["e"]);

        let signal = SourceError::decode(source, "malformed item between valid frames")
            .with_symbol_id(0)
            .with_stream_id(stream_id);
        assert_eq!(SourceErrorKind::Decode, signal.kind());
        tx.send(Err(signal.into_io_error())).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), requests.recv())
            .await
            .expect("decode error must request a fresh snapshot")
            .expect("snapshot requester open");
        let resync = next_json(&mut ws).await;
        assert_eq!("resync", resync["e"], "{source}: {resync}");
        assert_eq!("decode_error", resync["reason"]);

        tx.send(Ok(heartbeat(12))).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let (status, body) = http_get(&running.addr, "/ready").await;
        assert_eq!(503, status, "{source}: heartbeat hid decode loss: {body}");

        tx.send(Ok(snapshot(13))).await.unwrap();
        wait_ready(&running.addr).await;
        let (_, metrics) = http_get(&running.addr, "/metrics").await;
        let metrics: Value = serde_json::from_str(&metrics).unwrap();
        assert_eq!(1, metrics["source_losses"], "{source}");
        assert_eq!(1, metrics["decode_errors"], "{source}");
        assert_eq!(1, metrics["source_recoveries"], "{source}");
        running.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn malformed_jsonl_line_between_valid_frames_requires_recovery() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "matchengine-marketdata-loss-{}-{unique}.jsonl",
        std::process::id()
    ));
    append_jsonl_record(&path, &snapshot(0)).await;
    let mut file = OpenOptions::new()
        .append(true)
        .open(&path)
        .await
        .expect("open malformed fixture");
    file.write_all(b"{not-json}\n")
        .await
        .expect("append malformed fixture");
    file.flush().await.expect("flush malformed fixture");
    drop(file);
    append_jsonl_record(&path, &heartbeat(12)).await;

    let config = Config::for_test("127.0.0.1:0");
    let spec = config.symbols[0].clone();
    let (requester, mut requests) = SnapshotRequester::tokio_channel(spec.symbol_id);
    let running = start_with_snapshot_requesters(
        config,
        vec![(spec, jsonl_source(path.clone()))],
        std::collections::HashMap::from([("eurusd".to_string(), requester)]),
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(2), requests.recv())
        .await
        .expect("startup snapshot request")
        .expect("snapshot requester open");
    tokio::time::timeout(Duration::from_secs(2), requests.recv())
        .await
        .expect("malformed JSONL must request a fresh snapshot")
        .expect("snapshot requester open");
    let (status, body) = http_get(&running.addr, "/ready").await;
    assert_eq!(503, status, "JSONL decode loss was hidden: {body}");

    append_jsonl_record(&path, &snapshot(13)).await;
    wait_ready(&running.addr).await;
    let (_, metrics) = http_get(&running.addr, "/metrics").await;
    let metrics: Value = serde_json::from_str(&metrics).unwrap();
    assert_eq!(1, metrics["source_losses"]);
    assert_eq!(1, metrics["decode_errors"]);
    assert_eq!(1, metrics["source_recoveries"]);
    running.shutdown().await;
    let _ = std::fs::remove_file(path);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ordered_stream_does_not_request_a_resync() {
    let config = Config::for_test("127.0.0.1:0");
    let spec = config.symbols[0].clone();
    let (tx, source) = channel_source(64);
    let (requester, mut requests) = SnapshotRequester::tokio_channel(spec.symbol_id);
    let running = start_with_snapshot_requesters(
        config,
        vec![(spec, source)],
        std::collections::HashMap::from([("eurusd".to_string(), requester)]),
    )
    .await
    .unwrap();
    tx.send(Ok(snapshot(0))).await.unwrap();
    wait_ready(&running.addr).await;
    while requests.try_recv().is_ok() {}
    let (_, metrics) = http_get(&running.addr, "/metrics").await;
    let metrics: Value = serde_json::from_str(&metrics).unwrap();
    let baseline_snapshot_requests = metrics["snapshot_requests"].as_u64().unwrap();

    tx.send(Ok(delta(11, "1.084", "3"))).await.unwrap();
    tx.send(Ok(trade(12))).await.unwrap();
    tx.send(Ok(heartbeat(12))).await.unwrap();
    wait_last_ts(&running.addr, "eurusd", 1_500).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(200), requests.recv())
            .await
            .is_err(),
        "ordered stream requested an unnecessary snapshot"
    );
    let (_, metrics) = http_get(&running.addr, "/metrics").await;
    let metrics: Value = serde_json::from_str(&metrics).unwrap();
    assert_eq!(0, metrics["source_losses"]);
    assert_eq!(0, metrics["decode_errors"]);
    assert_eq!(0, metrics["source_recoveries"]);
    assert_eq!(baseline_snapshot_requests, metrics["snapshot_requests"]);
    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kline_endpoints_reject_invalid_intervals_before_store_access() {
    let config = Config::for_test("127.0.0.1:0");
    let (tx, source) = channel_source(8);
    tx.send(Ok(snapshot(0))).await.unwrap();
    let running = start_single(config, source).await;
    wait_ready(&running.addr).await;

    for path in [
        "/klines?symbol=eurusd&interval=0ms&startTime=1",
        "/bars?symbol=eurusd&interval=0ms&startTime=1",
        "/klines?symbol=eurusd&interval=2500ms&startTime=1",
        "/bars?symbol=eurusd&interval=2500ms&startTime=1",
        "/klines?symbol=eurusd&interval=nope&startTime=1",
        "/bars?symbol=eurusd&interval=ms&startTime=1",
        "/klines?symbol=eurusd&interval=1w&startTime=1",
        "/bars?symbol=eurusd&interval=1M&startTime=1",
    ] {
        let (status, body) = http_get(&running.addr, path).await;
        assert_eq!(400, status, "{path}: {body}");
        let error: Value = serde_json::from_str(&body).expect("error JSON");
        assert_eq!(-1120, error["error"], "{path}: {body}");
    }

    // A supported interval reaches the ordinary disabled-store response,
    // proving the 400s above came from validation rather than a missing DB.
    for path in [
        "/klines?symbol=eurusd&interval=1m&startTime=1",
        "/bars?symbol=eurusd&interval=5m&startTime=1",
    ] {
        let (status, body) = http_get(&running.addr, path).await;
        assert_eq!(404, status, "{path}: {body}");
    }

    let (status, body) = http_get(&running.addr, "/health").await;
    assert_eq!(
        200, status,
        "service unhealthy after invalid interval: {body}"
    );
    let (status, _) = http_get(&running.addr, "/ready").await;
    assert_eq!(200, status, "feed unhealthy after invalid interval");
    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unconfigured_symbol_id_quarantines_the_feed() {
    let config = Config::for_test("127.0.0.1:0");
    let (tx, source) = channel_source(16);
    tx.send(Ok(snapshot(0))).await.unwrap();
    let running = start_single(config, source).await;
    wait_ready(&running.addr).await;

    let mut bad = trade(2);
    bad.symbol_id = 9;
    tx.send(Ok(bad)).await.unwrap();
    let metrics = wait_metric(&running.addr, "feed_identity_rejections", 1).await;
    assert_eq!(1, metrics["feed_identity_rejections"]);

    let (status, body) = http_get(&running.addr, "/ready").await;
    assert_eq!(503, status, "{body}");
    let ready: Value = serde_json::from_str(&body).unwrap();
    let error = ready["symbols"]["eurusd"]["semantic_error"]
        .as_str()
        .expect("semantic error");
    assert!(error.contains("symbol_id"), "{error}");

    // A data-contract violation does not kill the process task; it makes the
    // symbol not ready until an operator fixes the feed.
    let (health, _) = http_get(&running.addr, "/health").await;
    assert_eq!(200, health);
    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stream_body_mismatch_quarantines_the_feed() {
    let config = Config::for_test("127.0.0.1:0");
    let (tx, source) = channel_source(16);
    tx.send(Ok(snapshot(0))).await.unwrap();
    let running = start_single(config, source).await;
    wait_ready(&running.addr).await;

    let mut wrong = bbo(2);
    wrong.stream = STREAM_TRADE;
    tx.send(Ok(wrong)).await.unwrap();
    wait_metric(&running.addr, "feed_stream_mismatches", 1).await;

    let (status, body) = http_get(&running.addr, "/ready").await;
    assert_eq!(503, status, "{body}");
    let ready: Value = serde_json::from_str(&body).unwrap();
    let error = ready["symbols"]["eurusd"]["semantic_error"]
        .as_str()
        .expect("semantic error");
    assert!(error.contains("stream"), "{error}");
    let (health, _) = http_get(&running.addr, "/health").await;
    assert_eq!(200, health);
    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn frames_for_another_configured_symbol_are_ignored() {
    let mut config = Config::for_test("127.0.0.1:0");
    config.symbols.push(SymbolSpec {
        symbol: "btcusdt".to_string(),
        symbol_id: 1,
        base_asset: "BTC".to_string(),
        quote_asset: "USDT".to_string(),
    });
    let (eur_tx, eur_source) = channel_source(16);
    let (btc_tx, btc_source) = channel_source(16);
    eur_tx.send(Ok(snapshot(0))).await.unwrap();
    let mut btc_snapshot = snapshot(0);
    btc_snapshot.symbol_id = 1;
    btc_tx.send(Ok(btc_snapshot)).await.unwrap();
    let running = start(
        config.clone(),
        vec![
            (config.symbols[0].clone(), eur_source),
            (config.symbols[1].clone(), btc_source),
        ],
    )
    .await
    .expect("service");
    wait_ready(&running.addr).await;

    let mut foreign = trade(2);
    foreign.symbol_id = 1;
    eur_tx.send(Ok(foreign)).await.unwrap();
    let metrics = wait_metric(&running.addr, "feed_foreign_frames", 1).await;
    assert_eq!(0, metrics["feed_identity_rejections"]);
    let (status, body) = http_get(&running.addr, "/ready").await;
    assert_eq!(200, status, "{body}");
    let ready: Value = serde_json::from_str(&body).unwrap();
    assert!(ready["symbols"]["eurusd"]["semantic_error"].is_null());
    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_feed_task_exit_fails_health_and_readiness() {
    let config = Config::for_test("127.0.0.1:0");
    let (tx, source) = channel_source(16);
    tx.send(Ok(snapshot(0))).await.unwrap();
    let running = start_single(config, source).await;
    wait_ready(&running.addr).await;

    drop(tx);
    let (status, health) = wait_unhealthy(&running.addr).await;
    assert_eq!(503, status);
    assert_eq!("degraded", health["status"]);
    assert_eq!(false, health["tasks"]["feed:eurusd"]["running"]);
    assert!(
        health["tasks"]["feed:eurusd"]["error"]
            .as_str()
            .is_some_and(|error| !error.is_empty())
    );

    let (status, body) = http_get(&running.addr, "/ready").await;
    assert_eq!(503, status, "{body}");
    let ready: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(false, ready["ready"]);
    assert_eq!(false, ready["tasks_healthy"]);
    running.shutdown().await;
}

#[tokio::test]
async fn startup_rejects_duplicate_symbol_ids_and_mismatched_sources() {
    let mut config = Config::for_test("127.0.0.1:0");
    config.symbols.push(SymbolSpec {
        symbol: "btcusdt".to_string(),
        symbol_id: 0,
        base_asset: "BTC".to_string(),
        quote_asset: "USDT".to_string(),
    });
    let (_eur_tx, eur_source) = channel_source(8);
    let (_btc_tx, btc_source) = channel_source(8);
    let error = match start(
        config.clone(),
        vec![
            (config.symbols[0].clone(), eur_source),
            (config.symbols[1].clone(), btc_source),
        ],
    )
    .await
    {
        Ok(running) => {
            running.shutdown().await;
            panic!("duplicate symbol ids were accepted");
        }
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("duplicate configured symbol id"),
        "{error}"
    );

    let config = Config::for_test("127.0.0.1:0");
    let (_tx, source) = channel_source(8);
    let mut mismatch = config.symbols[0].clone();
    mismatch.symbol_id = 9;
    let error = match start(config, vec![(mismatch, source)]).await {
        Ok(running) => {
            running.shutdown().await;
            panic!("mismatched source spec was accepted");
        }
        Err(error) => error,
    };
    assert!(
        error
            .to_string()
            .contains("does not match the configured symbol"),
        "{error}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connection_limit_rejects_before_websocket_handshake() {
    let mut config = Config::for_test("127.0.0.1:0");
    config.max_connections = 1;
    config.max_subscriptions = 8;
    let (_tx, source) = channel_source(8);
    let running = start_single(config, source).await;

    let first = tokio_tungstenite::connect_async(format!("ws://{}/ws", running.addr))
        .await
        .expect("first connection");
    let second = tokio_tungstenite::connect_async(format!("ws://{}/ws", running.addr)).await;
    assert!(second.is_err(), "second connection should be rejected");

    let (_, body) = http_get(&running.addr, "/metrics").await;
    let metrics: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(1, metrics["connections"]);
    assert_eq!(1, metrics["connection_rejections"]);

    drop(first);
    for _ in 0..100 {
        let (_, body) = http_get(&running.addr, "/metrics").await;
        let metrics: Value = serde_json::from_str(&body).unwrap();
        if metrics["connections"] == 0 {
            running.shutdown().await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("connection slot was not released");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn per_connection_stream_limit_rejects_the_next_subscription() {
    let mut config = Config::for_test("127.0.0.1:0");
    config.max_streams = 2;
    config.max_subscriptions = 8;
    let (_tx, source) = channel_source(8);
    let running = start_single(config, source).await;

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", running.addr))
        .await
        .expect("connect");
    ws.send(Message::text(
        r#"{"method":"SUBSCRIBE","params":["eurusd@bookTicker","eurusd@trade"],"id":1}"#,
    ))
    .await
    .unwrap();
    assert!(wait_result(&mut ws, 1).await["result"].is_null());

    ws.send(Message::text(
        r#"{"method":"SUBSCRIBE","params":["eurusd@kline_1s"],"id":2}"#,
    ))
    .await
    .unwrap();
    let rejection = wait_result(&mut ws, 2).await;
    assert_eq!(2, rejection["code"], "{rejection}");

    let (_, body) = http_get(&running.addr, "/metrics").await;
    let metrics: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(2, metrics["streams"]);
    assert_eq!(2, metrics["subscriptions"]);
    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn large_depth_and_combined_frames_fit_the_byte_budget() {
    let mut config = Config::for_test("127.0.0.1:0");
    config.snapshot_levels = 200;
    let (tx, source) = channel_source(8);
    let running = start_single(config.clone(), source).await;
    tx.send(Ok(large_snapshot(1, 200)))
        .await
        .expect("seed snapshot");
    tokio::time::sleep(Duration::from_millis(50)).await;

    let (mut depth, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/ws/eurusd@depth@100ms", running.addr))
            .await
            .expect("depth connect");
    let depth_text = next_text(&mut depth).await;
    let (mut combined, _) = tokio_tungstenite::connect_async(format!(
        "ws://{}/stream?streams=eurusd@depth@100ms/eurusd@bookTicker",
        running.addr
    ))
    .await
    .expect("combined connect");
    let combined_text = next_text(&mut combined).await;

    let (_, body) = http_get(&running.addr, "/metrics").await;
    let metrics: Value = serde_json::from_str(&body).unwrap();
    let peak = metrics["queue_bytes_peak"].as_u64().unwrap_or(0);
    println!(
        "large-frame bytes depth={} combined={} queue_peak={} max_queue_bytes={}",
        depth_text.len(),
        combined_text.len(),
        peak,
        config.max_queue_bytes
    );
    assert!(!depth_text.is_empty() && !combined_text.is_empty());
    assert!(
        peak <= config.max_queue_bytes as u64,
        "queue peak {peak} exceeds {}",
        config.max_queue_bytes
    );
    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn global_subscription_budget_rejects_across_connections() {
    let mut config = Config::for_test("127.0.0.1:0");
    config.max_subscriptions = 1;
    let (_tx, source) = channel_source(8);
    let running = start_single(config, source).await;

    let (mut first, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", running.addr))
        .await
        .expect("first connect");
    first
        .send(Message::text(
            r#"{"method":"SUBSCRIBE","params":["eurusd@trade"],"id":1}"#,
        ))
        .await
        .unwrap();
    assert!(wait_result(&mut first, 1).await["result"].is_null());

    let (mut second, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", running.addr))
        .await
        .expect("second connect");
    second
        .send(Message::text(
            r#"{"method":"SUBSCRIBE","params":["eurusd@bookTicker"],"id":2}"#,
        ))
        .await
        .unwrap();
    let rejection = wait_result(&mut second, 2).await;
    assert_eq!(2, rejection["code"], "{rejection}");

    let (_, metrics) = http_get(&running.addr, "/metrics").await;
    let metrics: Value = serde_json::from_str(&metrics).unwrap();
    assert_eq!(1, metrics["subscriptions"]);
    assert_eq!(1, metrics["subscription_rejections"]);
    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_a_connection_prunes_registry_keys() {
    let config = Config::for_test("127.0.0.1:0");
    let (_tx, source) = channel_source(8);
    let running = start_single(config, source).await;
    {
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", running.addr))
            .await
            .expect("connect");
        ws.send(Message::text(
            r#"{"method":"SUBSCRIBE","params":["eurusd@bookTicker"],"id":1}"#,
        ))
        .await
        .unwrap();
        assert!(wait_result(&mut ws, 1).await["result"].is_null());
    }
    for _ in 0..200 {
        let (_, body) = http_get(&running.addr, "/metrics").await;
        let metrics: Value = serde_json::from_str(&body).unwrap();
        if metrics["subscriptions"] == 0 && metrics["streams"] == 0 {
            running.shutdown().await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (_, body) = http_get(&running.addr, "/metrics").await;
    panic!("closed connection leaked registry entries: {body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ping_is_answered_and_binary_frames_are_rejected() {
    let config = Config::for_test("127.0.0.1:0");
    let (_tx, source) = channel_source(8);
    let running = start_single(config, source).await;

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", running.addr))
        .await
        .expect("connect");
    ws.send(Message::Ping(vec![7].into())).await.unwrap();
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("pong timed out")
            .expect("socket closed")
            .expect("websocket error");
        match frame {
            Message::Pong(payload) => {
                assert_eq!(vec![7], payload);
                break;
            }
            Message::Text(_) | Message::Ping(_) => continue,
            other => panic!("unexpected frame before pong: {other:?}"),
        }
    }

    ws.send(Message::Binary(vec![1, 2, 3].into()))
        .await
        .unwrap();
    let frame = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("close timed out")
        .expect("socket closed")
        .expect("websocket error");
    match frame {
        Message::Close(Some(reason)) => assert_eq!(1003, u16::from(reason.code)),
        other => panic!("expected unsupported-data close, got {other:?}"),
    }
    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeated_idle_heartbeats_are_forwarded() {
    let config = Config::for_test("127.0.0.1:0");
    let (tx, source) = channel_source(8);
    tx.send(Ok(snapshot(0))).await.unwrap();
    let running = start_single(config, source).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", running.addr))
        .await
        .expect("connect");
    ws.send(Message::text(
        r#"{"method":"SUBSCRIBE","params":["eurusd@status"],"id":1}"#,
    ))
    .await
    .unwrap();
    loop {
        let frame = next_json(&mut ws).await;
        if frame["id"] == 1 {
            break;
        }
    }

    // The same `(market_seq, sub_seq)` heartbeat must reach @status each time;
    // the assembler dedupes deterministic tape entries, not liveness frames.
    for _ in 0..2 {
        tx.send(Ok(heartbeat(10))).await.unwrap();
        loop {
            let frame = next_json(&mut ws).await;
            if frame["e"] == "status" {
                assert!(frame["ready"].as_bool().is_some());
                break;
            }
        }
    }
    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fast_only_disables_terminal_endpoints() {
    let mut config = Config::for_test("127.0.0.1:0");
    config.fast_only = true;
    let (tx, source) = channel_source(8);
    tx.send(Ok(snapshot(0))).await.unwrap();
    tx.send(Ok(heartbeat(1))).await.unwrap();
    let running = start_single(config, source).await;
    wait_ready(&running.addr).await;

    let (status, body) = http_get(&running.addr, "/stream?streams=eurusd@bookTicker").await;
    assert_eq!(404, status, "{body}");
    assert!(body.contains("fast_only"), "{body}");
    let (status, body) = http_get(&running.addr, "/ws").await;
    assert_eq!(404, status, "{body}");

    let (status, body) = http_get(&running.addr, "/info").await;
    assert_eq!(200, status);
    let info: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(true, info["fast_only"]);
    assert_eq!(json!(["fast"]), info["profiles"]);

    // The fast single-symbol endpoint stays available.
    let (mut ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/ws/eurusd@bookTicker", running.addr))
            .await
            .expect("connect");
    ws.send(Message::text(r#"{"method":"LIST_SUBSCRIPTIONS","id":10}"#))
        .await
        .unwrap();
    assert_eq!(10, wait_result(&mut ws, 10).await["id"]);

    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kline_subscribe_replays_retained_bars() {
    let config = Config::for_test("127.0.0.1:0");
    let (tx, source) = channel_source(64);
    tx.send(Ok(snapshot(0))).await.unwrap();
    // Two adjacent 1s windows: the older one has rolled over into a closed
    // bar, the newer one is still open.
    tx.send(Ok(bar(1, 1_000, "1.085", true))).await.unwrap();
    tx.send(Ok(bar(2, 2_000, "1.088", false))).await.unwrap();
    let running = start_single(config, source).await;
    wait_ready(&running.addr).await;
    wait_last_ts(&running.addr, "eurusd", 3_000).await;

    // A chart that loads after the trades must still receive both candles.
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", running.addr))
        .await
        .expect("connect");
    ws.send(Message::text(
        r#"{"method":"SUBSCRIBE","params":["eurusd@kline_1s"],"id":9}"#,
    ))
    .await
    .unwrap();

    let mut bars = Vec::new();
    for _ in 0..4 {
        let frame = next_json(&mut ws).await;
        if frame["e"] == "kline" {
            bars.push(frame);
            if bars.len() == 2 {
                break;
            }
        }
    }
    assert_eq!(
        2,
        bars.len(),
        "late subscriber did not receive the bar history: {bars:?}"
    );
    assert_eq!(1_000, bars[0]["k"]["t"]);
    assert_eq!(
        true, bars[0]["k"]["x"],
        "the rolled-over bar should replay closed"
    );
    assert_eq!(2_000, bars[1]["k"]["t"]);
    assert_eq!(false, bars[1]["k"]["x"]);
    assert_eq!("1.088", bars[1]["k"]["c"]);
    assert_eq!(1, bars[0]["k"]["seq"]);
    assert_eq!(2, bars[1]["k"]["seq"]);
    assert_eq!(0, bars[0]["k"]["rev"]);
    // A replayed frame is stamped with the bar's own last trade time, not with
    // the newest frame the service has seen (which is 3_000 here).
    assert_eq!(
        1_900, bars[0]["E"],
        "replayed klines must use the bar's last trade timestamp"
    );
    assert_eq!(2_900, bars[1]["E"]);

    running.shutdown().await;
}

#[tokio::test]
async fn mark_price_source_publishes_the_public_stream() {
    use matchengine_marketdata::config::MarkSourceSpec;
    use std::collections::HashMap;

    // A tiny mark service: every request gets the same healthy observation.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("mark listener");
    let mark_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let body = json!({
                "instrument": 1,
                "epoch": 42,
                "mark": "60001",
                "index": "60000",
                "price1": "60001",
                "price2": "60003",
                "price3": "60001",
                "basisEma": "0",
                "fundingRate": "0.0001",
                "nextFundingMs": 1_796_572_800_000u64,
                "timestampMs": 1_796_558_273_388u64,
                "healthy": true,
                "reason": "",
                "sources": ["binance", "okx", "bybit"]
            })
            .to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
        }
    });

    let spec = SymbolSpec {
        symbol: "btcusdt-perp".to_string(),
        symbol_id: 0,
        base_asset: "BTC".to_string(),
        quote_asset: "USDT".to_string(),
    };
    let mut config = Config::new("127.0.0.1:0", vec![spec.clone()]);
    config.mark_sources = vec![MarkSourceSpec {
        symbol: spec.symbol.clone(),
        instrument: 1,
        url: format!("http://{mark_addr}"),
        nats_subject: None,
        poll_ms: 100,
    }];
    let (_tx, source) = channel_source(16);
    let running = start_with_snapshot_requesters(
        config,
        vec![(spec, source)],
        HashMap::<String, SnapshotRequester>::new(),
    )
    .await
    .expect("start");

    let url = format!("ws://{}/ws/btcusdt-perp@markPrice@1s", running.addr);
    let (mut ws, _) = tokio_tungstenite::connect_async(&url)
        .await
        .expect("mark websocket");
    let frame = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(message) = ws.next().await {
            let Ok(Message::Text(text)) = message else {
                continue;
            };
            let value: Value = serde_json::from_str(&text).expect("json");
            if value["e"] == "markPriceUpdate" {
                return value;
            }
        }
        panic!("websocket closed before a mark frame");
    })
    .await
    .expect("mark frame");

    assert_eq!(frame["s"], "btcusdt-perp");
    assert_eq!(frame["p"], "60001");
    assert_eq!(frame["i"], "60000");
    assert_eq!(frame["P"], "60000");
    assert_eq!(frame["r"], "0.0001");
    assert_eq!(frame["T"], 1_796_572_800_000u64);
    assert_eq!(frame["healthy"], true);
    assert_eq!(frame["sources"].as_array().unwrap().len(), 3);

    // The REST projection carries the same `p`/`i` observation.
    let premium: Value = reqwest::get(format!(
        "http://{}/fapi/v1/premiumIndex?symbol=btcusdt-perp",
        running.addr
    ))
    .await
    .expect("premiumIndex request")
    .json()
    .await
    .expect("premiumIndex json");
    assert_eq!(premium["symbol"], "btcusdt-perp");
    assert_eq!(premium["markPrice"], "60001");
    assert_eq!(premium["indexPrice"], "60000");
    assert_eq!(premium["estimatedSettlePrice"], "60000");
    assert_eq!(premium["lastFundingRate"], "0.0001");
    assert_eq!(premium["nextFundingTime"], 1_796_572_800_000u64);
    assert_eq!(premium["healthy"], true);

    // Price klines need the TDengine tier; without history the route still
    // exists and fails closed instead of masquerading as trade klines.
    let status = reqwest::get(format!(
        "http://{}/fapi/v1/markPriceKlines?symbol=btcusdt-perp&interval=1m",
        running.addr
    ))
    .await
    .expect("markPriceKlines request")
    .status();
    assert_eq!(status, reqwest::StatusCode::NOT_FOUND);

    // Binance's index endpoint identifies the underlying by pair; a known
    // pair resolves and fails closed on the missing history tier, while an
    // unknown pair is rejected before store access.
    let status = reqwest::get(format!(
        "http://{}/fapi/v1/indexPriceKlines?pair=BTCUSDT&interval=1m",
        running.addr
    ))
    .await
    .expect("indexPriceKlines pair request")
    .status();
    assert_eq!(status, reqwest::StatusCode::NOT_FOUND);
    let status = reqwest::get(format!(
        "http://{}/fapi/v1/indexPriceKlines?pair=NOPE&interval=1m",
        running.addr
    ))
    .await
    .expect("indexPriceKlines unknown pair request")
    .status();
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST);

    running.shutdown().await;
}

/// Live-NATS ingest test. The source has no HTTP URL, so a healthy frame can
/// only come from the subject; stopping the publisher must age the cached view
/// out as `healthy=false` instead of freezing it.
struct FakeNatsSubscriber {
    conn: u64,
    sid: String,
    subject: String,
    writer: std::sync::Arc<tokio::sync::Mutex<tokio::net::tcp::OwnedWriteHalf>>,
}

#[derive(Default)]
struct FakeNatsState {
    next_conn: std::sync::atomic::AtomicU64,
    subscribers: tokio::sync::Mutex<Vec<FakeNatsSubscriber>>,
}

struct FakeNatsBroker {
    url: String,
    task: tokio::task::JoinHandle<()>,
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

async fn fake_nats_connection(
    conn: u64,
    stream: tokio::net::TcpStream,
    state: std::sync::Arc<FakeNatsState>,
) {
    use tokio::io::AsyncBufReadExt;
    use tokio::io::AsyncReadExt;
    use tokio::io::AsyncWriteExt;
    let (reader, writer) = stream.into_split();
    let writer = std::sync::Arc::new(tokio::sync::Mutex::new(writer));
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
    let state = std::sync::Arc::new(FakeNatsState::default());
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let conn = state
                .next_conn
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let state = state.clone();
            tokio::spawn(fake_nats_connection(conn, stream, state));
        }
    });
    FakeNatsBroker {
        url: format!("nats://{addr}"),
        task,
    }
}

#[tokio::test]
async fn mark_price_source_ingests_nats_and_ages_out_without_http() {
    let (nats_url, _broker) = match std::env::var("NATS_URL") {
        Ok(url) => (url, None),
        Err(_) => {
            let broker = spawn_fake_nats_broker().await;
            (broker.url.clone(), Some(broker))
        }
    };
    use matchengine_marketdata::config::MarkSourceSpec;
    use std::collections::HashMap;

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let subject = format!(
        "md.test.mark.{}.{}",
        std::process::id(),
        nanos % 1_000_000_000
    );
    let spec = SymbolSpec {
        symbol: "btcusdt-perp".to_string(),
        symbol_id: 0,
        base_asset: "BTC".to_string(),
        quote_asset: "USDT".to_string(),
    };
    let mut config = Config::new("127.0.0.1:0", vec![spec.clone()]);
    config.mark_nats_url = Some(nats_url.clone());
    config.mark_sources = vec![MarkSourceSpec {
        symbol: spec.symbol.clone(),
        instrument: 1,
        url: String::new(),
        nats_subject: Some(subject.clone()),
        poll_ms: 250,
    }];
    let (_tx, source) = channel_source(16);
    let running = start_with_snapshot_requesters(
        config,
        vec![(spec, source)],
        HashMap::<String, SnapshotRequester>::new(),
    )
    .await
    .expect("start");

    let url = format!("ws://{}/ws/btcusdt-perp@markPrice@1s", running.addr);
    let (mut ws, _) = tokio_tungstenite::connect_async(&url)
        .await
        .expect("mark websocket");

    let publisher = async_nats::connect(&nats_url)
        .await
        .expect("NATS publisher connect");
    let payload = serde_json::to_vec(&json!({
        "instrument": 1,
        "epoch": 7,
        "mark": "61234.5",
        "index": "61230.25",
        "price1": "61234.5",
        "price2": "61236",
        "price3": "61234.5",
        "basisEma": "0",
        "fundingRate": "0.0001",
        "nextFundingMs": 1_796_572_800_000u64,
        "timestampMs": 1_796_558_273_388u64,
        "healthy": true,
        "reason": "",
        "sources": ["binance", "gate"]
    }))
    .unwrap();
    let publish_subject = subject.clone();
    let publish_task = tokio::spawn(async move {
        for _ in 0..40 {
            let _ = publisher
                .publish(publish_subject.clone(), payload.clone().into())
                .await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });

    let frame = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(message) = ws.next().await {
            let Ok(Message::Text(text)) = message else {
                continue;
            };
            let value: Value = serde_json::from_str(&text).expect("json");
            if value["e"] == "markPriceUpdate" && value["healthy"] == true {
                return value;
            }
        }
        panic!("websocket closed before a healthy mark frame");
    })
    .await
    .expect("healthy mark frame");
    assert_eq!(frame["s"], "btcusdt-perp");
    assert_eq!(frame["p"], "61234.5");
    assert_eq!(frame["i"], "61230.25");
    assert_eq!(frame["sources"].as_array().unwrap().len(), 2);

    publish_task.abort();
    let stale = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(message) = ws.next().await {
            let Ok(Message::Text(text)) = message else {
                continue;
            };
            let value: Value = serde_json::from_str(&text).expect("json");
            if value["e"] == "markPriceUpdate" && value["healthy"] == false {
                return value;
            }
        }
        panic!("websocket closed before a stale mark frame");
    })
    .await
    .expect("stale mark frame");
    assert_eq!(stale["p"], "61234.5");
    assert_eq!(stale["reason"], "mark source stale");

    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn options_mark_and_index_streams_follow_the_pricer() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pricer = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut buffer = [0u8; 1024];
            let _ = stream.read(&mut buffer).await;
            let body = r#"{"schema":1,"underlying":7,"underlyingPrice":"630.12","underlyingTsMs":1796991000000,"epoch":42,"tsMs":1796991000500,"healthy":true,"marks":[{"contract":11,"symbol":"qqq-261211-630-c","mark":"12","iv":"0.25","bidIv":"0.24","askIv":"0.26","delta":"0.5","gamma":"0.01","vega":"0.1","theta":"-0.05","rho":"0.02","stressImPerContract":"4000","stressMmPerContract":"3000"}]}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });

    let oi_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let oi_addr = oi_listener.local_addr().unwrap();
    let oi_requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let oi_count = oi_requests.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = oi_listener.accept().await else {
                return;
            };
            let mut buffer = [0u8; 1024];
            let _ = stream.read(&mut buffer).await;
            oi_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let body = r#"[{"symbol":"QQQ-261211-630-C","sumOpenInterest":"12","sumOpenInterestUsd":"7560","timestamp":"1000"}]"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });

    let mut config = Config::for_test("127.0.0.1:0");
    config.symbols = vec![SymbolSpec {
        symbol: "qqq-261211-630-c".to_string(),
        symbol_id: 11,
        base_asset: "QQQ".to_string(),
        quote_asset: "USD".to_string(),
    }];
    config.options_mark = Some(matchengine_marketdata::config::OptionMarkSpec {
        underlying: "qqq".to_string(),
        underlying_code: "QQQ".to_string(),
        underlying_id: 7,
        url: format!("http://{pricer}"),
        nats_subject: None,
        oi_url: format!("http://{oi_addr}/eapi/v1/openInterest?underlyingAsset=QQQ"),
        poll_ms: 100,
    });
    let (_tx, source) = channel_source(8);
    let running = start_single(config, source).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!(
        "ws://{}/market/stream?streams=qqq@optionMarkPrice/!index@arr",
        running.addr
    ))
    .await
    .expect("connect");

    let mut mark = None;
    let mut index = None;
    let mut mark_stream = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while (mark.is_none() || index.is_none()) && tokio::time::Instant::now() < deadline {
        let frame = next_json(&mut ws).await;
        let data = &frame["data"];
        if data["e"] == "optionMarkPrice" {
            mark = Some(data.clone());
            mark_stream = frame["stream"].as_str().unwrap_or_default().to_string();
        } else if let Some(items) = data.as_array()
            && items
                .first()
                .is_some_and(|item| item["e"] == "indexPriceUpdate")
        {
            index = items.first().cloned();
        }
    }
    let (_, info) = http_get(&running.addr, "/info").await;
    let info: Value = serde_json::from_str(&info).unwrap();
    assert!(
        info["streams"]
            .as_array()
            .unwrap()
            .iter()
            .any(|stream| stream == "optionMarkPrice"),
        "option marks must be advertised in /info: {info:?}"
    );
    assert!(
        info["streams"]
            .as_array()
            .unwrap()
            .iter()
            .any(|stream| stream == "optionMarkPrice@batch"),
        "batched option marks must be advertised in /info: {info:?}"
    );

    let mark = mark.expect("option mark frame");
    assert_eq!("qqq@optionMarkPrice", mark_stream);
    assert_eq!("qqq-261211-630-c", mark["s"]);
    assert_eq!("12", mark["mp"]);
    assert_eq!("630.12", mark["i"]);
    assert_eq!("0.25", mark["iv"]);
    assert_eq!("0.5", mark["delta"]);
    assert_eq!(true, mark["h"]);

    let index = index.expect("index frame");
    assert_eq!("QQQ", index["s"]);
    assert_eq!("630.12", index["p"]);

    // The rapid fast profile serves optionMarkPrice as well (the combined
    // /market/stream connection above is the conflated terminal profile).
    let (mut fast, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/ws/qqq@optionMarkPrice", running.addr))
            .await
            .expect("fast option mark connect");
    let mut saw_mark = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        let frame = next_json(&mut fast).await;
        if frame["e"] == "optionMarkPrice" {
            assert_eq!("12", frame["mp"]);
            assert_eq!("0.5", frame["delta"]);
            saw_mark = true;
            break;
        }
    }
    assert!(saw_mark, "fast optionMarkPrice stream did not emit a mark");

    // The additive batch stream emits one frame carrying every contract mark,
    // and a late subscriber receives the cached batch immediately.
    let (mut batch, _) = tokio_tungstenite::connect_async(format!(
        "ws://{}/ws/qqq@optionMarkPrice@batch",
        running.addr
    ))
    .await
    .expect("batch option mark connect");
    let mut saw_batch = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        let frame = next_json(&mut batch).await;
        if frame["e"] == "optionMarkPriceBatch" {
            assert_eq!("QQQ", frame["u"]);
            assert_eq!("630.12", frame["i"]);
            let marks = frame["marks"].as_array().expect("batch marks");
            assert_eq!(1, marks.len());
            assert_eq!("qqq-261211-630-c", marks[0]["s"]);
            assert_eq!("12", marks[0]["mp"]);
            saw_batch = true;
            break;
        }
    }
    assert!(saw_batch, "batch option mark stream did not emit a frame");

    // Open interest is optional but a late subscriber should get the cached
    // batch immediately instead of waiting for the 60 s poll cadence.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while oi_requests.load(std::sync::atomic::Ordering::Relaxed) == 0
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        oi_requests.load(std::sync::atomic::Ordering::Relaxed) > 0,
        "options open-interest poll never reached the BFF mock"
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (mut oi, _) = tokio_tungstenite::connect_async(format!(
        "ws://{}/ws/qqq@optionOpenInterest@261211",
        running.addr
    ))
    .await
    .expect("option open interest connect");
    let mut saw_oi = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        let frame = next_json(&mut oi).await;
        if frame["e"] == "optionOpenInterest" {
            assert_eq!("QQQ-261211-630-C", frame["s"]);
            assert_eq!("12", frame["sumOpenInterest"]);
            saw_oi = true;
            break;
        }
    }
    assert!(
        saw_oi,
        "late subscriber did not receive cached open interest"
    );

    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn option_ticker_tracks_the_rolling_trade_window() {
    let config = Config::for_test("127.0.0.1:0");
    let (tx, source) = channel_source(16);
    tx.send(Ok(snapshot(0))).await.unwrap();
    let running = start_single(config, source).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", running.addr))
        .await
        .expect("connect");
    ws.send(Message::text(
        r#"{"method":"SUBSCRIBE","params":["eurusd@ticker"],"id":4}"#,
    ))
    .await
    .unwrap();
    tx.send(Ok(trade(1))).await.unwrap();
    let frame = loop {
        let frame = next_json(&mut ws).await;
        // The subscribe snapshot can be the empty rolling window before the
        // trade is applied; wait for the ticker that contains the trade.
        if frame["e"] == "optionTicker" && frame["n"].as_u64().unwrap_or(0) > 0 {
            break frame;
        }
    };
    assert_eq!("eurusd", frame["s"]);
    assert_eq!("1.085", frame["o"]);
    assert_eq!("1.085", frame["h"]);
    assert_eq!("1.085", frame["l"]);
    assert_eq!("1.085", frame["c"]);
    assert_eq!("4", frame["v"]);
    assert_eq!("4.34", frame["q"]);
    assert_eq!(1, frame["n"]);
    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rest_depth_matches_ws_snapshot_and_updates() {
    let config = Config::for_test("127.0.0.1:0");
    let (tx, source) = channel_source(32);
    tx.send(Ok(snapshot(0))).await.unwrap();
    let running = start_single(config, source).await;
    wait_ready(&running.addr).await;

    let (mut ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/ws/eurusd@depth@100ms", running.addr))
            .await
            .expect("connect");
    let snapshot = loop {
        let frame = next_json(&mut ws).await;
        if frame["e"] == "depthSnapshot" {
            break frame;
        }
    };
    let (status, body) = http_get(&running.addr, "/api/v3/depth?symbol=eurusd&limit=10").await;
    assert_eq!(200, status, "{body}");
    let rest: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(snapshot["lastUpdateId"], rest["lastUpdateId"], "{rest}");
    assert_eq!(snapshot["bids"][0][0], rest["bids"][0][0], "{rest}");
    assert_eq!(snapshot["bids"][0][1], rest["bids"][0][1], "{rest}");
    assert_eq!(snapshot["asks"][0][0], rest["asks"][0][0], "{rest}");
    assert_eq!(snapshot["asks"][0][1], rest["asks"][0][1], "{rest}");

    tx.send(Ok(delta(2, "1.084", "3"))).await.unwrap();
    let update = loop {
        let frame = next_json(&mut ws).await;
        if frame["e"] == "depthUpdate" {
            break frame;
        }
    };
    let (status, body) = http_get(&running.addr, "/fapi/v1/depth?symbol=eurusd&limit=10").await;
    assert_eq!(200, status, "{body}");
    let rest: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(update["u"], rest["lastUpdateId"], "{update} {rest}");
    assert!(
        rest["bids"]
            .as_array()
            .unwrap()
            .iter()
            .any(|level| level[0] == "1.084" && level[1] == "3"),
        "{rest}"
    );
    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fast_profile_delivers_non_conflated_depth_and_trades() {
    let mut config = Config::for_test("127.0.0.1:0");
    config.terminal_conflation_ms = 1_000;
    let (tx, source) = channel_source(32);
    tx.send(Ok(snapshot(0))).await.unwrap();
    let running = start_single(config, source).await;
    wait_ready(&running.addr).await;

    let (mut trades, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/ws/eurusd@trade", running.addr))
            .await
            .expect("fast trade connect");
    trades
        .send(Message::text(r#"{"method":"LIST_SUBSCRIPTIONS","id":1}"#))
        .await
        .unwrap();
    assert_eq!(1, wait_result(&mut trades, 1).await["id"]);
    tx.send(Ok(trade(1))).await.unwrap();
    tx.send(Ok(trade(2))).await.unwrap();
    let first = next_json(&mut trades).await;
    let second = next_json(&mut trades).await;
    assert_eq!("trade", first["e"]);
    assert_eq!("trade", second["e"]);
    assert_eq!(2_000_000_000, first["t"].as_u64().unwrap());
    assert_eq!(3_000_000_000, second["t"].as_u64().unwrap());

    let (mut depth, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/ws/eurusd@depth@100ms", running.addr))
            .await
            .expect("fast depth connect");
    assert_eq!("depthSnapshot", next_json(&mut depth).await["e"]);
    // The feed batches depth into its 100ms publication window; wait for the
    // first flushed update, then send another and assert the fast client sees
    // it immediately rather than waiting on the terminal 1s conflation window.
    tx.send(Ok(delta(3, "1.084", "3"))).await.unwrap();
    let first = loop {
        let frame = next_json(&mut depth).await;
        if frame["e"] == "depthUpdate" {
            break frame;
        }
    };
    assert_eq!(4, first["u"].as_u64().unwrap());
    let started = tokio::time::Instant::now();
    tx.send(Ok(delta(4, "1.083", "2"))).await.unwrap();
    let second = loop {
        let frame = next_json(&mut depth).await;
        if frame["e"] == "depthUpdate" {
            break frame;
        }
    };
    assert_eq!(5, second["u"].as_u64().unwrap());
    assert!(
        started.elapsed() < Duration::from_millis(800),
        "fast depth update waited on terminal conflation"
    );

    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gap_notice_resyncs_and_recovers_with_fresh_depth() {
    let config = Config::for_test("127.0.0.1:0");
    let spec = config.symbols[0].clone();
    let (tx, source) = channel_source(64);
    let (requester, mut requests) = SnapshotRequester::tokio_channel(spec.symbol_id);
    let running = start_with_snapshot_requesters(
        config,
        vec![(spec, source)],
        std::collections::HashMap::from([("eurusd".to_string(), requester)]),
    )
    .await
    .unwrap();
    tx.send(Ok(snapshot(0))).await.unwrap();
    wait_ready(&running.addr).await;
    while requests.try_recv().is_ok() {}

    let (mut ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/ws/eurusd@depth@100ms", running.addr))
            .await
            .expect("connect");
    assert_eq!("depthSnapshot", next_json(&mut ws).await["e"]);
    tx.send(Ok(delta(1, "1.084", "3"))).await.unwrap();
    let update = loop {
        let frame = next_json(&mut ws).await;
        if frame["e"] == "depthUpdate" {
            break frame;
        }
    };
    assert_eq!(2, update["u"].as_u64().unwrap());

    // An injected sequence gap must invalidate the shadow book, broadcast a
    // resync and ask the source for a fresh snapshot.
    tx.send(Ok(gap(2, 2))).await.unwrap();
    let resync = loop {
        let frame = next_json(&mut ws).await;
        if frame["e"] == "resync" {
            break frame;
        }
    };
    assert_eq!("eurusd", resync["s"]);
    assert_eq!("gap", resync["reason"]);
    assert_eq!(2, resync["dropped"].as_u64().unwrap());
    tokio::time::timeout(Duration::from_secs(2), requests.recv())
        .await
        .expect("gap must request a fresh snapshot")
        .expect("snapshot requester open");
    let (status, body) = http_get(&running.addr, "/api/v3/depth?symbol=eurusd").await;
    assert_eq!(503, status, "stale REST depth must fail closed: {body}");
    let (status, body) = http_get(&running.addr, "/fapi/v1/depth?symbol=eurusd").await;
    assert_eq!(
        503, status,
        "stale REST futures depth must fail closed: {body}"
    );

    tx.send(Ok(snapshot(2))).await.unwrap();
    wait_ready(&running.addr).await;
    let mut saw_reset = false;
    let fresh = loop {
        let frame = next_json(&mut ws).await;
        match frame["e"].as_str().unwrap_or_default() {
            "resync" if frame["reason"] == "reset" => saw_reset = true,
            "depthSnapshot" => break frame,
            _ => {}
        }
    };
    assert!(saw_reset, "recovery must announce the reset boundary");
    assert_eq!(2, fresh["lastUpdateId"].as_u64().unwrap());
    let (status, body) = http_get(&running.addr, "/api/v3/depth?symbol=eurusd").await;
    assert_eq!(200, status, "{body}");
    let rest: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(2, rest["lastUpdateId"].as_u64().unwrap());
    assert_eq!("1.085", rest["bids"][0][0]);
    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn all_market_ticker_arrays_and_configured_kline_intervals() {
    let mut config = Config::for_test("127.0.0.1:0");
    config.all_market_interval_ms = 50;
    config.bar_intervals_ms = vec![1_000, 60_000, 300_000, 900_000, 3_600_000];
    let (tx, source) = channel_source(32);
    tx.send(Ok(snapshot(0))).await.unwrap();
    let running = start_single(config, source).await;
    wait_ready(&running.addr).await;
    tx.send(Ok(bbo(1))).await.unwrap();
    tx.send(Ok(trade(2))).await.unwrap();
    tx.send(Ok(heartbeat(3))).await.unwrap();
    wait_last_ts(&running.addr, "eurusd", 1_500).await;

    let (_, info) = http_get(&running.addr, "/info").await;
    let info: Value = serde_json::from_str(&info).unwrap();
    let streams = info["streams"].as_array().unwrap();
    for expected in [
        "kline_5m",
        "kline_15m",
        "kline_1h",
        "!miniTicker@arr",
        "!ticker@arr",
    ] {
        assert!(
            streams.iter().any(|stream| stream == expected),
            "missing {expected} in {streams:?}"
        );
    }
    assert!(
        info["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .all(|symbol| symbol["symbol"] != "!miniticker" && symbol["symbol"] != "!ticker"),
        "synthetic all-market owners must not appear as instruments: {info}"
    );

    // Configured wider intervals are accepted on the WS parser and listed.
    let (mut kline_ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/ws/eurusd@kline_5m", running.addr))
            .await
            .expect("connect 5m kline");
    kline_ws
        .send(Message::text(r#"{"method":"LIST_SUBSCRIPTIONS","id":4}"#))
        .await
        .unwrap();
    let listed = wait_result(&mut kline_ws, 4).await;
    assert_eq!(
        vec!["eurusd@kline_5m"],
        listed["result"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect::<Vec<_>>()
    );

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", running.addr))
        .await
        .expect("connect terminal");
    ws.send(Message::text(
        r#"{"method":"SUBSCRIBE","params":["!miniTicker@arr","!ticker@arr"],"id":1}"#,
    ))
    .await
    .unwrap();
    assert_eq!(1, wait_result(&mut ws, 1).await["id"]);

    let mut saw_mini = false;
    let mut saw_full = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while (!saw_mini || !saw_full) && tokio::time::Instant::now() < deadline {
        let frame = next_json(&mut ws).await;
        let Some(rows) = frame.as_array() else {
            continue;
        };
        for row in rows {
            if row["e"] == "24hrMiniTicker" && row["s"] == "eurusd" {
                assert_eq!("1.085", row["c"]);
                assert_eq!("4", row["v"]);
                assert_eq!("4.34", row["q"]);
                saw_mini = true;
            }
            if row["e"] == "24hrTicker" && row["s"] == "eurusd" {
                assert_eq!("1.085", row["c"]);
                assert_eq!("1.085", row["b"]);
                assert_eq!("1.086", row["a"]);
                assert_eq!("4", row["v"]);
                saw_full = true;
            }
        }
    }
    assert!(saw_mini, "did not receive !miniTicker@arr");
    assert!(saw_full, "did not receive !ticker@arr");
    running.shutdown().await;
}
