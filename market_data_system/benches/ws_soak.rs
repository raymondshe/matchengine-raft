//! Market-data fan-out and slow-consumer soak driver.
//!
//! Modes:
//!   --mode local   start the reference service in-process on channel sources
//!   --mode remote  drive a deployed service through its WebSocket URL
//!
//! One invocation runs one phase (`steady`, `churn`, `storm`, `slow`,
//! `reconnect`) for `--duration` seconds, samples the service `/metrics` JSON
//! once a second and writes JSONL samples plus a final summary. See
//! `docs/MARKET_DATA_SOAK_DESIGN.md`.
//!
//! The local source emits every stream kind in the default mixed payload:
//! `bookTicker`, `trade`, `depth@100ms` (seeded by a valid depth snapshot) and
//! `kline_1s`. `--payload depth-snapshot` emits large reset snapshots and
//! `--payload combined` exercises the `/stream?streams=...` envelope. Client
//! tasks use a periodic read wake-up so a quiet source or a stopped stream
//! cannot strand a local soak after its duration.

use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use futures_util::SinkExt;
use futures_util::StreamExt;
use matchengine_marketdata::BoxedSource;
use matchengine_marketdata::Config;
use matchengine_marketdata::SymbolSpec;
use matchengine_marketdata::channel_source;
use matchengine_marketdata::start;
use matchengine_raft::market_data::BarRecord;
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
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::MatchErrors;
use matchengine_raft::order_book::OrderSide;
use serde_json::Value;
use serde_json::json;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message;

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

// `status` requires `--extensions` and is not enabled on the deployed global
// service, so the default mix uses only the Binance-compatible public streams.
// One depth stream per symbol: the raw `/ws` frame does not carry the stream
// key, so mixing two depth speeds would make `u`-contiguity checks meaningless.
const STREAM_PARTS: [&str; 4] = ["bookTicker", "trade", "depth@100ms", "kline_1s"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Payload {
    Mixed,
    BookTicker,
    Trade,
    Kline,
    DepthUpdate,
    DepthSnapshot,
    Combined,
}

impl Payload {
    fn parse(value: &str) -> Self {
        let normalized = value.trim().to_ascii_lowercase().replace(['-', '_'], "");
        match normalized.as_str() {
            "mixed" => Self::Mixed,
            "bookticker" => Self::BookTicker,
            "trade" => Self::Trade,
            "kline" => Self::Kline,
            "depthupdate" => Self::DepthUpdate,
            "depthsnapshot" => Self::DepthSnapshot,
            "combined" => Self::Combined,
            other => panic!(
                "unknown payload {other:?}; use mixed|bookTicker|trade|kline|depth-update|depth-snapshot|combined"
            ),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Mixed => "mixed",
            Self::BookTicker => "bookTicker",
            Self::Trade => "trade",
            Self::Kline => "kline",
            Self::DepthUpdate => "depth-update",
            Self::DepthSnapshot => "depth-snapshot",
            Self::Combined => "combined",
        }
    }

    fn parts(self) -> &'static [&'static str] {
        match self {
            Self::Mixed => &STREAM_PARTS,
            Self::BookTicker => &["bookTicker"],
            Self::Trade => &["trade"],
            Self::Kline => &["kline_1s"],
            Self::DepthUpdate | Self::DepthSnapshot | Self::Combined => &["depth@100ms"],
        }
    }
}

#[derive(Clone, Copy)]
enum SourceKind {
    Bbo,
    Trade,
    Delta,
    Bar,
    Snapshot,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Steady,
    Churn,
    Storm,
    Slow,
    Reconnect,
}

impl Phase {
    fn parse(value: &str) -> Self {
        match value {
            "steady" => Self::Steady,
            "churn" => Self::Churn,
            "storm" => Self::Storm,
            "slow" => Self::Slow,
            "reconnect" => Self::Reconnect,
            other => panic!("unknown phase {other:?}; use steady|churn|storm|slow|reconnect"),
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Steady => "steady",
            Self::Churn => "churn",
            Self::Storm => "storm",
            Self::Slow => "slow",
            Self::Reconnect => "reconnect",
        }
    }
}

