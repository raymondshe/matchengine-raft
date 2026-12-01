//! WebSocket fan-out microbenchmark.
//!
//! Starts the reference market-data service on a channel source, connects N
//! WebSocket clients to `eurusd@bookTicker`, and publishes one BBO update per
//! tick. Reports aggregate frames/s and per-client frames/s. This measures the
//! shared-hub serialize-once + per-connection send cost; it does not include
//! Aeron ingestion. The default uses terminal conflation; `--exact` disables
//! terminal conflation and its frame budget and waits for every client to drain.
//!
//! ```text
//! cargo run --manifest-path market_data_system/Cargo.toml \
//!   --release --bench ws_fanout -- --clients 64 --updates 10000
//! ```

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use futures_util::SinkExt;
use futures_util::StreamExt;
use matchengine_marketdata::BoxedSource;
use matchengine_marketdata::Config;
use matchengine_marketdata::SymbolSpec;
use matchengine_marketdata::channel_source;
use matchengine_marketdata::start;
use matchengine_raft::market_data::BboRecord;
use matchengine_raft::market_data::MarketMessage;
use matchengine_raft::market_data::MessageBody;
use matchengine_raft::market_data::STREAM_BBO;
use matchengine_raft::order_book::Fixed;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message;

fn fixed(value: &str) -> Fixed {
    value.parse().unwrap()
}

fn bbo(seq: u64) -> MarketMessage {
    MarketMessage {
        stream: STREAM_BBO,
        flags: 0,
        market_seq: seq,
        sub_seq: 0,
        log_index: seq + 1,
        ordinal: 0,
        epoch: 1,
        leader_id: 1,
        ts_ms: 1_000 + seq,
        symbol_id: 0,
        body: MessageBody::Bbo(BboRecord {
            last_trade: Some(fixed("1.085")),
            bid: fixed("1.085"),
            bid_volume: fixed("10"),
            ask: fixed("1.086"),
            ask_volume: fixed("5"),
            mid: Some(fixed("1.0855")),
            spread: Some(fixed("0.001")),
        }),
    }
}

struct Options {
    clients: usize,
    updates: u64,
    rate: u64,
    /// Exact fan-out disables both terminal conflation and the frame budget.
    exact: bool,
}

#[derive(Default)]
struct ClientStats {
    errors: AtomicU64,
    eofs: AtomicU64,
    close_codes: Mutex<BTreeMap<u16, u64>>,
}

impl ClientStats {
    fn record_close(&self, code: u16) {
        *self.close_codes.lock().unwrap().entry(code).or_default() += 1;
    }
}