async fn connect_ws(url: &str, retries: usize) -> Option<Ws> {
    let attempts = retries.max(1);
    for attempt in 0..attempts {
        match tokio_tungstenite::connect_async(url).await {
            Ok((ws, _)) => return Some(ws),
            Err(_) if attempt + 1 < attempts => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(_) => return None,
        }
    }
    None
}

async fn send_subscriptions(ws: &mut Ws, names: &[String], chunk: usize, base_id: u64) -> bool {
    for (index, part) in names.chunks(chunk.max(1)).enumerate() {
        let message = Message::text(
            json!({"method":"SUBSCRIBE","params":part,"id":base_id + index as u64}).to_string(),
        );
        if ws.send(message).await.is_err() {
            return false;
        }
    }
    true
}

struct Options {
    mode: String,
    phase: Phase,
    payload: Payload,
    clients: usize,
    streams: usize,
    symbols: Vec<String>,
    duration: u64,
    rate: u64,
    slow_fraction: f64,
    slow_pause_ms: u64,
    read_deadline_ms: u64,
    snapshot_levels: usize,
    ws_url: String,
    metrics_url: String,
    extra_urls: Vec<String>,
    label: String,
    out: String,
    connect_delay_ms: u64,
    connect_retries: usize,
    max_connections: usize,
    max_subscriptions: usize,
    max_queue_bytes: usize,
    max_total_queue_bytes: usize,
    subscribe_chunk: usize,
}

fn value_of<I: Iterator<Item = String>>(args: &mut I, arg: &str) -> String {
    args.next()
        .unwrap_or_else(|| panic!("missing value for {arg}"))
}

fn options() -> Options {
    let default_symbols = "eurusd:1:EUR:USD,gbpusd:2:GBP:USD,btcusdt:3:BTC:USDT";
    let mut o = Options {
        mode: "local".to_string(),
        phase: Phase::Steady,
        payload: Payload::Mixed,
        clients: 64,
        streams: 32,
        symbols: default_symbols.split(',').map(str::to_string).collect(),
        duration: 60,
        rate: 5_000,
        slow_fraction: 0.25,
        slow_pause_ms: 5_000,
        read_deadline_ms: 1_000,
        snapshot_levels: 20,
        ws_url: "http://127.0.0.1:24804/ws".to_string(),
        metrics_url: "http://127.0.0.1:24804/metrics".to_string(),
        extra_urls: Vec::new(),
        label: "local".to_string(),
        out: "dist/soak/local.jsonl".to_string(),
        connect_delay_ms: 0,
        connect_retries: 3,
        max_connections: 0,
        max_subscriptions: 0,
        max_queue_bytes: 0,
        max_total_queue_bytes: 0,
        subscribe_chunk: 256,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--mode" => o.mode = value_of(&mut args, &arg),
            "--phase" => o.phase = Phase::parse(&value_of(&mut args, &arg)),
            "--payload" => o.payload = Payload::parse(&value_of(&mut args, &arg)),
            "--clients" => o.clients = value_of(&mut args, &arg).parse().expect("clients"),
            "--streams" => o.streams = value_of(&mut args, &arg).parse().expect("streams"),
            "--symbols" => {
                o.symbols = value_of(&mut args, &arg)
                    .split(',')
                    .map(str::to_string)
                    .collect()
            }
            "--duration" => o.duration = value_of(&mut args, &arg).parse().expect("duration"),
            "--rate" => o.rate = value_of(&mut args, &arg).parse().expect("rate"),
            "--slow-fraction" => {
                o.slow_fraction = value_of(&mut args, &arg).parse().expect("slow fraction")
            }
            "--slow-pause-ms" => {
                o.slow_pause_ms = value_of(&mut args, &arg).parse().expect("slow pause ms")
            }
            "--read-deadline-ms" => {
                o.read_deadline_ms = value_of(&mut args, &arg).parse().expect("read deadline ms")
            }
            "--snapshot-levels" => {
                o.snapshot_levels = value_of(&mut args, &arg).parse().expect("snapshot levels")
            }
            "--ws-url" => o.ws_url = value_of(&mut args, &arg),
            "--metrics-url" => o.metrics_url = value_of(&mut args, &arg),
            "--extra-urls" => {
                let raw = value_of(&mut args, &arg);
                o.extra_urls = raw
                    .split(',')
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            "--label" => o.label = value_of(&mut args, &arg),
            "--out" => o.out = value_of(&mut args, &arg),
            "--connect-delay-ms" => {
                o.connect_delay_ms = value_of(&mut args, &arg).parse().expect("connect delay")
            }
            "--connect-retries" => {
                o.connect_retries = value_of(&mut args, &arg).parse().expect("connect retries")
            }
            "--max-connections" => {
                o.max_connections = value_of(&mut args, &arg).parse().expect("max connections")
            }
            "--max-subscriptions" => {
                o.max_subscriptions = value_of(&mut args, &arg)
                    .parse()
                    .expect("max subscriptions")
            }
            "--max-queue-bytes" => {
                o.max_queue_bytes = value_of(&mut args, &arg).parse().expect("max queue bytes")
            }
            "--max-total-queue-bytes" => {
                o.max_total_queue_bytes = value_of(&mut args, &arg)
                    .parse()
                    .expect("max total queue bytes")
            }
            "--subscribe-chunk" => {
                o.subscribe_chunk = value_of(&mut args, &arg)
                    .parse::<usize>()
                    .expect("subscribe chunk")
                    .max(1)
            }
            "--bench" => {}
            other => panic!("unknown argument {other:?}"),
        }
    }
    assert!(o.streams > 0 && o.duration > 0 && o.rate > 0);
    assert!((0.0..=1.0).contains(&o.slow_fraction));
    assert!(o.snapshot_levels > 0, "snapshot levels must be positive");
    assert!(
        o.mode == "local" || o.mode == "remote",
        "mode must be local or remote"
    );
    o
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn symbol_names(raw: &[String]) -> Vec<String> {
    raw.iter()
        .map(|entry| entry.split(':').next().unwrap_or(entry).to_string())
        .collect()
}

fn symbol_specs(raw: &[String]) -> Vec<SymbolSpec> {
    raw.iter()
        .map(|entry| {
            let parts: Vec<&str> = entry.split(':').collect();
            assert_eq!(parts.len(), 4, "symbol entry must be name:id:base:quote");
            SymbolSpec {
                symbol: parts[0].to_string(),
                symbol_id: parts[1].parse().expect("symbol id"),
                base_asset: parts[2].to_string(),
                quote_asset: parts[3].to_string(),
            }
        })
        .collect()
}

fn base_units(symbol_id: u32) -> i128 {
    1_085_000_000_000_000_000i128 + i128::from(symbol_id) * 1_000_000_000_000
}

fn message_header(
    stream: u16,
    flags: u16,
    market_seq: u64,
    ts_ms: u64,
    symbol_id: u32,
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
        symbol_id,
        body,
    }
}

fn bbo(symbol_id: u32, seq: u64, ts_ms: u64) -> MarketMessage {
    let base = base_units(symbol_id);
    let drift = (seq % 7) as i128 * 1_000_000_000_000;
    let price = Fixed::from_units(base + drift);
    let ask = Fixed::from_units(base + 1_000_000_000_000_000 + drift);
    message_header(
        STREAM_BBO,
        0,
        seq,
        ts_ms,
        symbol_id,
        MessageBody::Bbo(BboRecord {
            last_trade: Some(price),
            bid: price,
            bid_volume: Fixed::from_units(10),
            ask,
            ask_volume: Fixed::from_units(5),
            mid: Some(Fixed::from_units(base + 500_000_000_000_000)),
            spread: Some(Fixed::from_units(1_000_000_000_000_000)),
        }),
    )
}

fn trade(symbol_id: u32, seq: u64, ts_ms: u64) -> MarketMessage {
    let price = Fixed::from_units(base_units(symbol_id));
    message_header(
        STREAM_TRADE,
        0,
        seq,
        ts_ms,
        symbol_id,
        MessageBody::Trade(vec![TradeRecord {
            log_index: seq + 1,
            ordinal: 0,
            ts_ms,
            price,
            volume: Fixed::from_units(1),
            quote_volume: price,
            taker_fee: Fixed::ZERO,
            taker_fee_asset: None,
            maker_fee: Fixed::ZERO,
            maker_fee_asset: None,
            error: MatchErrors::NONE,
            taker_side: OrderSide::Buy,
            taker_sequence: seq + 1,
            maker_sequence: seq,
        }]),
    )
}