fn options() -> Options {
    let mut options = Options {
        clients: 64,
        updates: 10_000,
        rate: 50_000,
        exact: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .unwrap_or_else(|| panic!("missing value for {arg}"))
        };
        match arg.as_str() {
            "--clients" => options.clients = value().parse().expect("clients"),
            "--updates" => options.updates = value().parse().expect("updates"),
            "--rate" => options.rate = value().parse().expect("rate"),
            "--exact" => options.exact = true,
            "--bench" => {}
            other => {
                panic!("unknown argument {other:?}; use --clients, --updates, --rate, --exact")
            }
        }
    }
    assert!(options.clients > 0, "clients must be positive");
    assert!(options.updates > 0, "updates must be positive");
    assert!(options.rate > 0, "rate must be positive");
    options
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let options = options();
    let (tx, source): (_, BoxedSource) = channel_source(options.clients + options.updates as usize);
    let mut config = Config::for_test("127.0.0.1:0");
    config.max_connections = options.clients + 2;
    config.max_subscriptions = options.clients.saturating_mul(2).max(1_024);
    config.max_queue_bytes = 1_048_576;
    config.max_total_queue_bytes = 536_870_912;
    config.write_timeout = Duration::from_secs(10);
    config.queue = 4_096;
    config.broadcast_capacity = 4_096;
    config.snapshot_levels = 20;
    // Match the standalone terminal defaults unless raw fan-out is requested.
    config.terminal_conflation_ms = if options.exact { 0 } else { 100 };
    config.terminal_max_frames_per_second = if options.exact { 0 } else { 2_000 };
    let mode = if options.exact {
        "exact (terminal_conflation_ms=0, terminal_max_frames_per_second=0)"
    } else {
        "terminal/default (terminal_conflation_ms=100, terminal_max_frames_per_second=2000)"
    };
    println!("ws_fanout mode: {mode}");
    let spec: SymbolSpec = config.symbols[0].clone();
    let running = start(config, vec![(spec, source)])
        .await
        .expect("start service");

    // Seed a cached BBO so subscribe-time snapshots do not race the first tick.
    tx.send(Ok(bbo(0))).await.expect("seed BBO");
    tokio::time::sleep(Duration::from_millis(100)).await;

    let (stop_tx, stop_rx) = watch::channel(false);
    let client_stats = Arc::new(ClientStats::default());
    let completed_clients = Arc::new(AtomicUsize::new(0));
    let mut clients = Vec::with_capacity(options.clients);
    for _ in 0..options.clients {
        let url = format!("ws://{}/ws", running.addr);
        let (mut ws, _) = tokio_tungstenite::connect_async(url)
            .await
            .expect("connect websocket");
        ws.send(Message::text(
            r#"{"method":"SUBSCRIBE","params":["eurusd@bookTicker"],"id":1}"#,
        ))
        .await
        .expect("subscribe");
        if options.exact {
            // A fixed sleep is not a subscription barrier at thousands of
            // connections. Wait until the server has registered this receiver
            // before any timed update can be offered.
            loop {
                match ws.next().await.expect("subscription acknowledgment") {
                    Ok(Message::Text(text)) => {
                        let value: serde_json::Value =
                            serde_json::from_str(&text).expect("subscription response JSON");
                        if value["id"].as_u64() == Some(1) {
                            assert!(
                                value.get("result").is_some_and(serde_json::Value::is_null),
                                "subscription failed: {text}"
                            );
                            break;
                        }
                    }
                    Ok(Message::Close(frame)) => {
                        panic!("connection closed before subscription acknowledgment: {frame:?}")
                    }
                    Err(error) => panic!("subscription acknowledgment error: {error}"),
                    Ok(_) => {}
                }
            }
        }
        let stop_rx = stop_rx.clone();
        let stats = client_stats.clone();
        let completed = completed_clients.clone();
        let expected_frames = options.updates;
        let exact = options.exact;
        clients.push(tokio::spawn(async move {
            let mut stop_rx = stop_rx;
            let mut frames = 0u64;
            let mut completion_recorded = false;
            loop {
                tokio::select! {
                    changed = stop_rx.changed() => {
                        if changed.is_err() || *stop_rx.borrow() {
                            break;
                        }
                    }
                    frame = ws.next() => match frame {
                        Some(Ok(Message::Text(text))) => {
                            if serde_json::from_str::<serde_json::Value>(&text)
                                .ok()
                                .and_then(|value| value["u"].as_u64())
                                .is_some_and(|u| u > 1)
                            {
                                frames += 1;
                                if exact
                                    && !completion_recorded
                                    && frames >= expected_frames
                                {
                                    completed.fetch_add(1, Ordering::Relaxed);
                                    completion_recorded = true;
                                }
                            }
                        }
                        Some(Ok(Message::Close(Some(frame)))) => {
                            stats.record_close(u16::from(frame.code));
                            break;
                        }
                        Some(Ok(Message::Close(None))) | Some(Ok(_)) => {}
                        Some(Err(error)) => {
                            let number = stats.errors.fetch_add(1, Ordering::Relaxed);
                            if number < 10 {
                                eprintln!("client websocket error: {error}");
                            }
                            break;
                        }
                        None => {
                            stats.eofs.fetch_add(1, Ordering::Relaxed);
                            break;
                        }
                    }
                }
            }
            frames
        }));
    }

    // Let subscriptions attach before starting the timed feed.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let period = Duration::from_secs_f64(1.0 / options.rate as f64);
    let mut tick = tokio::time::interval(period);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let started = Instant::now();
    for seq in 1..=options.updates {
        tick.tick().await;
        tx.send(Ok(bbo(seq))).await.expect("feed BBO");
    }
    let elapsed = started.elapsed();
    drop(tx);

    // Exact mode waits until every client has counted every offered update (or
    // a bounded deadline expires). Conflated mode keeps the original short
    // quiet-period drain because its delivery count is intentionally lossy.
    let drain_started = Instant::now();
    let mut drain_timed_out = false;
    if options.exact {
        while completed_clients.load(Ordering::Relaxed) < options.clients
            && drain_started.elapsed() < Duration::from_secs(30)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        drain_timed_out = completed_clients.load(Ordering::Relaxed) < options.clients;
    } else {
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let drain_elapsed = drain_started.elapsed();
    let completed = completed_clients.load(Ordering::Relaxed);
    let _ = stop_tx.send(true);

    let mut received = 0u64;
    let mut join_errors = 0u64;
    for client in clients {
        match client.await {
            Ok(frames) => received += frames,
            Err(error) => {
                join_errors += 1;
                if join_errors <= 10 {
                    eprintln!("client task error: {error}");
                }
            }
        }
    }
    let per_client = received as f64 / options.clients as f64;
    let frame_rate = received as f64 / elapsed.as_secs_f64();
    let end_to_end_rate = received as f64 / (elapsed + drain_elapsed).as_secs_f64();
    let offered = options.updates as f64 / elapsed.as_secs_f64();
    let errors = client_stats.errors.load(Ordering::Relaxed);
    let eofs = client_stats.eofs.load(Ordering::Relaxed);
    let close_codes = client_stats.close_codes.lock().unwrap().clone();
    println!(
        "ws_fanout [{mode}]: {} clients, {} updates, feed wall {:?}, drain {:?}, offered {:.0}/s",
        options.clients, options.updates, elapsed, drain_elapsed, offered
    );
    println!(
        "  received {received} frames ({per_client:.1}/client), {frame_rate:.0} frames/s (feed window), {end_to_end_rate:.0} frames/s (feed+drain)"
    );
    println!(
        "  exact clients complete {completed}/{}, drain timed out={drain_timed_out}, client errors={errors}, EOFs={eofs}, join errors={join_errors}, close codes={close_codes:?}",
        options.clients
    );

    running.shutdown().await;
}