fn bar(symbol_id: u32, seq: u64, ts_ms: u64) -> MarketMessage {
    let price = Fixed::from_units(base_units(symbol_id));
    let window_start_ms = (ts_ms / 1_000) * 1_000;
    let closed = seq.is_multiple_of(4);
    message_header(
        STREAM_BAR,
        if closed { flags::BAR_CLOSE } else { 0 },
        seq,
        ts_ms,
        symbol_id,
        MessageBody::Bar(BarRecord {
            interval_ms: 1_000,
            window_start_ms,
            last_ts_ms: ts_ms.max(window_start_ms),
            open: price,
            high: price,
            low: price,
            close: price,
            volume: Fixed::from_units(2),
            trade_count: 1,
            bar_seq: seq,
        }),
    )
}

fn depth_delta(symbol_id: u32, seq: u64, ts_ms: u64) -> MarketMessage {
    let base = base_units(symbol_id);
    let side = if seq.is_multiple_of(2) {
        OrderSide::Buy
    } else {
        OrderSide::Sell
    };
    let offset = (seq % 32) as i128 * 1_000_000_000_000;
    let price = match side {
        OrderSide::Buy => Fixed::from_units(base - offset),
        OrderSide::Sell => Fixed::from_units(base + 1_000_000_000_000_000 + offset),
    };
    let volume = Fixed::from_units(1 + (seq % 9) as i128);
    message_header(
        STREAM_DEPTH_DELTA,
        0,
        seq,
        ts_ms,
        symbol_id,
        MessageBody::DepthDelta(vec![LevelUpdate {
            side,
            level: DepthLevel {
                price,
                volume,
                orders: 1,
            },
        }]),
    )
}

fn depth_snapshot(symbol_id: u32, seq: u64, ts_ms: u64, levels: usize) -> MarketMessage {
    let base = base_units(symbol_id);
    let step = 1_000_000_000_000i128;
    let bids = (0..levels)
        .map(|index| DepthLevel {
            price: Fixed::from_units(base - index as i128 * step),
            volume: Fixed::from_units(10),
            orders: 1,
        })
        .collect();
    let asks = (0..levels)
        .map(|index| DepthLevel {
            price: Fixed::from_units(base + 1_000_000_000_000_000 + index as i128 * step),
            volume: Fixed::from_units(5),
            orders: 2,
        })
        .collect();
    message_header(
        STREAM_DEPTH_SNAPSHOT,
        flags::SNAPSHOT | flags::RESET,
        seq,
        ts_ms,
        symbol_id,
        MessageBody::DepthSnapshot(DepthSnapshotRecord { bids, asks }),
    )
}

fn source_message(
    kind: SourceKind,
    symbol_id: u32,
    seq: u64,
    ts_ms: u64,
    snapshot_levels: usize,
) -> MarketMessage {
    match kind {
        SourceKind::Bbo => bbo(symbol_id, seq, ts_ms),
        SourceKind::Trade => trade(symbol_id, seq, ts_ms),
        SourceKind::Delta => depth_delta(symbol_id, seq, ts_ms),
        SourceKind::Bar => bar(symbol_id, seq, ts_ms),
        SourceKind::Snapshot => depth_snapshot(symbol_id, seq, ts_ms, snapshot_levels),
    }
}

fn stream_names(
    symbols: &[String],
    streams: usize,
    rotation: usize,
    parts: &[&str],
) -> Vec<String> {
    let parts = if parts.is_empty() {
        &STREAM_PARTS[..]
    } else {
        parts
    };
    (0..streams)
        .map(|i| {
            // Cycle stream kinds first and advance symbols every full kind
            // pass: any `streams` up to `symbols * parts` is unique and a
            // 4-stream mixed client receives all four public stream types.
            let part = parts[i % parts.len()];
            let symbol = &symbols[(i / parts.len() + rotation) % symbols.len()];
            format!("{symbol}@{part}")
        })
        .collect()
}

#[derive(Default)]
struct ClientStats {
    frames: AtomicU64,
    bytes_total: AtomicU64,
    max_frame_bytes: AtomicU64,
    depth_snapshots: AtomicU64,
    frame_kinds: Mutex<HashMap<&'static str, u64>>,
    close_1013: AtomicU64,
    close_other: AtomicU64,
    errors: AtomicU64,
    gaps: AtomicU64,
    gap_examples: Mutex<Vec<String>>,
    reconnects: AtomicU64,
}

enum FrameOutcome {
    Continue,
    Closed(Option<u16>),
    Error,
}

fn handle_frame(
    frame: Option<Result<Message, tokio_tungstenite::tungstenite::Error>>,
    stats: &ClientStats,
    last_u: &mut HashMap<String, u64>,
) -> FrameOutcome {
    match frame {
        Some(Ok(Message::Text(text))) => {
            stats.frames.fetch_add(1, Ordering::Relaxed);
            let bytes = text.len() as u64;
            stats.bytes_total.fetch_add(bytes, Ordering::Relaxed);
            stats.max_frame_bytes.fetch_max(bytes, Ordering::Relaxed);
            if let Ok(value) = serde_json::from_str::<Value>(&text) {
                // Combined `/stream` frames wrap the payload under `data`.
                let payload = value.get("data").unwrap_or(&value);
                let kind = match payload["e"].as_str() {
                    Some("trade") => "trade",
                    Some("kline") => "kline",
                    Some("depthUpdate") => "depth-update",
                    Some("depthSnapshot") => "depth-snapshot",
                    Some("resync") => "resync",
                    _ if payload.get("b").is_some() && payload.get("a").is_some() => "bookTicker",
                    Some(_) => "other",
                    None if payload.get("result").is_some() || payload.get("code").is_some() => {
                        "control"
                    }
                    None => "other",
                };
                *stats.frame_kinds.lock().unwrap().entry(kind).or_default() += 1;
                match payload["e"].as_str() {
                    Some("depthSnapshot") => {
                        stats.depth_snapshots.fetch_add(1, Ordering::Relaxed);
                    }
                    Some("depthUpdate") => {
                        if let (Some(symbol), Some(u)) =
                            (payload["s"].as_str(), payload["u"].as_u64())
                        {
                            let first = payload["U"].as_u64().unwrap_or(u);
                            if let Some(prev) = last_u.get(symbol)
                                && first != *prev + 1
                            {
                                stats.gaps.fetch_add(1, Ordering::Relaxed);
                                let mut examples = stats.gap_examples.lock().unwrap();
                                if examples.len() < 5 {
                                    examples.push(format!("{symbol}: {prev}+1 != {first} (u={u})"));
                                }
                            }
                            last_u.insert(symbol.to_string(), u);
                        }
                    }
                    _ => {}
                }
            }
            FrameOutcome::Continue
        }
        Some(Ok(Message::Close(Some(frame)))) => FrameOutcome::Closed(Some(u16::from(frame.code))),
        Some(Ok(Message::Close(None))) | None => FrameOutcome::Closed(None),
        Some(Ok(_)) => FrameOutcome::Continue,
        Some(Err(_)) => {
            stats.errors.fetch_add(1, Ordering::Relaxed);
            FrameOutcome::Error
        }
    }
}

async fn sample_metrics(url: &str) -> Option<Value> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .ok()?;
    let text = client.get(url).send().await.ok()?.text().await.ok()?;
    serde_json::from_str(&text).ok()
}

async fn wait_local_ready(addr: &str) {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
        .expect("ready probe client");
    let url = format!("http://{addr}/ready");
    for _ in 0..300 {
        if let Ok(response) = client.get(&url).send().await
            && response.status().is_success()
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("local market-data service did not become ready");
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let o = options();

    let local_mode = o.mode == "local";
    let (ws_url, metrics_url, producer, service) = if local_mode {
        let specs = symbol_specs(&o.symbols);
        let mut config = Config::new("127.0.0.1:0", specs.clone());
        config.max_connections = if o.max_connections > 0 {
            o.max_connections
        } else {
            o.clients + 4
        };
        config.max_streams = o.streams.max(8);
        config.fast_max_streams = o.streams.max(8);
        if o.max_subscriptions > 0 {
            config.max_subscriptions = o.max_subscriptions;
        }
        if o.max_queue_bytes > 0 {
            config.max_queue_bytes = o.max_queue_bytes;
        }
        if o.max_total_queue_bytes > 0 {
            config.max_total_queue_bytes = o.max_total_queue_bytes;
        }
        config.queue = 1_024;
        config.broadcast_capacity = 4_096;
        config.snapshot_levels = o.snapshot_levels;
        config.terminal_conflation_ms = 100;
        config.terminal_max_frames_per_second = 2_000;
        let snapshot_levels = config.snapshot_levels;
        let mut txs = Vec::with_capacity(specs.len());
        let mut sources: Vec<(SymbolSpec, BoxedSource)> = Vec::with_capacity(specs.len());
        for spec in &specs {
            let (tx, source): (_, BoxedSource) = channel_source(8_192);
            txs.push(tx);
            sources.push((spec.clone(), source));
        }
        let service = start(config, sources).await.expect("start local service");
        for (i, (tx, spec)) in txs.iter().zip(specs.iter()).enumerate() {
            let ts = now_ms() as u64 + i as u64;
            // Establish the depth snapshot boundary before any gated frame.
            tx.send(Ok(depth_snapshot(spec.symbol_id, 0, ts, snapshot_levels)))
                .await
                .expect("seed depth snapshot");
            tx.send(Ok(bbo(spec.symbol_id, 1, ts + 1)))
                .await
                .expect("seed BBO");
            tx.send(Ok(trade(spec.symbol_id, 2, ts + 2)))
                .await
                .expect("seed trade");
            tx.send(Ok(bar(spec.symbol_id, 3, ts + 3)))
                .await
                .expect("seed bar");
            tx.send(Ok(depth_delta(spec.symbol_id, 4, ts + 4)))
                .await
                .expect("seed depth delta");
        }
        wait_local_ready(&service.addr).await;
        let payload = o.payload;
        let rate = o.rate;
        let producer = tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs_f64(1.0 / rate as f64));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut seq = 5u64;
            let mut last_ts = now_ms() as u64;
            loop {
                tick.tick().await;
                let ts = (now_ms() as u64).max(last_ts + 1);
                last_ts = ts;
                let index = (seq - 5) as usize;
                let symbol_index = index % specs.len();
                let spec = &specs[symbol_index];
                let kind = match payload {
                    Payload::Mixed => match (index / specs.len()) % 4 {
                        0 => SourceKind::Bbo,
                        1 => SourceKind::Trade,
                        2 => SourceKind::Delta,
                        _ => SourceKind::Bar,
                    },
                    Payload::BookTicker => SourceKind::Bbo,
                    Payload::Trade => SourceKind::Trade,
                    Payload::Kline => SourceKind::Bar,
                    Payload::DepthUpdate => SourceKind::Delta,
                    Payload::DepthSnapshot | Payload::Combined => SourceKind::Snapshot,
                };
                let message = source_message(kind, spec.symbol_id, seq, ts, snapshot_levels);
                if txs[symbol_index].send(Ok(message)).await.is_err() {
                    break;
                }
                seq += 1;
            }
        });
        (
            format!("ws://{}", service.addr),
            format!("http://{}/metrics", service.addr),
            Some(producer),
            Some(service),
        )
    } else {
        (o.ws_url.clone(), o.metrics_url.clone(), None, None)
    };

    let client_stats = Arc::new(ClientStats::default());
    let names_by_symbol = symbol_names(&o.symbols);
    let (stop_tx, stop_rx) = watch::channel(false);
    let mut tasks = Vec::with_capacity(o.clients);
    for client_id in 0..o.clients {
        if o.connect_delay_ms > 0 && client_id > 0 && client_id % 16 == 0 {
            tokio::time::sleep(Duration::from_millis(o.connect_delay_ms)).await;
        }
        let names = stream_names(
            &names_by_symbol,
            o.streams,
            client_id % names_by_symbol.len(),
            o.payload.parts(),
        );
        let stats = client_stats.clone();
        let base_url = ws_url.clone();
        let combined_local = local_mode && o.payload == Payload::Combined;
        let url = if combined_local {
            format!("{}/stream?streams={}", base_url, names.join("/"))
        } else if local_mode {
            format!("{}/ws", base_url)
        } else {
            base_url
        };
        let phase = o.phase;
        let duration = o.duration;
        let connect_retries = o.connect_retries.max(1);
        let slow_pause = Duration::from_millis(o.slow_pause_ms)
            .min(Duration::from_secs(duration).saturating_sub(Duration::from_millis(250)));
        let read_deadline = Duration::from_millis(o.read_deadline_ms.max(10));
        let mut stop_rx = stop_rx.clone();
        let slow = o.phase == Phase::Slow
            && o.slow_fraction > 0.0
            && (client_id as f64 / o.clients as f64) < o.slow_fraction;
        let subscribe_chunk = o.subscribe_chunk;
        tasks.push(tokio::spawn(async move {
            let Some(mut ws) = connect_ws(&url, connect_retries).await else {
                stats.errors.fetch_add(1, Ordering::Relaxed);
                return;
            };
            if !send_subscriptions(&mut ws, &names, subscribe_chunk, 1).await {
                stats.errors.fetch_add(1, Ordering::Relaxed);
                return;
            }
            let started = Instant::now();
            let mut last_u: HashMap<String, u64> = HashMap::new();
            let mut reconnect_at = started + Duration::from_secs(duration / 2);
            let mut churn_at = started + Duration::from_secs(2);
            let mut slow_until = slow.then(|| started + slow_pause);
            let mut slow_reconnected = false;
            let mut read_tick = tokio::time::interval_at(
                tokio::time::Instant::now() + read_deadline,
                read_deadline,
            );
            read_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                if started.elapsed() >= Duration::from_secs(duration) {
                    break;
                }
                if phase == Phase::Reconnect && Instant::now() >= reconnect_at {
                    let _ = ws.close(None).await;
                    let Some(mut new_ws) = connect_ws(&url, connect_retries).await else {
                        stats.errors.fetch_add(1, Ordering::Relaxed);
                        break;
                    };
                    if !send_subscriptions(&mut new_ws, &names, subscribe_chunk, 2_000).await {
                        stats.errors.fetch_add(1, Ordering::Relaxed);
                        break;
                    }
                    ws = new_ws;
                    stats.reconnects.fetch_add(1, Ordering::Relaxed);
                    // A new connection starts a new snapshot boundary; old
                    // sequence numbers no longer apply.
                    last_u.clear();
                    reconnect_at = Instant::now() + Duration::from_secs(duration);
                    continue;
                }
                if (phase == Phase::Churn || phase == Phase::Storm) && Instant::now() >= churn_at {
                    let key = &names[client_id % names.len()];
                    let method = if phase == Phase::Storm {
                        "SUBSCRIBE"
                    } else {
                        "UNSUBSCRIBE"
                    };
                    let _ = ws
                        .send(Message::text(
                            json!({"method":method,"params":[key],"id":3}).to_string(),
                        ))
                        .await;
                    churn_at = Instant::now()
                        + if phase == Phase::Storm {
                            Duration::from_millis(500)
                        } else {
                            Duration::from_secs(2)
                        };
                }
                if let Some(until) = slow_until {
                    if Instant::now() < until {
                        tokio::select! {
                            changed = stop_rx.changed() => {
                                let _ = changed;
                                break;
                            }
                            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(until)) => {
                                continue;
                            }
                        }
                    }
                    slow_until = None;
                }
                let frame = tokio::select! {
                    changed = stop_rx.changed() => {
                        let _ = changed;
                        break;
                    }
                    _ = read_tick.tick() => {
                        if *stop_rx.borrow() {
                            break;
                        }
                        continue;
                    }
                    frame = ws.next() => frame,
                };
                match handle_frame(frame, &stats, &mut last_u) {
                    FrameOutcome::Continue => {}
                    FrameOutcome::Error => break,
                    FrameOutcome::Closed(code) => {
                        let is_1013 = code == Some(1013);
                        if is_1013 {
                            stats.close_1013.fetch_add(1, Ordering::Relaxed);
                        } else {
                            stats.close_other.fetch_add(1, Ordering::Relaxed);
                        }
                        if slow
                            && is_1013
                            && !slow_reconnected
                            && started.elapsed() + Duration::from_millis(500)
                                < Duration::from_secs(duration)
                        {
                            let Some(mut new_ws) = connect_ws(&url, connect_retries).await else {
                                stats.errors.fetch_add(1, Ordering::Relaxed);
                                break;
                            };
                            if !send_subscriptions(&mut new_ws, &names, subscribe_chunk, 3_000)
                                .await
                            {
                                stats.errors.fetch_add(1, Ordering::Relaxed);
                                break;
                            }
                            ws = new_ws;
                            last_u.clear();
                            slow_reconnected = true;
                            stats.reconnects.fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                        break;
                    }
                }
            }
        }));
    }

    if let Some(parent) = Path::new(&o.out).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut file = File::create(&o.out).expect("create soak output");
    let started = Instant::now();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(o.duration);
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticker.tick().await;
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        let mut extra = serde_json::Map::new();
        for url in &o.extra_urls {
            if let Some(value) = sample_metrics(url).await {
                extra.insert(url.clone(), value);
            }
        }
        let line = json!({
            "ts_ms": now_ms(),
            "run": o.label,
            "phase": o.phase.label(),
            "payload": o.payload.label(),
            "clients": o.clients,
            "streams_per_client": o.streams,
            "metrics": sample_metrics(&metrics_url).await,
            "extra": extra,
        });
        let _ = writeln!(file, "{line}");
        let _ = file.flush();
    }
    let _ = stop_tx.send(true);
    if let Some(producer) = producer {
        producer.abort();
        let _ = producer.await;
    }
    let abort_handles: Vec<_> = tasks.iter().map(|task| task.abort_handle()).collect();
    for (task, abort) in tasks.into_iter().zip(abort_handles) {
        if tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .is_err()
        {
            abort.abort();
        }
    }
    if let Some(service) = service
        && tokio::time::timeout(Duration::from_secs(5), service.shutdown())
            .await
            .is_err()
    {
        eprintln!("warning: local service shutdown exceeded 5 s");
    }
    let summary = json!({
        "ts_ms": now_ms(),
        "run": o.label,
        "phase": o.phase.label(),
        "payload": o.payload.label(),
        "summary": {
            "frames": client_stats.frames.load(Ordering::Relaxed),
            "bytes_total": client_stats.bytes_total.load(Ordering::Relaxed),
            "max_frame_bytes": client_stats.max_frame_bytes.load(Ordering::Relaxed),
            "depth_snapshots": client_stats.depth_snapshots.load(Ordering::Relaxed),
            "frame_kinds": client_stats.frame_kinds.lock().unwrap().clone(),
            "close_1013": client_stats.close_1013.load(Ordering::Relaxed),
            "close_other": client_stats.close_other.load(Ordering::Relaxed),
            "errors": client_stats.errors.load(Ordering::Relaxed),
            "sequence_gaps": client_stats.gaps.load(Ordering::Relaxed),
            "gap_examples": client_stats.gap_examples.lock().unwrap().clone(),
            "reconnects": client_stats.reconnects.load(Ordering::Relaxed),
            "elapsed_s": started.elapsed().as_secs(),
        }
    });
    let _ = writeln!(file, "{summary}");
    println!(
        "ws_soak [{}] payload={}: {} frames, {} gaps, {} reconnects, {} close_1013, {} errors, max frame {} B -> {}",
        o.phase.label(),
        o.payload.label(),
        client_stats.frames.load(Ordering::Relaxed),
        client_stats.gaps.load(Ordering::Relaxed),
        client_stats.reconnects.load(Ordering::Relaxed),
        client_stats.close_1013.load(Ordering::Relaxed),
        client_stats.errors.load(Ordering::Relaxed),
        client_stats.max_frame_bytes.load(Ordering::Relaxed),
        o.out
    );
}
