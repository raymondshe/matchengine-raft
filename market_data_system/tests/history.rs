//! End-to-end historical bars against a real TDengine `taosAdapter`.
//!
//! Skipped unless `TDENGINE_URL` is set (for example
//! `TDENGINE_URL=http://127.0.0.1:16041`). Each run uses a fresh database and
//! drops it afterwards, so it never touches the lab's `market_bars`.
//! `TDENGINE_HA_URL` adds the three-dnode `REPLICA 3` placement check and
//! `TDENGINE_TZ_URL` adds the UTC `INTERVAL(24h)` check against a non-UTC
//! server.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use matchengine_marketdata::BoxedSource;
use matchengine_marketdata::Config;
use matchengine_marketdata::DiscoveredSource;
use matchengine_marketdata::DiscoveryConfig;
use matchengine_marketdata::DiscoverySourceFactory;
use matchengine_marketdata::RegistrationDoc;
use matchengine_marketdata::RunningService;
use matchengine_marketdata::SymbolSpec;
use matchengine_marketdata::channel_source;
use matchengine_marketdata::config::HistoryConfig;
use matchengine_marketdata::feed::Registry;
use matchengine_marketdata::feed::SharedState;
use matchengine_marketdata::feed::Stats;
use matchengine_marketdata::history::BarRow;
use matchengine_marketdata::history::FIVE_MIN_MS;
use matchengine_marketdata::history::HistoryCatalog;
use matchengine_marketdata::history::HistoryControl;
use matchengine_marketdata::history::HistoryEvent;
use matchengine_marketdata::history::HistoryTrade;
use matchengine_marketdata::history::MIN_MS;
use matchengine_marketdata::history::SEC_MS;
use matchengine_marketdata::history::decimal;
use matchengine_marketdata::history::query;
use matchengine_marketdata::history::spool::TradeSpool;
use matchengine_marketdata::history::state;
use matchengine_marketdata::history::state::BarState;
use matchengine_marketdata::history::tdengine::HistoryStore;
use matchengine_marketdata::source::Item;
use matchengine_marketdata::start;
use matchengine_marketdata::task::TaskHealth;
use matchengine_raft::market_data::DepthSnapshotRecord;
use matchengine_raft::market_data::GAP_SUB_SEQ;
use matchengine_raft::market_data::HEARTBEAT_SUB_SEQ;
use matchengine_raft::market_data::MarketMessage;
use matchengine_raft::market_data::MessageBody;
use matchengine_raft::market_data::STREAM_DEPTH_SNAPSHOT;
use matchengine_raft::market_data::STREAM_STATUS;
use matchengine_raft::market_data::STREAM_TRADE;
use matchengine_raft::market_data::StatusRecord;
use matchengine_raft::market_data::TradeRecord;
use matchengine_raft::market_data::flags;
use matchengine_raft::order_book::FeeAsset;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::MatchErrors;
use matchengine_raft::order_book::OrderSide;
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

fn fixed(text: &str) -> Fixed {
    text.parse().unwrap()
}

fn test_database(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{prefix}_{}_{}", std::process::id(), nanos % 1_000_000_000)
}

fn current_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn trade(seq: u64, ts_ms: u64, price: &str, volume: &str) -> MarketMessage {
    MarketMessage {
        stream: STREAM_TRADE,
        flags: 0,
        market_seq: seq,
        sub_seq: 0,
        log_index: seq + 1,
        ordinal: 0,
        epoch: 1,
        leader_id: 1,
        ts_ms,
        symbol_id: 0,
        body: MessageBody::Trade(vec![TradeRecord {
            log_index: seq + 1,
            ordinal: 0,
            ts_ms,
            price: fixed(price),
            volume: fixed(volume),
            quote_volume: fixed("0.200000000000000001"),
            taker_fee: Fixed::ZERO,
            taker_fee_asset: Some(FeeAsset::Quote),
            maker_fee: Fixed::ZERO,
            maker_fee_asset: Some(FeeAsset::Quote),
            error: MatchErrors::NONE,
            taker_side: OrderSide::Buy,
            taker_sequence: seq,
            maker_sequence: 0,
        }]),
    }
}

#[derive(Debug)]
struct TestResponse {
    status: u16,
    headers: HashMap<String, String>,
    body: Value,
}

async fn get_response(addr: &str, path: &str) -> Option<TestResponse> {
    let mut stream = TcpStream::connect(addr).await.ok()?;
    let request = format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.ok()?;
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response).await;
    let text = String::from_utf8_lossy(&response);
    let (head, body) = text.split_once("\r\n\r\n")?;
    let mut lines = head.lines();
    let status = lines
        .next()?
        .split_whitespace()
        .nth(1)?
        .parse::<u16>()
        .ok()?;
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.to_ascii_lowercase(), value.trim().to_string()))
        .collect();
    Some(TestResponse {
        status,
        headers,
        body: serde_json::from_str(body).ok()?,
    })
}

async fn get_json(addr: &str, path: &str) -> Option<Value> {
    get_response(addr, path).await.map(|response| response.body)
}

async fn wait_for_bars(addr: &str, path: &str, minimum: usize) -> Vec<Value> {
    for _ in 0..200 {
        if let Some(Value::Array(bars)) = get_json(addr, path).await
            && bars.len() >= minimum
            && bars
                .iter()
                .any(|bar| bar[8].as_u64().is_some_and(|trades| trades > 0))
        {
            return bars;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no historical bars appeared at {path}");
}

#[tokio::test]
async fn stores_and_serves_exact_klines_from_tdengine() {
    let Ok(url) = std::env::var("TDENGINE_URL") else {
        eprintln!("TDENGINE_URL unset; skipping TDengine integration test");
        return;
    };
    let _ = tracing_subscriber::fmt::try_init();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let database = format!("mdhist_{}_{}", std::process::id(), nanos % 1_000_000_000);

    let spec = SymbolSpec {
        symbol: "eurusd".to_string(),
        symbol_id: 0,
        base_asset: "EUR".to_string(),
        quote_asset: "USD".to_string(),
    };
    let mut config = Config::for_test("127.0.0.1:0");
    config.history.enabled = true;
    config.history.url = url;
    config.history.database = database.clone();
    config.history.auto_create = true;
    config.history.keep_days = 365;
    config.history.replica = 1;
    config.history.vgroups = 1;
    config.history.seal_lag_ms = 1_500;
    let dir = spool_dir();
    config.history.spool_dir = dir.clone();
    config.symbols = vec![spec.clone()];

    let store = HistoryStore::new(&config.history).unwrap();
    let _ = store.drop_database().await;
    let (source_tx, source) = ready_source(32);
    let service = start(config.clone(), vec![(spec, source)]).await.unwrap();
    let addr = service.addr.clone();

    // Use a recent 30-minute boundary: it is also a 5m and 1m boundary, so
    // one trade set exercises the whole 1s → 1m → 5m → 30m chain.
    let base_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
        / 1_800_000
        * 1_800_000;
    source_tx
        .send(Ok(trade(
            1,
            base_ms,
            "1.000000000000000001",
            "0.100000000000000002",
        )))
        .await
        .unwrap();
    source_tx
        .send(Ok(trade(
            2,
            base_ms + 500,
            "1.200000000000000003",
            "0.300000000000000004",
        )))
        .await
        .unwrap();
    source_tx
        .send(Ok(trade(
            3,
            base_ms + 1_000,
            "0.999999999999999999",
            "0.500000000000000005",
        )))
        .await
        .unwrap();

    let path = format!("/klines?symbol=eurusd&interval=1s&startTime={base_ms}&limit=4");
    let bars = wait_for_bars(&addr, &path, 3).await;
    assert_eq!(bars[0][0], base_ms);
    assert_eq!(bars[0][1], "1.000000000000000001");
    assert_eq!(bars[0][4], "1.200000000000000003");
    assert_eq!(bars[0][5], "0.400000000000000006");
    assert_eq!(bars[0][8], 2);
    assert_eq!(bars[1][0], base_ms + 1_000);
    assert_eq!(bars[1][1], "0.999999999999999999");

    let minute_path = format!("/klines?symbol=eurusd&interval=1m&startTime={base_ms}&limit=1");
    let minutes = wait_for_bars(&addr, &minute_path, 1).await;
    assert_eq!(minutes[0][1], "1.000000000000000001");
    assert_eq!(minutes[0][4], "0.999999999999999999");
    assert_eq!(minutes[0][5], "0.900000000000000011");
    assert_eq!(minutes[0][8], 3);

    // 5-minute rows are materialized by the writer; 30m is rolled up from
    // them when bars_5m has data (and from bars_1m on older deployments).
    let five_path = format!("/klines?symbol=eurusd&interval=5m&startTime={base_ms}&limit=1");
    let fives = wait_for_bars(&addr, &five_path, 1).await;
    assert_eq!(fives[0][0], base_ms);
    assert_eq!(fives[0][1], "1.000000000000000001");
    assert_eq!(fives[0][4], "0.999999999999999999");
    assert_eq!(fives[0][5], "0.900000000000000011");
    assert_eq!(fives[0][8], 3);

    let thirty_path = format!("/klines?symbol=eurusd&interval=30m&startTime={base_ms}&limit=1");
    let thirties = wait_for_bars(&addr, &thirty_path, 1).await;
    assert_eq!(thirties[0][0], base_ms);
    assert_eq!(thirties[0][1], "1.000000000000000001");
    assert_eq!(thirties[0][2], "1.200000000000000003");
    assert_eq!(thirties[0][3], "0.999999999999999999");
    assert_eq!(thirties[0][4], "0.999999999999999999");
    assert_eq!(thirties[0][5], "0.900000000000000011");
    assert_eq!(thirties[0][8], 3);
    // The current 30m window cannot be final even when its 5m children are.
    assert_eq!(thirties[0][11], "0");

    // Native provenance comes from one child row per extreme, not from
    // independently aggregating the log index and ordinal.
    let bars_path = format!(
        "/bars?symbol=eurusd&interval=30m&startTimeUs={}&limit=1",
        base_ms * 1_000
    );
    let native = get_json(&addr, &bars_path).await.unwrap();
    let native = native.as_array().unwrap();
    assert_eq!(1, native.len());
    assert_eq!(native[0]["f"], serde_json::json!([2, 0]));
    assert_eq!(native[0]["L"], serde_json::json!([4, 0]));

    service.shutdown().await;
    store.drop_database().await.expect("drop test database");
    let _ = std::fs::remove_dir_all(dir);
}

fn history_snapshot(symbol_id: u32) -> MarketMessage {
    MarketMessage {
        stream: STREAM_DEPTH_SNAPSHOT,
        flags: flags::RESET,
        market_seq: 0,
        sub_seq: 0,
        log_index: 0,
        ordinal: 0,
        epoch: 1,
        leader_id: 1,
        ts_ms: 1,
        symbol_id,
        body: MessageBody::DepthSnapshot(DepthSnapshotRecord {
            bids: Vec::new(),
            asks: Vec::new(),
        }),
    }
}

fn ready_source_for(
    symbol_id: u32,
    capacity: usize,
) -> (tokio::sync::mpsc::Sender<Item>, BoxedSource) {
    let (tx, source) = channel_source(capacity);
    let snapshot = futures_util::stream::iter([Ok(history_snapshot(symbol_id))]);
    (tx, Box::new(snapshot.chain(source)))
}

fn ready_source(capacity: usize) -> (tokio::sync::mpsc::Sender<Item>, BoxedSource) {
    ready_source_for(0, capacity)
}

fn history_trade(seq: u64, ts_ms: u64, price: &str, volume: &str) -> HistoryTrade {
    HistoryTrade {
        symbol: "eurusd".to_string(),
        symbol_id: 0,
        ts_ms,
        price: decimal::parse(price).unwrap(),
        volume: decimal::parse(volume).unwrap(),
        quote_volume: decimal::parse(price).unwrap(),
        taker_buy: true,
        log_index: seq,
        ordinal: 0,
        market_seq: seq,
    }
}

fn watermark_message(ts_ms: u64) -> MarketMessage {
    MarketMessage {
        stream: STREAM_STATUS,
        flags: 0,
        market_seq: 1,
        sub_seq: 0,
        log_index: 1,
        ordinal: 0,
        epoch: 1,
        leader_id: 1,
        ts_ms,
        symbol_id: 0,
        body: MessageBody::Status(StatusRecord {
            last_log_index: 1,
            last_ordinal: 0,
            last_market_seq: 1,
            last_sub_seq: 0,
            applied_index: 1,
            book_sequence: 1,
            pending_stops: 0,
        }),
    }
}

fn heartbeat_message(ts_ms: u64) -> MarketMessage {
    let mut message = watermark_message(ts_ms);
    message.sub_seq = HEARTBEAT_SUB_SEQ;
    message
}

fn gap_message(ts_ms: u64) -> MarketMessage {
    let mut message = watermark_message(ts_ms);
    message.flags = flags::GAP;
    message.sub_seq = GAP_SUB_SEQ;
    message
}

fn trade_message(trade: HistoryTrade) -> MarketMessage {
    MarketMessage {
        stream: STREAM_TRADE,
        flags: 0,
        market_seq: trade.market_seq,
        sub_seq: 0,
        log_index: trade.log_index,
        ordinal: trade.ordinal,
        epoch: 1,
        leader_id: 1,
        ts_ms: trade.ts_ms,
        symbol_id: 0,
        body: MessageBody::Trade(vec![TradeRecord {
            log_index: trade.log_index,
            ordinal: trade.ordinal,
            ts_ms: trade.ts_ms,
            price: trade.price,
            volume: trade.volume,
            quote_volume: trade.quote_volume,
            taker_fee: Fixed::ZERO,
            taker_fee_asset: Some(FeeAsset::Quote),
            maker_fee: Fixed::ZERO,
            maker_fee_asset: Some(FeeAsset::Quote),
            error: MatchErrors::NONE,
            taker_side: OrderSide::Buy,
            taker_sequence: trade.market_seq,
            maker_sequence: 0,
        }]),
    }
}

#[derive(Clone)]
struct MockHistoryState {
    bars: BTreeMap<(u64, String, u64), BarRow>,
    state: Option<BarState>,
    state_ts: u64,
    state_deletes: u64,
    statements: Vec<String>,
    gaps: Vec<(u64, u64, bool)>,
    gap_intervals: Vec<Option<u64>>,
    gap_ts: Vec<u64>,
    gap_deletes: u64,
    keep_days: u64,
}

impl Default for MockHistoryState {
    fn default() -> Self {
        Self {
            bars: BTreeMap::new(),
            state: None,
            state_ts: 0,
            state_deletes: 0,
            statements: Vec::new(),
            gaps: Vec::new(),
            gap_intervals: Vec::new(),
            gap_ts: Vec::new(),
            gap_deletes: 0,
            keep_days: 3650,
        }
    }
}

impl MockHistoryState {
    fn push_gap(&mut self, start: u64, end: u64, open: bool, interval: Option<u64>, ts: u64) {
        self.gaps.push((start, end, open));
        self.gap_intervals.push(interval);
        self.gap_ts.push(ts);
    }

    fn gap_ts_at(&self, index: usize) -> u64 {
        self.gap_ts.get(index).copied().unwrap_or(0)
    }

    fn gap_interval_at(&self, index: usize) -> Option<u64> {
        self.gap_intervals.get(index).copied().flatten()
    }
}

struct MockHistory {
    url: String,
    state: Arc<Mutex<MockHistoryState>>,
    fail_minute: Arc<AtomicBool>,
    fail_all: Arc<AtomicBool>,
    fail_memory: Arc<AtomicBool>,
    fail_range_probe: Arc<AtomicBool>,
    delay_ms: Arc<AtomicU64>,
    handle: tokio::task::JoinHandle<()>,
}

impl MockHistory {
    async fn start(seed: &[(u64, BarRow)]) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(MockHistoryState::default()));
        for (interval, row) in seed {
            state
                .lock()
                .unwrap()
                .bars
                .insert((*interval, "eurusd".to_string(), row.ts_us), row.clone());
        }
        let fail_minute = Arc::new(AtomicBool::new(false));
        let fail_all = Arc::new(AtomicBool::new(false));
        let fail_memory = Arc::new(AtomicBool::new(false));
        let fail_range_probe = Arc::new(AtomicBool::new(false));
        let delay_ms = Arc::new(AtomicU64::new(0));
        let task_state = state.clone();
        let task_fail = fail_minute.clone();
        let task_fail_all = fail_all.clone();
        let task_fail_memory = fail_memory.clone();
        let task_fail_range_probe = fail_range_probe.clone();
        let task_delay = delay_ms.clone();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let state = task_state.clone();
                let fail_minute = task_fail.clone();
                let fail_all = task_fail_all.clone();
                let fail_memory = task_fail_memory.clone();
                let fail_range_probe = task_fail_range_probe.clone();
                let delay_ms = task_delay.clone();
                tokio::spawn(async move {
                    use tokio::io::AsyncReadExt;
                    use tokio::io::AsyncWriteExt;

                    let mut buffer = Vec::new();
                    let mut chunk = [0_u8; 16_384];
                    let header_end = loop {
                        let Ok(size) = stream.read(&mut chunk).await else {
                            return;
                        };
                        if size == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..size]);
                        if let Some(position) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                            break position + 4;
                        }
                    };
                    let header = String::from_utf8_lossy(&buffer[..header_end]).to_string();
                    let length = header.lines().find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    });
                    let Some(length) = length else {
                        return;
                    };
                    while buffer.len() < header_end + length {
                        let Ok(size) = stream.read(&mut chunk).await else {
                            return;
                        };
                        if size == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..size]);
                    }
                    let sql = String::from_utf8_lossy(&buffer[header_end..header_end + length])
                        .to_string();
                    let delay = delay_ms.load(Ordering::SeqCst);
                    if delay > 0 {
                        tokio::time::sleep(Duration::from_millis(delay)).await;
                    }
                    let range_probe = (sql.starts_with("SELECT 1 FROM bars_")
                        && sql.contains("ts >= "))
                        || (sql.starts_with("SELECT ts, CAST(")
                            && sql.contains("ORDER BY seq DESC")
                            && sql.contains("LIMIT 1"));
                    let body = {
                        let mut guard = state.lock().unwrap();
                        guard.statements.push(sql.clone());
                        let response = if fail_all.load(Ordering::SeqCst) {
                            serde_json::json!({"code": 1, "desc": "injected query failure", "data": []})
                        } else if fail_memory.load(Ordering::SeqCst) {
                            serde_json::json!({"code": 1850, "desc": "Query memory exhausted", "data": []})
                        } else if range_probe && fail_range_probe.load(Ordering::SeqCst) {
                            serde_json::json!({"code": 1, "desc": "injected range probe failure", "data": []})
                        } else if sql.starts_with("INSERT INTO bars_1m_")
                            && fail_minute.load(Ordering::SeqCst)
                        {
                            serde_json::json!({"code": 1, "desc": "injected 1m failure", "data": []})
                        } else {
                            mock_sql_response(&sql, &mut guard)
                        };
                        response.to_string()
                    };
                    let _ = stream
                        .write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            )
                            .as_bytes(),
                        )
                        .await;
                });
            }
        });
        Self {
            url,
            state,
            fail_minute,
            fail_all,
            fail_memory,
            fail_range_probe,
            delay_ms,
            handle,
        }
    }

    fn snapshot(&self) -> MockHistoryState {
        self.state.lock().unwrap().clone()
    }

    async fn wait_for(&self, predicate: impl Fn(&MockHistoryState) -> bool) -> MockHistoryState {
        for _ in 0..300 {
            let snapshot = self.snapshot();
            if predicate(&snapshot) {
                return snapshot;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!(
            "mock history condition not reached; statements: {:#?}",
            self.snapshot().statements
        );
    }
}

impl Drop for MockHistory {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

fn mock_describe(table: &str) -> serde_json::Value {
    let bars = [
        ("ts", "TIMESTAMP"),
        ("open", "DECIMAL(38, 18)"),
        ("high", "DECIMAL(38, 18)"),
        ("low", "DECIMAL(38, 18)"),
        ("close", "DECIMAL(38, 18)"),
        ("volume", "DECIMAL(38, 18)"),
        ("quote_volume", "DECIMAL(38, 18)"),
        ("taker_base", "DECIMAL(38, 18)"),
        ("taker_quote", "DECIMAL(38, 18)"),
        ("trades", "BIGINT UNSIGNED"),
        ("last_ts", "TIMESTAMP"),
        ("first_log", "BIGINT"),
        ("first_ord", "INT"),
        ("last_log", "BIGINT"),
        ("last_ord", "INT"),
        ("rev", "INT"),
        ("source", "TINYINT"),
        ("sealed", "BOOL"),
        ("seq", "BIGINT"),
    ];
    let state = [
        ("ts", "TIMESTAMP"),
        ("sealed_through", "TIMESTAMP"),
        ("first_ts", "TIMESTAMP"),
        ("revision", "BIGINT"),
        ("repair_floor_seq", "BIGINT"),
        ("last_log", "BIGINT"),
        ("last_ord", "INT"),
        ("writer_epoch", "VARCHAR(64)"),
        ("fence", "BIGINT"),
    ];
    let gaps = [
        ("ts", "TIMESTAMP"),
        ("gap_start", "TIMESTAMP"),
        ("gap_end", "TIMESTAMP"),
        ("open", "BOOL"),
        ("i", "VARCHAR(16)"),
        ("reason", "TINYINT"),
        ("detail", "VARCHAR(256)"),
    ];
    let revisions = [
        ("ts", "TIMESTAMP"),
        ("i", "VARCHAR(16)"),
        ("open_ts", "TIMESTAMP"),
        ("rev", "INT"),
        ("old_json", "VARCHAR(16384)"),
        ("new_json", "VARCHAR(16384)"),
        ("source", "VARCHAR(16)"),
    ];
    let imports = [
        ("ts", "TIMESTAMP"),
        ("file_name", "VARCHAR(256)"),
        ("sha256", "VARCHAR(64)"),
        ("row_count", "BIGINT"),
        ("status", "VARCHAR(32)"),
    ];
    let meta = [
        ("ts", "TIMESTAMP"),
        ("schema_version", "INT"),
        ("created_at", "TIMESTAMP"),
        ("note", "VARCHAR(256)"),
    ];
    let columns: Vec<(&str, &str)> = if table.starts_with("bars_") {
        bars.to_vec()
    } else if table.starts_with("bar_state") {
        state.to_vec()
    } else if table.starts_with("bar_gaps") {
        gaps.to_vec()
    } else if table.starts_with("bar_revisions") {
        revisions.to_vec()
    } else if table.starts_with("bar_imports") {
        imports.to_vec()
    } else if table == "bar_meta" {
        meta.to_vec()
    } else {
        return serde_json::json!([]);
    };
    let mut rows: Vec<serde_json::Value> = columns
        .into_iter()
        .map(|(name, kind)| serde_json::json!([name, kind, 8, ""]))
        .collect();
    if table != "bar_meta" {
        rows.push(serde_json::json!(["symbol", "VARCHAR(32)", 32, "TAG"]));
    }
    serde_json::json!(rows)
}

struct MockLease {
    url: String,
    state: Arc<Mutex<HashMap<String, Value>>>,
    fail: Arc<AtomicBool>,
    failed_requests: Arc<AtomicU64>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for MockLease {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn mock_lease_api() -> MockLease {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let state: Arc<Mutex<HashMap<String, Value>>> = Arc::new(Mutex::new(HashMap::new()));
    let fail = Arc::new(AtomicBool::new(false));
    let failed_requests = Arc::new(AtomicU64::new(0));
    let task_state = state.clone();
    let task_fail = fail.clone();
    let task_failed = failed_requests.clone();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let state = task_state.clone();
            let fail = task_fail.clone();
            let failed_requests = task_failed.clone();
            tokio::spawn(async move {
                mock_lease_request(stream, state, fail, failed_requests).await;
            });
        }
    });
    MockLease {
        url,
        state,
        fail,
        failed_requests,
        handle,
    }
}

async fn mock_lease_request(
    mut stream: tokio::net::TcpStream,
    state: Arc<Mutex<HashMap<String, Value>>>,
    fail: Arc<AtomicBool>,
    failed_requests: Arc<AtomicU64>,
) {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 8_192];
    let header_end = loop {
        let Ok(size) = stream.read(&mut chunk).await else {
            return;
        };
        if size == 0 {
            return;
        }
        buffer.extend_from_slice(&chunk[..size]);
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break position + 4;
        }
    };
    let header = String::from_utf8_lossy(&buffer[..header_end]).to_string();
    let length = header.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse::<usize>().ok())
            .flatten()
    });
    let length = length.unwrap_or(0);
    while buffer.len() < header_end + length {
        let Ok(size) = stream.read(&mut chunk).await else {
            return;
        };
        if size == 0 {
            return;
        }
        buffer.extend_from_slice(&chunk[..size]);
    }
    let request = header.lines().next().unwrap_or_default();
    let mut parts = request.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let path = parts.next().unwrap_or("/").to_string();
    let (status, body) = if fail.load(Ordering::SeqCst) {
        failed_requests.fetch_add(1, Ordering::SeqCst);
        (
            "503 Service Unavailable",
            "{\"code\":503,\"message\":\"injected lease failure\"}".to_string(),
        )
    } else if method == "GET" {
        match state.lock().unwrap().get(&path).cloned() {
            Some(value) => ("200 OK", value.to_string()),
            None => ("404 Not Found", "{}".to_string()),
        }
    } else if method == "POST" || method == "PUT" {
        let mut value: Value = serde_json::from_slice(&buffer[header_end..]).unwrap_or_default();
        let target = if method == "POST" && path.ends_with("/leases") {
            format!(
                "{path}/{}",
                value["metadata"]["name"].as_str().unwrap_or_default()
            )
        } else {
            path
        };
        let version = state
            .lock()
            .unwrap()
            .get(&target)
            .and_then(|value| value["metadata"]["resourceVersion"].as_str())
            .unwrap_or("0")
            .parse::<u64>()
            .unwrap_or(0)
            + 1;
        value["metadata"]["resourceVersion"] = Value::String(version.to_string());
        state.lock().unwrap().insert(target, value.clone());
        ("200 OK", value.to_string())
    } else {
        ("405 Method Not Allowed", "{}".to_string())
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
}

fn lease_holder(state: &Arc<Mutex<HashMap<String, Value>>>, name: &str) -> Option<String> {
    let path = format!("/apis/coordination.k8s.io/v1/namespaces/test/leases/{name}");
    state
        .lock()
        .unwrap()
        .get(&path)
        .and_then(|value| value["spec"]["holderIdentity"].as_str())
        .map(str::to_string)
}

async fn wait_lease_holder(state: &Arc<Mutex<HashMap<String, Value>>>, name: &str, expected: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if lease_holder(state, name).as_deref() == Some(expected) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "lease {name} never moved to {expected}: {:?}",
            lease_holder(state, name)
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn configure_history_lease(config: &mut Config, lease: &MockLease, identity: &str) {
    config.history.lease_name_prefix = Some("history".to_string());
    config.history.lease_namespace = "test".to_string();
    config.history.lease_identity = identity.to_string();
    config.history.lease_endpoint = Some(lease.url.clone());
    config.history.lease_ttl_secs = 10;
    config.history.lease_renew_ms = 1_000;
}

fn mock_sql_response(sql: &str, state: &mut MockHistoryState) -> serde_json::Value {
    let data = if sql == "SELECT SERVER_VERSION()" {
        serde_json::json!([["mock"]])
    } else if sql.starts_with("SELECT name, `precision`") {
        serde_json::json!([[
            "mock_bars",
            "us",
            state.keep_days.to_string(),
            1,
            1,
            "last_row"
        ]])
    } else if sql.contains("information_schema.ins_tables") {
        serde_json::json!([["bar_state_eurusd"]])
    } else if sql.contains("information_schema.ins_databases") {
        serde_json::json!([[state.keep_days.to_string()]])
    } else if sql.starts_with("SELECT schema_version FROM bar_meta") {
        serde_json::json!([[1]])
    } else if sql.starts_with("DESCRIBE ") {
        let table = sql.trim_start_matches("DESCRIBE ").trim();
        mock_describe(table)
    } else if sql.starts_with("SELECT ts, sealed_through") {
        state.state.as_ref().map_or_else(
            || serde_json::json!([]),
            |value| {
                serde_json::json!([[
                    state.state_ts,
                    value.sealed_through_us,
                    value.first_ts_us,
                    value.revision,
                    value.repair_floor_seq,
                    value.last_log,
                    value.last_ord,
                    value.writer_epoch,
                    value.fence
                ]])
            },
        )
    } else if sql.starts_with("SELECT ts FROM bar_state_") {
        if state.state.is_some() {
            serde_json::json!([[state.state_ts]])
        } else {
            serde_json::json!([])
        }
    } else if sql.starts_with("DELETE FROM bar_state_") {
        let cutoff = sql
            .split_once("WHERE ts < ")
            .and_then(|(_, rest)| rest.trim().parse::<u64>().ok())
            .unwrap_or(u64::MAX);
        if state.state.is_some() && state.state_ts < cutoff {
            state.state = None;
            state.state_ts = 0;
        }
        state.state_deletes += 1;
        serde_json::json!([])
    } else if sql.starts_with("INSERT INTO bar_state_") {
        let values = tuple_values(sql.split_once(" VALUES ").unwrap().1);
        state.state_ts = values[0].parse().unwrap();
        state.state = Some(BarState {
            sealed_through_us: values[1].parse().unwrap(),
            first_ts_us: values[2].parse().unwrap(),
            revision: values[3].parse().unwrap(),
            repair_floor_seq: values[4].parse().unwrap(),
            last_log: values[5].parse().unwrap(),
            last_ord: values[6].parse().unwrap(),
            writer_epoch: values[7].trim_matches('\'').to_string(),
            fence: values.get(8).map_or(0, |value| value.parse().unwrap()),
        });
        serde_json::json!([])
    } else if sql.starts_with("INSERT INTO bars_") {
        let (table, values) = sql.split_once(" VALUES ").unwrap();
        let table = table.strip_prefix("INSERT INTO ").unwrap();
        let (interval, symbol) = bar_table(table);
        for tuple in tuples(values) {
            let row = parse_bar_tuple(&tuple);
            state
                .bars
                .insert((interval, symbol.to_string(), row.ts_us), row);
        }
        serde_json::json!([])
    } else if sql.starts_with("INSERT INTO bar_gaps_") {
        let values = tuple_values(sql.split_once(" VALUES ").unwrap().1);
        let ts = values[0].parse().unwrap();
        let start = values[1].parse().unwrap();
        let end = values[2].parse().unwrap();
        let interval = match values.get(4).copied() {
            None | Some("NULL") => None,
            Some(label) => Some(match label.trim_matches('\'') {
                "1s" => SEC_MS,
                "1m" => MIN_MS,
                "5m" => FIVE_MIN_MS,
                other => panic!("unexpected gap interval {other}"),
            }),
        };
        if state.gap_ts.len() < state.gaps.len() {
            state.gap_ts.resize(state.gaps.len(), 0);
        }
        if state.gap_intervals.len() < state.gaps.len() {
            state.gap_intervals.resize(state.gaps.len(), None);
        }
        state.push_gap(
            start,
            end,
            values[3] == "true" || values[3] == "1",
            interval,
            ts,
        );
        serde_json::json!([])
    } else if sql.starts_with("DELETE FROM bar_gaps_") {
        let cutoff = sql
            .split_once("WHERE ts < ")
            .and_then(|(_, rest)| rest.trim().parse::<u64>().ok())
            .unwrap_or(u64::MAX);
        let mut gaps = Vec::new();
        let mut intervals = Vec::new();
        let mut timestamps = Vec::new();
        for index in 0..state.gaps.len() {
            let ts = state.gap_ts_at(index);
            if ts < cutoff {
                continue;
            }
            gaps.push(state.gaps[index]);
            intervals.push(state.gap_interval_at(index));
            timestamps.push(ts);
        }
        state.gaps = gaps;
        state.gap_intervals = intervals;
        state.gap_ts = timestamps;
        state.gap_deletes += 1;
        serde_json::json!([])
    } else if sql.starts_with("SELECT ts, gap_start, gap_end, open") {
        let limit = sql
            .split_once("LIMIT ")
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(usize::MAX);
        let ts_before = sql
            .split_once("ts < ")
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .and_then(|value| value.parse::<u64>().ok());
        let end_after = sql
            .split_once("gap_end > ")
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .and_then(|value| value.parse::<u64>().ok());
        let start_before = sql
            .split_once("gap_start < ")
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .and_then(|value| value.parse::<u64>().ok());
        let mut indices: Vec<(u64, usize)> = (0..state.gaps.len())
            .filter(|index| {
                let ts = state.gap_ts_at(*index);
                let (start, end, _) = state.gaps[*index];
                ts_before.is_none_or(|before| ts < before)
                    && end_after.is_none_or(|after| end > after)
                    && start_before.is_none_or(|before| start < before)
            })
            .map(|index| (state.gap_ts_at(index), index))
            .collect();
        indices.sort_by(|a, b| b.cmp(a));
        serde_json::json!(
            indices
                .into_iter()
                .take(limit)
                .map(|(ts, index)| {
                    let (start, end, open) = state.gaps[index];
                    let interval =
                        state
                            .gap_interval_at(index)
                            .map_or(serde_json::Value::Null, |interval| {
                                serde_json::json!(match interval {
                                    SEC_MS => "1s",
                                    MIN_MS => "1m",
                                    FIVE_MIN_MS => "5m",
                                    other => panic!("unexpected gap interval {other}"),
                                })
                            });
                    serde_json::json!([ts, start, end, open, interval, 0, ""])
                })
                .collect::<Vec<_>>()
        )
    } else if sql.contains("COUNT(*)") && sql.contains("FROM bar_revisions_") {
        serde_json::json!([[0]])
    } else if sql.starts_with("SELECT ts, last_log, last_ord, last_ts") {
        let symbol = selected_bar_table(sql).1;
        let mut rows: Vec<_> = state
            .bars
            .iter()
            .filter(|((interval, name, _), _)| *interval == SEC_MS && name.as_str() == symbol)
            .map(|(_, row)| row)
            .collect();
        rows.sort_by_key(|row| row.ts_us);
        serde_json::json!(
            rows.into_iter()
                .next()
                .map(|row| {
                    serde_json::json!([row.ts_us, row.last_log, row.last_ord, row.last_ts_us])
                })
                .into_iter()
                .collect::<Vec<_>>()
        )
    } else if sql.starts_with("SELECT MAX(seq) FROM bars_") {
        let (interval, symbol) = selected_bar_table(sql);
        let before = sql
            .split_once("ts <= ")
            .or_else(|| sql.split_once("ts < "))
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(u64::MAX);
        let floor = state
            .bars
            .iter()
            .filter(|((candidate_interval, name, ts), _)| {
                *candidate_interval == interval && name.as_str() == symbol && *ts <= before
            })
            .map(|(_, row)| row.seq)
            .max();
        floor.map_or_else(
            || serde_json::json!([[serde_json::Value::Null]]),
            |floor| serde_json::json!([[floor]]),
        )
    } else if sql.starts_with("SELECT ts FROM bars_") {
        let (interval, symbol) = selected_bar_table(sql);
        let rows = state
            .bars
            .keys()
            .filter(|(candidate_interval, name, _)| {
                *candidate_interval == interval && name.as_str() == symbol
            })
            .map(|(_, _, ts)| *ts);
        let ts = if sql.contains("ORDER BY ts ASC") {
            rows.min()
        } else {
            rows.max()
        };
        ts.map_or_else(|| serde_json::json!([]), |ts| serde_json::json!([[ts]]))
    } else if sql.starts_with("SELECT 1 FROM bars_") {
        let (interval, symbol) = selected_bar_table(sql);
        let (from, to) = if sql.contains("ts >= ") {
            selected_range(sql)
        } else {
            (0, u64::MAX)
        };
        let exists = state.bars.keys().any(|(candidate_interval, name, ts)| {
            *candidate_interval == interval && name.as_str() == symbol && *ts >= from && *ts < to
        });
        serde_json::json!(if exists {
            vec![serde_json::json!([1])]
        } else {
            Vec::new()
        })
    } else if sql.starts_with("SELECT CAST(close AS VARCHAR)") {
        let (interval, symbol) = selected_bar_table(sql);
        let before = sql
            .split_once("ts < ")
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(u64::MAX);
        state
            .bars
            .iter()
            .filter(|((candidate_interval, name, ts), _)| {
                *candidate_interval == interval && name.as_str() == symbol && *ts < before
            })
            .max_by_key(|((_, _, ts), _)| *ts)
            .map(|((_, _, _), row)| serde_json::json!([[decimal::to_wire(row.close)]]))
            .unwrap_or_else(|| serde_json::json!([]))
    } else if sql.starts_with("SELECT ts, CAST(open AS VARCHAR)") {
        let (interval, symbol) = selected_bar_table(sql);
        let (from, to) = selected_range(sql);
        let mut rows: Vec<_> = state
            .bars
            .iter()
            .filter(|((candidate_interval, name, ts), _)| {
                *candidate_interval == interval
                    && name.as_str() == symbol
                    && *ts >= from
                    && *ts < to
            })
            .map(|(_, row)| row)
            .collect();
        rows.sort_by_key(|row| row.ts_us);
        let rows = if sql.contains("ORDER BY ts DESC LIMIT 1") {
            rows.pop().into_iter().collect()
        } else {
            rows
        };
        serde_json::json!(rows.into_iter().map(bar_values).collect::<Vec<_>>())
    } else {
        serde_json::json!([])
    };
    serde_json::json!({"code": 0, "desc": "Success", "data": data})
}

fn bar_table(table: &str) -> (u64, &str) {
    let (interval, symbol) = table
        .strip_prefix("bars_")
        .unwrap_or_else(|| panic!("not a bars table: {table}"))
        .split_once('_')
        .unwrap_or_else(|| panic!("missing interval/symbol in bars table: {table}"));
    let interval = match interval {
        "1s" => SEC_MS,
        "1m" => MIN_MS,
        "5m" => FIVE_MIN_MS,
        other => panic!("unexpected interval {other}"),
    };
    (interval, symbol)
}

fn selected_bar_table(sql: &str) -> (u64, &str) {
    let table = sql
        .split_once("FROM bars_")
        .unwrap()
        .1
        .split_whitespace()
        .next()
        .unwrap();
    let (interval, symbol) = table.split_once('_').unwrap();
    let interval = match interval {
        "1s" => SEC_MS,
        "1m" => MIN_MS,
        "5m" => FIVE_MIN_MS,
        other => panic!("unexpected interval {other}"),
    };
    (interval, symbol)
}

fn selected_range(sql: &str) -> (u64, u64) {
    let number = |needle: &str| {
        sql.split_once(needle)
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .and_then(|value| value.parse().ok())
            .unwrap_or(0)
    };
    let to = if sql.contains("ts < ") {
        number("ts < ")
    } else {
        u64::MAX
    };
    let from = if sql.contains("ts >= ") {
        number("ts >= ")
    } else if sql.contains("ts > ") {
        number("ts > ")
    } else {
        0
    };
    (from, to)
}

fn tuples(values: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut depth = 0_u32;
    let mut start = None;
    for (index, ch) in values.char_indices() {
        match ch {
            '(' => {
                if depth == 0 {
                    start = Some(index + 1);
                }
                depth += 1;
            }
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0
                    && let Some(start) = start.take()
                {
                    result.push(values[start..index].to_string());
                }
            }
            _ => {}
        }
    }
    result
}

fn tuple_values(tuple: &str) -> Vec<&str> {
    let tuple = tuple
        .trim()
        .strip_prefix('(')
        .unwrap_or(tuple)
        .strip_suffix(')')
        .unwrap_or(tuple);
    tuple.split(',').map(str::trim).collect()
}

fn parse_bar_tuple(tuple: &str) -> BarRow {
    let values = tuple_values(tuple);
    let optional_u64 = |index: usize| {
        let value = values[index];
        (value != "NULL").then(|| value.parse().unwrap())
    };
    let optional_u32 = |index: usize| {
        let value = values[index];
        (value != "NULL").then(|| value.parse().unwrap())
    };
    BarRow {
        ts_us: values[0].parse().unwrap(),
        open: decimal::parse(values[1]).unwrap(),
        high: decimal::parse(values[2]).unwrap(),
        low: decimal::parse(values[3]).unwrap(),
        close: decimal::parse(values[4]).unwrap(),
        volume: decimal::parse(values[5]).unwrap(),
        quote_volume: decimal::parse(values[6]).unwrap(),
        taker_base: decimal::parse(values[7]).unwrap(),
        taker_quote: decimal::parse(values[8]).unwrap(),
        trades: values[9].parse().unwrap(),
        last_ts_us: optional_u64(10),
        first_log: optional_u64(11),
        first_ord: optional_u32(12),
        last_log: optional_u64(13),
        last_ord: optional_u32(14),
        rev: values[15].parse().unwrap(),
        source: values[16].parse().unwrap(),
        sealed: values[17] == "true",
        seq: values[18].parse().unwrap(),
    }
}

fn bar_values(row: &BarRow) -> serde_json::Value {
    serde_json::json!([
        row.ts_us,
        decimal::to_wire(row.open),
        decimal::to_wire(row.high),
        decimal::to_wire(row.low),
        decimal::to_wire(row.close),
        decimal::to_wire(row.volume),
        decimal::to_wire(row.quote_volume),
        decimal::to_wire(row.taker_base),
        decimal::to_wire(row.taker_quote),
        row.trades,
        row.last_ts_us,
        row.first_log,
        row.first_ord,
        row.last_log,
        row.last_ord,
        row.rev,
        row.source,
        row.sealed,
        row.seq,
    ])
}

fn mock_config(mock: &MockHistory, spool_dir: String) -> Config {
    let spec = SymbolSpec {
        symbol: "eurusd".to_string(),
        symbol_id: 0,
        base_asset: "EUR".to_string(),
        quote_asset: "USD".to_string(),
    };
    let mut config = Config::for_test("127.0.0.1:0");
    config.history.enabled = true;
    config.history.url = mock.url.clone();
    config.history.database = "mock_bars".to_string();
    config.history.auto_create = true;
    config.history.batch_rows = 1;
    config.history.seal_lag_ms = 0;
    config.history.spool_dir = spool_dir;
    config.history.rest_tail_enabled = false;
    config.symbols = vec![spec.clone()];
    config
}

fn mock_spec() -> SymbolSpec {
    SymbolSpec {
        symbol: "eurusd".to_string(),
        symbol_id: 0,
        base_asset: "EUR".to_string(),
        quote_asset: "USD".to_string(),
    }
}

static SPOOL_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn spool_dir() -> String {
    let nonce = SPOOL_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir()
        .join(format!("md-history-{}-{nonce}", std::process::id()))
        .to_string_lossy()
        .into_owned()
}

#[derive(Default)]
struct DiscoveryFactory {
    senders: Mutex<HashMap<String, tokio::sync::mpsc::Sender<Item>>>,
}

impl DiscoveryFactory {
    fn sender(&self, symbol: &str) -> tokio::sync::mpsc::Sender<Item> {
        self.senders
            .lock()
            .expect("factory lock")
            .get(symbol)
            .cloned()
            .expect("no discovered source")
    }
}

impl DiscoverySourceFactory for DiscoveryFactory {
    fn create(
        &self,
        doc: RegistrationDoc,
    ) -> BoxFuture<'static, std::io::Result<DiscoveredSource>> {
        let (tx, frames): (tokio::sync::mpsc::Sender<Item>, BoxedSource) =
            ready_source_for(doc.symbol_id, 32);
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

fn discovery_registration(symbol: &str, symbol_id: u32) -> serde_json::Value {
    serde_json::json!({
        "schema": 1,
        "kind": "register",
        "registration_id": format!("reg-{symbol}"),
        "generation": 1,
        "cell": "test-cell",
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
            "wire_version": 7,
        },
        "heartbeat_ms": 1000,
    })
}

async fn wait_for_live_symbol_with_status(addr: &str, symbol: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(response) = get_response(addr, "/info").await
            && response.status == 200
            && response.body["symbols"]
                .as_array()
                .is_some_and(|symbols| symbols.iter().any(|entry| entry["symbol"] == symbol))
        {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            let status = get_response(addr, "/discovery/status").await;
            let health = get_response(addr, "/health").await;
            panic!(
                "symbol {symbol} never appeared in /info; discovery={status:?} health={health:?}"
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_for_live_symbol(addr: &str, symbol: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(response) = get_response(addr, "/info").await
            && response.status == 200
            && response.body["symbols"]
                .as_array()
                .is_some_and(|symbols| symbols.iter().any(|entry| entry["symbol"] == symbol))
        {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "symbol {symbol} never appeared in /info"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn assert_rollup_data(actual: &BarRow, expected: &BarRow) {
    assert_eq!(actual.ts_us, expected.ts_us);
    assert_eq!(actual.open, expected.open);
    assert_eq!(actual.high, expected.high);
    assert_eq!(actual.low, expected.low);
    assert_eq!(actual.close, expected.close);
    assert_eq!(actual.volume, expected.volume);
    assert_eq!(actual.quote_volume, expected.quote_volume);
    assert_eq!(actual.taker_base, expected.taker_base);
    assert_eq!(actual.taker_quote, expected.taker_quote);
    assert_eq!(actual.trades, expected.trades);
    assert_eq!(actual.last_ts_us, expected.last_ts_us);
    assert_eq!(actual.first_log, expected.first_log);
    assert_eq!(actual.first_ord, expected.first_ord);
    assert_eq!(actual.last_log, expected.last_log);
    assert_eq!(actual.last_ord, expected.last_ord);
    assert_eq!(actual.seq, expected.seq);
}

#[tokio::test]
async fn late_trade_redrives_exact_windows_and_audits_revisions() {
    let mock = MockHistory::start(&[]).await;
    let dir = spool_dir();
    let config = mock_config(&mock, dir.clone());
    let spec = mock_spec();
    let (source_tx, source) = ready_source(32);
    let service: RunningService = start(config, vec![(spec, source)]).await.unwrap();
    let base = 1_735_689_600_000;

    source_tx
        .send(Ok(trade_message(history_trade(
            1,
            base + 60_000,
            "1.000000000000000001",
            "0.100000000000000002",
        ))))
        .await
        .unwrap();
    source_tx
        .send(Ok(watermark_message(base + 300_000)))
        .await
        .unwrap();
    mock.wait_for(|state| {
        state
            .bars
            .get(&(FIVE_MIN_MS, "eurusd".to_string(), base * 1_000))
            .is_some_and(|row| row.sealed)
    })
    .await;

    source_tx
        .send(Ok(trade_message(history_trade(
            2,
            base + 1_000,
            "2.000000000000000003",
            "0.200000000000000004",
        ))))
        .await
        .unwrap();
    mock.wait_for(|state| {
        state
            .bars
            .get(&(FIVE_MIN_MS, "eurusd".to_string(), base * 1_000))
            .is_some_and(|row| row.trades == 2 && row.rev == 1)
    })
    .await;

    source_tx
        .send(Ok(trade_message(history_trade(
            3,
            base + 61_000,
            "3.000000000000000005",
            "0.300000000000000006",
        ))))
        .await
        .unwrap();
    // The writer flushes each interval's pending key independently on a tick,
    // so wait for the 1s children and the revision audits as well as the
    // rolled-up rows; otherwise the snapshot can catch the 1m/5m upserts
    // before the 1s upsert in the same tick.
    let snapshot = mock
        .wait_for(|state| {
            state
                .bars
                .get(&(FIVE_MIN_MS, "eurusd".to_string(), base * 1_000))
                .is_some_and(|row| row.trades == 3 && row.rev == 2)
                && state
                    .bars
                    .get(&(MIN_MS, "eurusd".to_string(), base * 1_000))
                    .is_some_and(|row| row.trades == 1 && row.rev == 0)
                && state
                    .bars
                    .get(&(MIN_MS, "eurusd".to_string(), (base + 60_000) * 1_000))
                    .is_some_and(|row| row.trades == 2 && row.rev == 1)
                && [base + 1_000, base + 60_000, base + 61_000]
                    .into_iter()
                    .all(|ts_ms| {
                        state
                            .bars
                            .get(&(SEC_MS, "eurusd".to_string(), ts_ms * 1_000))
                            .is_some_and(|row| row.trades == 1 && row.rev == 0)
                    })
                && state
                    .statements
                    .iter()
                    .filter(|statement| statement.starts_with("INSERT INTO bar_revisions_"))
                    .count()
                    == 3
        })
        .await;

    let children: Vec<_> = snapshot
        .bars
        .iter()
        .filter(|((interval, _, _), _)| *interval == SEC_MS)
        .map(|(_, row)| row.clone())
        .collect();
    assert_eq!(children.len(), 3);
    let minutes = query::rollup_bars(&children, MIN_MS);
    let fives = query::rollup_bars(&children, FIVE_MIN_MS);
    for expected in minutes {
        let actual = snapshot
            .bars
            .get(&(MIN_MS, "eurusd".to_string(), expected.ts_us))
            .unwrap();
        assert_rollup_data(actual, &expected);
    }
    for expected in fives {
        let actual = snapshot
            .bars
            .get(&(FIVE_MIN_MS, "eurusd".to_string(), expected.ts_us))
            .unwrap();
        assert_rollup_data(actual, &expected);
    }
    let audits: Vec<_> = snapshot
        .statements
        .iter()
        .filter(|statement| statement.starts_with("INSERT INTO bar_revisions_"))
        .collect();
    assert_eq!(audits.len(), 3, "one 1m and two 5m revisions: {audits:#?}");
    assert!(audits.iter().any(|statement| {
        statement.contains("'5m'")
            && statement.contains("\"rev\":1")
            && statement.contains("\"trades\":1")
    }));
    assert!(audits.iter().any(|statement| {
        statement.contains("'5m'")
            && statement.contains("\"rev\":2")
            && statement.contains("\"trades\":2")
    }));

    // A duplicated feed frame is ignored by both the feed and writer cursors;
    // it must not create another revision or change the exact aggregate.
    source_tx
        .send(Ok(trade_message(history_trade(
            3,
            base + 61_000,
            "3.000000000000000005",
            "0.300000000000000006",
        ))))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let snapshot = mock.snapshot();
    assert_eq!(
        snapshot
            .statements
            .iter()
            .filter(|statement| statement.starts_with("INSERT INTO bar_revisions_"))
            .count(),
        audits.len()
    );

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn unavailable_late_inputs_leave_the_stored_row_unchanged() {
    let base = 1_735_689_600_000;
    let mut old = BarRow::new(base * 1_000);
    old.apply_trade(&history_trade(1, base + 100, "1", "1"));
    old.apply_trade(&history_trade(2, base + 200, "2", "2"));
    old.sealed = true;
    old.seq = 2;
    let mock = MockHistory::start(&[
        (SEC_MS, old.clone()),
        (MIN_MS, old.clone()),
        (FIVE_MIN_MS, old),
    ])
    .await;
    let dir = spool_dir();
    let config = mock_config(&mock, dir.clone());
    let (source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();

    source_tx
        .send(Ok(trade_message(history_trade(3, base + 300, "3", "3"))))
        .await
        .unwrap();
    let snapshot = mock
        .wait_for(|state| {
            state.gaps.iter().filter(|(_, _, open)| *open).count() >= 3
                && state
                    .state
                    .as_ref()
                    .is_some_and(|state| state.last_log == 2)
        })
        .await;
    for interval in [SEC_MS, MIN_MS, FIVE_MIN_MS] {
        let row = snapshot
            .bars
            .get(&(interval, "eurusd".to_string(), base * 1_000))
            .unwrap();
        assert_eq!(row.trades, 2);
        assert_eq!(row.close, fixed("2"));
        assert_eq!(row.rev, 0);
    }
    let mut scoped = snapshot.gap_intervals.clone();
    scoped.sort_unstable();
    assert_eq!(
        vec![Some(SEC_MS), Some(MIN_MS), Some(FIVE_MIN_MS)],
        scoped,
        "blocked windows must record their own interval"
    );
    assert!(
        !snapshot
            .statements
            .iter()
            .any(|statement| statement.starts_with("INSERT INTO bars_"))
    );
    assert!(
        !snapshot
            .statements
            .iter()
            .any(|statement| statement.starts_with("INSERT INTO bar_revisions_"))
    );

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn blocked_window_from_a_store_outage_is_retried_after_recovery() {
    let mock = MockHistory::start(&[]).await;
    let dir = spool_dir();
    let config = mock_config(&mock, dir.clone());
    let (source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    let base = 1_735_689_600_000;

    source_tx
        .send(Ok(trade_message(history_trade(1, base + 60_000, "1", "1"))))
        .await
        .unwrap();
    source_tx
        .send(Ok(watermark_message(base + 300_000)))
        .await
        .unwrap();
    mock.wait_for(|state| {
        state
            .bars
            .get(&(FIVE_MIN_MS, "eurusd".to_string(), base * 1_000))
            .is_some_and(|row| row.sealed && row.trades == 1)
    })
    .await;

    // A late trade arrives for the same 5m window while TDengine is failing:
    // the revision lookup fails and the affected windows stay blocked.
    let before = mock.snapshot().statements.len();
    mock.fail_all.store(true, Ordering::SeqCst);
    source_tx
        .send(Ok(trade_message(history_trade(2, base + 1_000, "2", "2"))))
        .await
        .unwrap();
    mock.wait_for(|state| {
        state.statements[before..].iter().any(|statement| {
            statement.starts_with("SELECT ts, CAST(") && statement.contains("WHERE ts >=")
        })
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Once the store recovers the writer retries the blocked windows from the
    // spool even though no later trade arrives for the symbol.
    mock.fail_all.store(false, Ordering::SeqCst);
    mock.wait_for(|state| {
        state
            .bars
            .get(&(FIVE_MIN_MS, "eurusd".to_string(), base * 1_000))
            .is_some_and(|row| row.trades == 2 && row.sealed && row.rev == 1)
            && state
                .bars
                .get(&(MIN_MS, "eurusd".to_string(), base * 1_000))
                .is_some_and(|row| row.trades == 1)
    })
    .await;
    let mut status = Value::Null;
    for _ in 0..200 {
        status = get_json(&service.addr, "/history/status").await.unwrap();
        if status["symbols"]["eurusd"]["writer"]["blocked_windows"] == 0
            && status["symbols"]["eurusd"]["writer"]["lagging"] == false
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        status["symbols"]["eurusd"]["writer"]["blocked_windows"], 0,
        "status: {status}"
    );
    assert_eq!(status["symbols"]["eurusd"]["writer"]["lagging"], false);
    assert_eq!(status["symbols"]["eurusd"]["authoritative_finality"], true);
    let metrics: Value = get_json(&service.addr, "/metrics").await.unwrap();
    assert!(
        metrics["history_recovered_windows"].as_u64().unwrap_or(0) >= 3,
        "metrics: {metrics}"
    );

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn startup_rewinds_state_cursor_to_actual_interval_rows() {
    let base = 1_735_689_600_000;
    let mut old = BarRow::new(base * 1_000);
    old.apply_trade(&history_trade(1, base, "1", "1"));
    old.sealed = true;
    old.seq = 1;
    let mock = MockHistory::start(&[(SEC_MS, old)]).await;
    mock.state.lock().unwrap().state = Some(BarState {
        sealed_through_us: base * 1_000,
        first_ts_us: base * 1_000,
        last_log: 5,
        ..BarState::default()
    });
    let dir = spool_dir();
    let config = mock_config(&mock, dir.clone());
    let (source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();

    // The 1m/5m tables are empty, so the conservative replay frontier is zero
    // even though bar_state claims log 5 and the 1s table only proves log 1.
    mock.wait_for(|state| {
        state
            .state
            .as_ref()
            .is_some_and(|state| state.last_log == 0)
    })
    .await;
    let status: Value = get_json(&service.addr, "/history/status").await.unwrap();
    assert_eq!(status["symbols"]["eurusd"]["lagging"], true);
    assert_eq!(status["symbols"]["eurusd"]["authoritative_finality"], false);

    // Log 2 would be incorrectly deduplicated by the stale state cursor. It is
    // in entirely new windows, so no late-input fallback is involved.
    let next_window = base + 300_000;
    source_tx
        .send(Ok(trade_message(history_trade(2, next_window, "2", "2"))))
        .await
        .unwrap();
    let snapshot = mock
        .wait_for(|state| {
            state
                .state
                .as_ref()
                .is_some_and(|state| state.last_log == 2)
                && [SEC_MS, MIN_MS, FIVE_MIN_MS].iter().all(|interval| {
                    state
                        .bars
                        .get(&(*interval, "eurusd".to_string(), next_window * 1_000))
                        .is_some_and(|row| row.trades == 1 && row.last_log == Some(2))
                })
        })
        .await;
    assert_eq!(snapshot.state.unwrap().last_log, 2);
    let status: Value = get_json(&service.addr, "/history/status").await.unwrap();
    assert_eq!(
        status["symbols"]["eurusd"]["writer"]["recovery_target_cursor"],
        serde_json::json!([5, 0])
    );
    assert_eq!(status["symbols"]["eurusd"]["lagging"], true);

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn failed_interval_does_not_advance_state_and_empty_spool_restart_replays() {
    let mock = MockHistory::start(&[]).await;
    mock.fail_minute.store(true, Ordering::SeqCst);
    let dir = spool_dir();
    let config = mock_config(&mock, dir.clone());
    let (source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    let base = 1_735_689_600_000;
    let message = trade_message(history_trade(
        1,
        base,
        "1.000000000000000001",
        "0.100000000000000002",
    ));

    source_tx.send(Ok(message.clone())).await.unwrap();
    let snapshot = mock
        .wait_for(|state| {
            state
                .state
                .as_ref()
                .is_some_and(|state| state.last_log == 0)
                && state
                    .bars
                    .contains_key(&(SEC_MS, "eurusd".to_string(), base * 1_000))
                && state
                    .bars
                    .contains_key(&(FIVE_MIN_MS, "eurusd".to_string(), base * 1_000))
        })
        .await;
    assert!(
        !snapshot
            .bars
            .contains_key(&(MIN_MS, "eurusd".to_string(), base * 1_000))
    );
    assert!(snapshot.state.as_ref().unwrap().sealed_through_us < base * 1_000);
    // A retryable write failure is writer lag, not lost input: it holds
    // finality but must not fabricate a durable gap.
    assert!(!snapshot.gaps.iter().any(|(_, _, open)| *open));
    let status: Value = get_json(&service.addr, "/history/status").await.unwrap();
    assert_eq!(status["symbols"]["eurusd"]["lagging"], true);
    assert_eq!(status["symbols"]["eurusd"]["authoritative_finality"], false);

    // Shutdown retries the pending 1m row once more while the mock still fails.
    service.shutdown().await;
    let snapshot = mock
        .wait_for(|state| {
            state
                .state
                .as_ref()
                .is_some_and(|state| state.last_log == 0)
        })
        .await;
    assert_eq!(snapshot.state.unwrap().last_log, 0);

    // Simulate a replacement pod with no local spool. The durable cursor is
    // still behind the trade, so a source replay is accepted rather than
    // deduplicated as already checkpointed.
    let _ = std::fs::remove_dir_all(&dir);
    mock.fail_minute.store(false, Ordering::SeqCst);
    let config = mock_config(&mock, dir.clone());
    let (source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    source_tx.send(Ok(message)).await.unwrap();
    let snapshot = mock
        .wait_for(|state| {
            state
                .state
                .as_ref()
                .is_some_and(|state| state.last_log == 1)
                && state
                    .bars
                    .get(&(MIN_MS, "eurusd".to_string(), base * 1_000))
                    .is_some_and(|row| row.trades == 1)
        })
        .await;
    assert_eq!(snapshot.state.unwrap().last_log, 1);
    let status: Value = get_json(&service.addr, "/history/status").await.unwrap();
    assert_eq!(status["symbols"]["eurusd"]["lagging"], false);
    assert_eq!(status["symbols"]["eurusd"]["authoritative_finality"], true);

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn heartbeat_and_wall_time_do_not_advance_event_time_finality() {
    let mock = MockHistory::start(&[]).await;
    let dir = spool_dir();
    let mut config = mock_config(&mock, dir.clone());
    config.history.seal_lag_ms = 500;
    config.heartbeat_timeout = Duration::from_millis(200);
    let (source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    let addr = service.addr.clone();
    let base = 1_735_689_600_000;

    source_tx
        .send(Ok(trade_message(history_trade(1, base, "1", "1"))))
        .await
        .unwrap();
    mock.wait_for(|state| {
        state
            .bars
            .contains_key(&(SEC_MS, "eurusd".to_string(), base * 1_000))
    })
    .await;

    // The source is quiet long enough for many writer ticks and for heartbeat
    // freshness to expire. Wall time is now far beyond this 2025 window.
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    let path = format!("/klines?symbol=eurusd&interval=1s&startTime={base}&limit=1");
    let response = get_response(&addr, &path).await.unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.body[0][11], "0");
    assert!(
        response
            .headers
            .get("x-bar-sealed-through")
            .and_then(|value| value.parse::<u64>().ok())
            .is_some_and(|value| value < base)
    );
    let native_path = format!(
        "/bars?symbol=eurusd&interval=1s&startTimeUs={}&endTimeUs={}",
        base * 1_000,
        base * 1_000
    );
    let native = get_response(&addr, &native_path).await.unwrap();
    assert_eq!(native.body[0]["x"], false);

    // A fresh heartbeat proves liveness only, even with a wall-clock-looking
    // timestamp far ahead of the tape.
    source_tx
        .send(Ok(heartbeat_message(base + 86_400_000)))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    let status: Value = get_json(&addr, "/history/status").await.unwrap();
    assert_eq!(status["symbols"]["eurusd"]["event_watermark_ms"], base);
    let response = get_response(&addr, &path).await.unwrap();
    assert_eq!(response.body[0][11], "0");

    // A deterministic status frame carries a newer replicated event time and
    // normal sealing resumes.
    source_tx
        .send(Ok(watermark_message(base + 2_000)))
        .await
        .unwrap();
    mock.wait_for(|state| {
        state
            .bars
            .get(&(SEC_MS, "eurusd".to_string(), base * 1_000))
            .is_some_and(|row| row.sealed)
            && state
                .state
                .as_ref()
                .is_some_and(|state| state.sealed_through_us >= (base + 1_500) * 1_000)
    })
    .await;
    let response = get_response(&addr, &path).await.unwrap();
    assert_eq!(response.body[0][11], "1");
    let native = get_response(&addr, &native_path).await.unwrap();
    assert_eq!(native.body[0]["x"], true);

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn substituted_middle_input_cannot_overwrite_a_sealed_window() {
    let base = 1_735_689_600_000;
    let original = [
        history_trade(1, base + 100, "1", "1"),
        history_trade(2, base + 200, "2", "1"),
        history_trade(5, base + 300, "3", "1"),
    ];
    let mut old = BarRow::new(base * 1_000);
    for trade in &original {
        old.apply_trade(trade);
    }
    old.sealed = true;
    let mock = MockHistory::start(&[
        (SEC_MS, old.clone()),
        (MIN_MS, old.clone()),
        (FIVE_MIN_MS, old),
    ])
    .await;
    mock.state.lock().unwrap().state = Some(BarState {
        sealed_through_us: (base + 1_000) * 1_000,
        first_ts_us: base * 1_000,
        last_log: 5,
        ..BarState::default()
    });

    let dir = spool_dir();
    {
        let mut spool = TradeSpool::open(&dir, 7, "seed").unwrap();
        // Same count and same first/last IDs as the stored row, but fill 2 is
        // replaced by fill 4 with a different price.
        for trade in [
            history_trade(1, base + 100, "1", "1"),
            history_trade(4, base + 200, "9", "1"),
            history_trade(5, base + 300, "3", "1"),
        ] {
            spool.append(&trade).unwrap();
        }
        spool.sync().unwrap();
    }
    let config = mock_config(&mock, dir.clone());
    let (source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    source_tx
        .send(Ok(trade_message(history_trade(6, base + 400, "4", "1"))))
        .await
        .unwrap();
    let snapshot = mock
        .wait_for(|state| {
            state.gaps.iter().filter(|(_, _, open)| *open).count() >= 3
                && state
                    .state
                    .as_ref()
                    .is_some_and(|state| state.last_log == 5)
        })
        .await;
    for interval in [SEC_MS, MIN_MS, FIVE_MIN_MS] {
        let row = snapshot
            .bars
            .get(&(interval, "eurusd".to_string(), base * 1_000))
            .unwrap();
        assert_eq!(row.trades, 3);
        assert_eq!(row.high, fixed("3"));
        assert_eq!(row.rev, 0);
    }
    assert!(
        !snapshot
            .statements
            .iter()
            .any(|statement| statement.starts_with("INSERT INTO bars_"))
    );
    let status: Value = get_json(&service.addr, "/history/status").await.unwrap();
    assert_eq!(status["symbols"]["eurusd"]["writer"]["blocked_windows"], 3);
    assert_eq!(status["symbols"]["eurusd"]["lagging"], true);

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn all_independent_blocked_windows_remain_protected() {
    let base = 1_735_689_600_000;
    let later = base + 300_000;
    let mut first = BarRow::new(base * 1_000);
    first.apply_trade(&history_trade(1, base + 100, "1", "1"));
    first.sealed = true;
    let mut second = BarRow::new(later * 1_000);
    second.apply_trade(&history_trade(2, later + 100, "2", "1"));
    second.sealed = true;
    let mock = MockHistory::start(&[
        (SEC_MS, first.clone()),
        (MIN_MS, first.clone()),
        (FIVE_MIN_MS, first),
        (SEC_MS, second.clone()),
        (MIN_MS, second.clone()),
        (FIVE_MIN_MS, second),
    ])
    .await;
    mock.state.lock().unwrap().state = Some(BarState {
        sealed_through_us: (later + 1_000) * 1_000,
        first_ts_us: base * 1_000,
        last_log: 2,
        ..BarState::default()
    });
    let dir = spool_dir();
    let config = mock_config(&mock, dir.clone());
    let (source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    for trade in [
        history_trade(3, base + 200, "3", "1"),
        history_trade(4, later + 200, "4", "1"),
    ] {
        source_tx.send(Ok(trade_message(trade))).await.unwrap();
    }
    let snapshot = mock
        .wait_for(|state| {
            state.gaps.iter().filter(|(_, _, open)| *open).count() >= 6
                && state
                    .state
                    .as_ref()
                    .is_some_and(|state| state.last_log == 2)
        })
        .await;
    assert_eq!(
        snapshot
            .bars
            .get(&(SEC_MS, "eurusd".to_string(), base * 1_000))
            .unwrap()
            .trades,
        1
    );
    assert_eq!(
        snapshot
            .bars
            .get(&(SEC_MS, "eurusd".to_string(), later * 1_000))
            .unwrap()
            .trades,
        1
    );
    let status: Value = get_json(&service.addr, "/history/status").await.unwrap();
    assert_eq!(status["symbols"]["eurusd"]["writer"]["blocked_windows"], 6);
    assert_eq!(status["symbols"]["eurusd"]["writer"]["lagging"], true);
    assert_eq!(status["symbols"]["eurusd"]["authoritative_finality"], false);

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn poison_decimal_row_is_quarantined_and_later_valid_rows_persist() {
    let mock = MockHistory::start(&[]).await;
    let dir = spool_dir();
    let mut config = mock_config(&mock, dir.clone());
    config.history.batch_rows = 10;
    let (source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    let base = 1_735_689_600_000;
    let mut poison = history_trade(1, base, "1", "1");
    poison.price = Fixed::from_raw(decimal::DECIMAL_MAX_RAW);
    poison.quote_volume = poison.price;
    source_tx.send(Ok(trade_message(poison))).await.unwrap();
    source_tx
        .send(Ok(trade_message(history_trade(
            2,
            base + 300_000,
            "2.000000000000000001",
            "1.000000000000000001",
        ))))
        .await
        .unwrap();
    let snapshot = mock
        .wait_for(|state| {
            [SEC_MS, MIN_MS, FIVE_MIN_MS].iter().all(|interval| {
                state
                    .bars
                    .get(&(*interval, "eurusd".to_string(), (base + 300_000) * 1_000))
                    .is_some_and(|row| row.trades == 1)
            }) && state.gaps.iter().filter(|(_, _, open)| *open).count() >= 3
        })
        .await;
    assert!(
        !snapshot
            .bars
            .contains_key(&(SEC_MS, "eurusd".to_string(), base * 1_000))
    );
    let mut metrics = Value::Null;
    for _ in 0..200 {
        metrics = get_json(&service.addr, "/metrics").await.unwrap();
        if metrics["bar_decimal_rejected_total"].as_u64().unwrap_or(0) >= 3
            && metrics["history_blocked_windows"].as_u64().unwrap_or(0) >= 3
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(metrics["bar_decimal_rejected_total"], 3);
    assert_eq!(metrics["history_blocked_windows"], 3);
    let status: Value = get_json(&service.addr, "/history/status").await.unwrap();
    assert_eq!(
        status["symbols"]["eurusd"]["lagging"],
        true,
        "status: {status} statements: {:#?}",
        mock.snapshot().statements
    );
    assert_eq!(status["symbols"]["eurusd"]["authoritative_finality"], false);

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn auto_create_false_verifies_without_ddl_or_metadata_writes() {
    let mock = MockHistory::start(&[]).await;
    let dir = spool_dir();
    let mut config = mock_config(&mock, dir.clone());
    config.history.auto_create = false;
    config.history.read_only = true;
    let (_source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();

    let statements = mock.snapshot().statements;
    assert!(
        statements
            .iter()
            .all(|statement| !statement.starts_with("CREATE")
                && !statement.starts_with("ALTER")
                && !statement.starts_with("INSERT")
                && !statement.starts_with("DROP")),
        "auto_create=false issued DDL/DML: {statements:#?}"
    );
    assert!(
        statements
            .iter()
            .any(|statement| statement.starts_with("SELECT name, `precision`")),
        "schema verification did not run: {statements:#?}"
    );
    assert!(
        statements
            .iter()
            .any(|statement| statement.starts_with("DESCRIBE bars_1s")),
        "stable verification did not run: {statements:#?}"
    );

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn open_gap_notices_are_periodically_refreshed() {
    let base = 1_735_689_600_000;
    let mock = MockHistory::start(&[]).await;
    let gap_start = base * 1_000;
    let gap_end = (base + 10_000) * 1_000;
    {
        let mut guard = mock.state.lock().unwrap();
        guard.state = Some(BarState {
            sealed_through_us: (base + 10_000) * 1_000,
            first_ts_us: base * 1_000,
            ..BarState::default()
        });
        guard.gaps.push((gap_start, gap_end, true));
        guard.gap_intervals.push(None);
    }
    let dir = spool_dir();
    let mut config = mock_config(&mock, dir.clone());
    config.history.gap_refresh_secs = 1;
    let (_source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    mock.wait_for(|state| {
        state
            .gaps
            .iter()
            .filter(|(start, end, open)| *open && *start == gap_start && *end == gap_end)
            .count()
            >= 2
    })
    .await;
    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn verified_retention_separates_expired_and_pre_listing_ranges() {
    let base = 1_735_689_600_000;
    let mut row = BarRow::new(base * 1_000);
    row.apply_trade(&history_trade(1, base, "1", "1"));
    row.sealed = true;
    let mock = MockHistory::start(&[(SEC_MS, row)]).await;
    mock.state.lock().unwrap().keep_days = 1;
    mock.state.lock().unwrap().state = Some(BarState {
        sealed_through_us: (base + 1_000) * 1_000,
        first_ts_us: base * 1_000,
        last_log: 1,
        ..BarState::default()
    });
    let dir = spool_dir();
    let mut config = mock_config(&mock, dir.clone());
    config.history.read_only = true;
    let (_source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    let addr = service.addr.clone();

    let before_listing = format!(
        "/klines?symbol=eurusd&interval=1s&startTime={}&endTime={}&limit=1",
        base - 2_000,
        base - 1_000
    );
    let response = get_response(&addr, &before_listing).await.unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.body, serde_json::json!([]));

    let expired = format!("/klines?symbol=eurusd&interval=1s&startTime={base}&limit=1");
    let response = get_response(&addr, &expired).await.unwrap();
    assert_eq!(response.status, 410);
    assert_eq!(response.headers.get("x-bar-retention-days").unwrap(), "1");
    let expired_bars = format!(
        "/bars?symbol=eurusd&interval=1s&startTimeUs={}&endTimeUs={}",
        base * 1_000,
        base * 1_000
    );
    let response = get_response(&addr, &expired_bars).await.unwrap();
    assert_eq!(response.status, 410);

    // Once any required query fails, neither endpoint may silently degrade to
    // an empty or wall-clock-final response.
    mock.fail_all.store(true, Ordering::SeqCst);
    assert_eq!(get_response(&addr, &expired).await.unwrap().status, 503);
    assert_eq!(
        get_response(&addr, &expired_bars).await.unwrap().status,
        503
    );
    assert_eq!(
        get_response(&addr, "/history/status").await.unwrap().status,
        503
    );

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn repair_cursor_at_or_below_the_published_floor_fails_closed() {
    let base = 1_735_689_600_000;
    let mut row = BarRow::new(base * 1_000);
    row.apply_trade(&history_trade(9, base, "1", "1"));
    row.seq = 9;
    row.sealed = true;
    let mock = MockHistory::start(&[(SEC_MS, row)]).await;
    mock.state.lock().unwrap().state = Some(BarState {
        sealed_through_us: (base + 1_000) * 1_000,
        first_ts_us: base * 1_000,
        repair_floor_seq: 7,
        last_log: 1,
        ..BarState::default()
    });
    let dir = spool_dir();
    let mut config = mock_config(&mock, dir.clone());
    config.history.read_only = true;
    let (_source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    let addr = service.addr.clone();

    for since in [0, 7] {
        let path = format!("/bars?symbol=eurusd&interval=1s&since={since}");
        let response = get_response(&addr, &path).await.unwrap();
        assert_eq!(410, response.status, "since={since}");
        assert_eq!(
            "8",
            response.headers.get("x-bar-oldest-seq").unwrap(),
            "since={since}"
        );
    }

    let path = "/bars?symbol=eurusd&interval=1s&since=8";
    let response = get_response(&addr, path).await.unwrap();
    assert_eq!(200, response.status);
    assert_eq!(1, response.body.as_array().unwrap().len());
    assert_eq!(9, response.body[0]["seq"]);

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn writer_publishes_a_repair_floor_for_windows_outside_the_slice() {
    let base = 1_735_689_600_000;
    let mock = MockHistory::start(&[]).await;
    let dir = spool_dir();
    let mut config = mock_config(&mock, dir.clone());
    config.history.repair_window_secs = 60;
    let (source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    source_tx.send(Ok(trade(1, base, "1", "1"))).await.unwrap();
    // A trade two minutes later advances the repair slice past the first
    // window, so MAX(seq) over older windows is the first trade's sequence.
    source_tx
        .send(Ok(trade(2, base + 120_000, "1", "1")))
        .await
        .unwrap();
    mock.wait_for(|state| {
        state
            .state
            .as_ref()
            .is_some_and(|state| state.repair_floor_seq >= 1)
    })
    .await;
    let published = mock.snapshot().state.unwrap().repair_floor_seq;
    assert_eq!(1, published);

    let path = "/bars?symbol=eurusd&interval=1s&since=1";
    let addr = service.addr.clone();
    let response = get_response(&addr, path).await.unwrap();
    assert_eq!(410, response.status);
    assert_eq!("2", response.headers.get("x-bar-oldest-seq").unwrap());

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn binance_klines_surface_gaps_while_native_bars_fail_closed() {
    let base = 1_735_689_600_000;
    let mut first = BarRow::new(base * 1_000);
    first.apply_trade(&history_trade(1, base, "1", "1"));
    first.seq = 1;
    first.sealed = true;
    let mut third = BarRow::new((base + 3_000) * 1_000);
    third.apply_trade(&history_trade(3, base + 3_000, "1", "1"));
    third.seq = 3;
    third.sealed = true;
    let mock = MockHistory::start(&[(SEC_MS, first), (SEC_MS, third)]).await;
    let gap_start_us = (base + 1_000) * 1_000;
    let gap_end_us = (base + 3_000) * 1_000;
    mock.state.lock().unwrap().state = Some(BarState {
        sealed_through_us: (base + 4_000) * 1_000,
        first_ts_us: base * 1_000,
        last_log: 3,
        ..BarState::default()
    });
    mock.state
        .lock()
        .unwrap()
        .gaps
        .push((gap_start_us, gap_end_us, true));
    let dir = spool_dir();
    let mut config = mock_config(&mock, dir.clone());
    config.history.read_only = true;
    let (_source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    let addr = service.addr.clone();
    let expected_gap = format!("{gap_start_us}:{gap_end_us}");

    // Binance clients keep the dense twelve-element array and see the hole
    // through an additive header; a non-Binance 409 would break them.
    let klines = format!(
        "/klines?symbol=eurusd&interval=1s&startTime={base}&endTime={}&limit=10",
        base + 4_000
    );
    let response = get_response(&addr, &klines).await.unwrap();
    assert_eq!(200, response.status);
    assert_eq!(
        &expected_gap,
        response.headers.get("x-bar-open-gaps").unwrap()
    );
    assert_eq!(5, response.body.as_array().unwrap().len());

    // The native endpoint is allowed to fail closed.
    let bars = format!(
        "/bars?symbol=eurusd&interval=1s&startTimeUs={}&endTimeUs={}&limit=10",
        base * 1_000,
        (base + 4_000) * 1_000
    );
    let response = get_response(&addr, &bars).await.unwrap();
    assert_eq!(409, response.status);
    assert_eq!(
        &expected_gap,
        response.headers.get("x-bar-open-gaps").unwrap()
    );

    // The same gap does not poison a read that ends before it.
    let before =
        format!("/klines?symbol=eurusd&interval=1s&startTime={base}&endTime={base}&limit=1");
    let response = get_response(&addr, &before).await.unwrap();
    assert_eq!(200, response.status);
    assert!(!response.headers.contains_key("x-bar-open-gaps"));
    assert_eq!(1, response.body.as_array().unwrap().len());

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn interval_scoped_gaps_only_block_their_own_series() {
    let base = 1_735_689_600_000;
    let mut first = BarRow::new(base * 1_000);
    first.apply_trade(&history_trade(1, base, "1", "1"));
    first.seq = 1;
    first.sealed = true;
    let mut third = BarRow::new((base + 3_000) * 1_000);
    third.apply_trade(&history_trade(3, base + 3_000, "1", "1"));
    third.seq = 3;
    third.sealed = true;
    let mock = MockHistory::start(&[(SEC_MS, first), (SEC_MS, third)]).await;
    let gap_start_us = (base + 1_000) * 1_000;
    let gap_end_us = (base + 3_000) * 1_000;
    {
        let mut guard = mock.state.lock().unwrap();
        guard.state = Some(BarState {
            sealed_through_us: (base + 4_000) * 1_000,
            first_ts_us: base * 1_000,
            last_log: 3,
            ..BarState::default()
        });
        guard.gaps.push((gap_start_us, gap_end_us, true));
        guard.gap_intervals.push(Some(SEC_MS));
    }
    let dir = spool_dir();
    let mut config = mock_config(&mock, dir.clone());
    config.history.read_only = true;
    let (_source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    let addr = service.addr.clone();
    let expected_gap = format!("{gap_start_us}:{gap_end_us}");

    let second = format!(
        "/bars?symbol=eurusd&interval=1s&startTimeUs={}&endTimeUs={}&limit=10",
        base * 1_000,
        (base + 3_000) * 1_000
    );
    let response = get_response(&addr, &second).await.unwrap();
    assert_eq!(409, response.status);
    assert_eq!(
        &expected_gap,
        response.headers.get("x-bar-open-gaps").unwrap()
    );

    // The same range on the minute series is complete.
    let minute = format!(
        "/bars?symbol=eurusd&interval=1m&startTimeUs={}&endTimeUs={}&limit=10",
        base * 1_000,
        (base + 3_000) * 1_000
    );
    let response = get_response(&addr, &minute).await.unwrap();
    assert_eq!(200, response.status);
    assert!(!response.headers.contains_key("x-bar-open-gaps"));

    let klines = format!(
        "/klines?symbol=eurusd&interval=1s&startTime={base}&endTime={}&limit=10",
        base + 3_000
    );
    let response = get_response(&addr, &klines).await.unwrap();
    assert_eq!(200, response.status);
    assert_eq!(
        &expected_gap,
        response.headers.get("x-bar-open-gaps").unwrap()
    );

    let minute_klines = format!("/klines?symbol=eurusd&interval=1m&startTime={base}&limit=1");
    let response = get_response(&addr, &minute_klines).await.unwrap();
    assert_eq!(200, response.status);
    assert!(!response.headers.contains_key("x-bar-open-gaps"));

    // A 1m hole also makes a derived 30m window incomplete, even though the
    // earlier 1s hole did not.
    let minute_gap_start = (base + 10_000) * 1_000;
    let minute_gap_end = (base + 11_000) * 1_000;
    {
        let mut guard = mock.state.lock().unwrap();
        guard.gaps.push((minute_gap_start, minute_gap_end, true));
        guard.gap_intervals.push(Some(MIN_MS));
    }
    let derived = format!(
        "/bars?symbol=eurusd&interval=30m&startTimeUs={}&endTimeUs={}&limit=10",
        base * 1_000,
        (base + 30_000) * 1_000
    );
    let response = get_response(&addr, &derived).await.unwrap();
    assert_eq!(409, response.status);
    assert_eq!(
        &format!("{minute_gap_start}:{minute_gap_end}"),
        response.headers.get("x-bar-open-gaps").unwrap()
    );

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn native_ranges_align_to_windows_and_honour_include_open() {
    let base = 1_735_689_600_000;
    let mut rows = Vec::new();
    for offset in [0u64, 1_000, 2_000, 3_000, 4_000] {
        let mut row = BarRow::new((base + offset) * 1_000);
        row.apply_trade(&history_trade(offset / 1_000 + 1, base + offset, "1", "1"));
        row.seq = offset / 1_000 + 1;
        row.sealed = offset != 4_000;
        rows.push((SEC_MS, row));
    }
    let mock = MockHistory::start(&rows).await;
    mock.state.lock().unwrap().state = Some(BarState {
        sealed_through_us: (base + 4_000) * 1_000,
        first_ts_us: base * 1_000,
        last_log: 5,
        ..BarState::default()
    });
    let dir = spool_dir();
    let mut config = mock_config(&mock, dir.clone());
    config.history.read_only = true;
    let (_source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    let addr = service.addr.clone();

    // Explicit microsecond bounds are aligned down to the interval and the end
    // open time is inclusive.
    let unaligned = format!(
        "/bars?symbol=eurusd&interval=1s&startTimeUs={}&endTimeUs={}&limit=10",
        base * 1_000 + 500,
        (base + 1_000) * 1_000 + 600
    );
    let response = get_response(&addr, &unaligned).await.unwrap();
    assert_eq!(200, response.status);
    let body = response.body.as_array().unwrap();
    assert_eq!(2, body.len());
    assert_eq!(base * 1_000, body[0]["t_us"]);
    assert_eq!((base + 1_000) * 1_000, body[1]["t_us"]);
    // The explicit range uses the range probe; no global newest-bar probe.
    assert!(!mock.snapshot().statements.iter().any(|statement| {
        statement.starts_with("SELECT ts, CAST(open AS VARCHAR)")
            && statement.contains("ORDER BY ts DESC LIMIT 1")
    }));

    // End-only ranges keep the last `limit` windows, ending at the aligned end.
    let end_only = format!(
        "/bars?symbol=eurusd&interval=1s&endTimeUs={}&limit=2",
        (base + 3_000) * 1_000 + 500
    );
    let response = get_response(&addr, &end_only).await.unwrap();
    assert_eq!(200, response.status);
    let body = response.body.as_array().unwrap();
    assert_eq!(2, body.len());
    assert_eq!((base + 2_000) * 1_000, body[0]["t_us"]);
    assert_eq!((base + 3_000) * 1_000, body[1]["t_us"]);

    let open_window = format!(
        "/bars?symbol=eurusd&interval=1s&startTimeUs={}",
        (base + 4_000) * 1_000
    );
    let response = get_response(&addr, &open_window).await.unwrap();
    assert_eq!(200, response.status);
    assert_eq!(false, response.body[0]["x"]);

    let sealed_only = format!(
        "/bars?symbol=eurusd&interval=1s&startTimeUs={}&includeOpen=false",
        (base + 4_000) * 1_000
    );
    let response = get_response(&addr, &sealed_only).await.unwrap();
    assert_eq!(200, response.status);
    assert!(response.body.as_array().unwrap().is_empty());

    // A "last N" request still returns N sealed bars when the newest stored
    // window is the open one.
    let last_sealed = "/bars?symbol=eurusd&interval=1s&includeOpen=false&limit=2";
    let response = get_response(&addr, last_sealed).await.unwrap();
    assert_eq!(200, response.status);
    let body = response.body.as_array().unwrap();
    assert_eq!(2, body.len());
    assert_eq!((base + 2_000) * 1_000, body[0]["t_us"]);
    assert_eq!((base + 3_000) * 1_000, body[1]["t_us"]);
    assert!(body.iter().all(|row| row["x"] == true));

    // A range truncated by `limit` reports where to continue and carries a
    // cache validator.
    let truncated = format!(
        "/klines?symbol=eurusd&interval=1s&startTime={base}&endTime={}&limit=1",
        base + 3_000
    );
    let response = get_response(&addr, &truncated).await.unwrap();
    assert_eq!(200, response.status);
    assert_eq!(1, response.body.as_array().unwrap().len());
    assert_eq!(
        &(base + 1_000).to_string(),
        response.headers.get("x-bar-next").unwrap()
    );
    assert!(response.headers.contains_key("etag"));

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn native_seconds_ranges_are_bounded_to_the_requested_page() {
    let base = 1_735_689_600_000;
    let mut rows = Vec::new();
    for offset in 0..30u64 {
        let mut row = BarRow::new((base + offset) * 1_000);
        row.apply_trade(&history_trade(offset + 1, base + offset, "1", "1"));
        row.seq = offset + 1;
        row.sealed = true;
        rows.push((SEC_MS, row));
    }
    let mock = MockHistory::start(&rows).await;
    mock.state.lock().unwrap().state = Some(BarState {
        sealed_through_us: (base + 30_000) * 1_000,
        first_ts_us: base * 1_000,
        last_log: 30,
        ..BarState::default()
    });
    let dir = spool_dir();
    let mut config = mock_config(&mock, dir.clone());
    config.history.read_only = true;
    let (_source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    let addr = service.addr.clone();

    let before = mock.snapshot().statements.len();
    let range = format!(
        "/bars?symbol=eurusd&interval=1s&startTime={base}&endTime={}&limit=5",
        base + 29_000
    );
    let response = get_response(&addr, &range).await.unwrap();
    assert_eq!(200, response.status);
    let body = response.body.as_array().unwrap();
    assert_eq!(5, body.len());
    assert_eq!(base * 1_000, body[0]["t_us"]);
    assert_eq!((base + 4_000) * 1_000, body[4]["t_us"]);

    // The wide seconds range must not reach storage as a scan of every
    // retained row: the page-width end bound and SQL LIMIT are both present.
    let statements = mock.snapshot().statements;
    let bounded = statements[before..]
        .iter()
        .find(|statement| {
            statement.starts_with("SELECT ts, CAST(open AS VARCHAR)")
                && statement.contains("FROM bars_1s_eurusd WHERE ts >= ")
                && statement.contains("ORDER BY ts LIMIT ")
        })
        .expect("bounded native bar page query");
    let page_end = (base + 5_000) * 1_000;
    assert!(
        bounded.contains(&format!("ts >= {} AND ts < {page_end}", base * 1_000)),
        "{bounded}"
    );
    assert!(bounded.ends_with("ORDER BY ts LIMIT 5"), "{bounded}");
    assert!(
        !bounded.contains(&format!("ts < {}", (base + 30_000) * 1_000)),
        "{bounded}"
    );

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn read_only_status_reports_durable_open_gaps() {
    let base = 1_735_689_600_000;
    let mut row = BarRow::new(base * 1_000);
    row.apply_trade(&history_trade(1, base, "1", "1"));
    row.sealed = true;
    let mock = MockHistory::start(&[(SEC_MS, row)]).await;
    mock.state.lock().unwrap().state = Some(BarState {
        sealed_through_us: (base + 1_000) * 1_000,
        first_ts_us: base * 1_000,
        last_log: 1,
        ..BarState::default()
    });
    let start_us = base * 1_000;
    let end_us = (base + 10_000) * 1_000;
    mock.state
        .lock()
        .unwrap()
        .gaps
        .push((start_us, end_us, true));
    let dir = spool_dir();
    let mut config = mock_config(&mock, dir.clone());
    config.history.read_only = true;
    let (_source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();

    // No writer runs here, so only the durable gap table can hold finality.
    let status: Value = get_json(&service.addr, "/history/status").await.unwrap();
    assert_eq!(status["symbols"]["eurusd"]["input_incomplete"], true);
    assert_eq!(status["symbols"]["eurusd"]["lagging"], true);
    assert_eq!(status["symbols"]["eurusd"]["authoritative_finality"], false);
    assert_eq!(status["symbols"]["eurusd"]["open_gap_count"], 1);
    assert_eq!(
        status["symbols"]["eurusd"]["open_gaps"][0],
        serde_json::json!([start_us, end_us])
    );

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn empty_spool_restart_holds_finality_until_missing_intervals_replay() {
    let base = 1_735_689_600_000;
    let mut first = BarRow::new(base * 1_000);
    first.apply_trade(&history_trade(1, base, "1", "1"));
    first.sealed = true;
    let mock = MockHistory::start(&[(SEC_MS, first)]).await;
    mock.state.lock().unwrap().state = Some(BarState {
        sealed_through_us: (base + 1_000) * 1_000,
        first_ts_us: base * 1_000,
        last_log: 3,
        ..BarState::default()
    });
    let dir = spool_dir();
    let config = mock_config(&mock, dir.clone());
    let (source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    let addr = service.addr.clone();

    let status: Value = get_json(&addr, "/history/status").await.unwrap();
    assert_eq!(status["symbols"]["eurusd"]["lagging"], true);
    assert_eq!(status["symbols"]["eurusd"]["authoritative_finality"], false);
    assert!(
        status["symbols"]["eurusd"]["sealed_through_us"]
            .as_u64()
            .unwrap()
            < base * 1_000
    );

    // The replacement has no spool. Only an ordered source replay from the
    // missing interval frontier can reconstruct the absent 1m/5m windows.
    for trade in [
        history_trade(1, base, "1", "1"),
        history_trade(2, base + 100, "2", "1"),
        history_trade(3, base + 200, "3", "1"),
    ] {
        source_tx.send(Ok(trade_message(trade))).await.unwrap();
    }
    let snapshot = mock
        .wait_for(|state| {
            state
                .state
                .as_ref()
                .is_some_and(|state| state.last_log == 3)
                && [SEC_MS, MIN_MS, FIVE_MIN_MS].iter().all(|interval| {
                    state
                        .bars
                        .get(&(*interval, "eurusd".to_string(), base * 1_000))
                        .is_some_and(|row| row.trades == 3)
                })
        })
        .await;
    assert_eq!(snapshot.state.unwrap().last_log, 3);
    let status: Value = get_json(&addr, "/history/status").await.unwrap();
    assert_eq!(status["symbols"]["eurusd"]["lagging"], false);
    assert_eq!(status["symbols"]["eurusd"]["authoritative_finality"], true);

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn catalog_empty_latest_expires_before_the_positive_ttl() {
    let base = 1_735_689_600_000;
    let mock = MockHistory::start(&[]).await;
    let config = mock_config(&mock, spool_dir());
    let catalog = HistoryCatalog::with_ttl(
        Arc::new(HistoryStore::new(&config.history).unwrap()),
        Arc::new(tokio::sync::Semaphore::new(8)),
        Duration::from_secs(1),
        Duration::from_secs(1),
    );
    assert!(
        catalog
            .latest_bar(SEC_MS, "eurusd")
            .await
            .unwrap()
            .is_none()
    );

    // A miss is cached only for the short empty TTL, so a symbol's first bar
    // becomes visible promptly instead of waiting out the 500 ms positive TTL.
    let mut row = BarRow::new(base * 1_000);
    row.apply_trade(&history_trade(1, base, "1", "1"));
    row.sealed = true;
    mock.state
        .lock()
        .unwrap()
        .bars
        .insert((SEC_MS, "eurusd".to_string(), row.ts_us), row);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        catalog
            .latest_bar(SEC_MS, "eurusd")
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn catalog_single_flights_a_cold_retention_probe() {
    let mock = MockHistory::start(&[]).await;
    let config = mock_config(&mock, spool_dir());
    let catalog = Arc::new(HistoryCatalog::with_ttl(
        Arc::new(HistoryStore::new(&config.history).unwrap()),
        Arc::new(tokio::sync::Semaphore::new(8)),
        Duration::from_secs(1),
        Duration::from_secs(60),
    ));
    let mut calls = Vec::new();
    for _ in 0..8 {
        let catalog = catalog.clone();
        calls.push(tokio::spawn(async move { catalog.retention().await }));
    }
    for call in calls {
        assert!(call.await.unwrap().is_ok());
    }
    let keep_queries = mock
        .snapshot()
        .statements
        .iter()
        .filter(|sql| sql.starts_with("SELECT CAST(`keep` AS VARCHAR)"))
        .count();
    assert_eq!(
        1, keep_queries,
        "a cold retention probe must be shared by concurrent readers"
    );
}

#[tokio::test]
async fn default_range_last_ts_is_fresh_after_the_source_cache_is_warm() {
    let base = 1_735_689_600_000;
    let mut minute = BarRow::new(base * 1_000);
    minute.apply_trade(&history_trade(1, base, "1", "1"));
    minute.seq = 1;
    minute.sealed = true;
    let mut five = BarRow::new(base * 1_000);
    five.apply_trade(&history_trade(2, base, "1", "1"));
    five.seq = 2;
    five.sealed = true;
    let mock = MockHistory::start(&[(MIN_MS, minute), (FIVE_MIN_MS, five)]).await;
    mock.state.lock().unwrap().state = Some(BarState {
        sealed_through_us: (base + 300_000) * 1_000,
        first_ts_us: base * 1_000,
        last_log: 2,
        ..BarState::default()
    });
    let dir = spool_dir();
    let mut config = mock_config(&mock, dir.clone());
    config.history.read_only = true;
    let (_source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    let addr = service.addr.clone();

    // Warm the 1m/5m newest-row source cache.
    let warm = get_response(&addr, "/klines?symbol=eurusd&interval=30m&limit=1")
        .await
        .unwrap();
    assert_eq!(200, warm.status);

    let mut next = BarRow::new((base + 60_000) * 1_000);
    next.apply_trade(&history_trade(3, base + 60_000, "1", "1"));
    next.seq = 3;
    next.sealed = true;
    mock.state
        .lock()
        .unwrap()
        .bars
        .insert((MIN_MS, "eurusd".to_string(), next.ts_us), next);
    mock.state
        .lock()
        .unwrap()
        .state
        .as_mut()
        .unwrap()
        .sealed_through_us = (base + 360_000) * 1_000;

    // A default-range page must anchor on the fresh newest row, not the cached
    // source probe filled by the 30m request.
    let page = get_response(&addr, "/klines?symbol=eurusd&interval=1m&limit=2")
        .await
        .unwrap();
    assert_eq!(200, page.status);
    let rows = page.body.as_array().unwrap();
    assert_eq!(2, rows.len(), "{rows:?}");
    assert_eq!(
        base + 60_000,
        rows[1][0].as_u64().unwrap(),
        "the newest bar was hidden by a stale source probe: {rows:?}"
    );

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn catalog_coalesces_latest_bar_probes_and_reuses_retention() {
    let base = 1_735_689_600_000;
    let mut minute = BarRow::new(base * 1_000);
    minute.apply_trade(&history_trade(1, base, "1", "1"));
    minute.seq = 1;
    minute.sealed = true;
    let mut five = BarRow::new(base * 1_000);
    five.apply_trade(&history_trade(2, base, "1", "1"));
    five.seq = 2;
    five.sealed = true;
    let mock = MockHistory::start(&[(MIN_MS, minute), (FIVE_MIN_MS, five)]).await;
    mock.state.lock().unwrap().state = Some(BarState {
        sealed_through_us: (base + 1_800_000) * 1_000,
        first_ts_us: base * 1_000,
        last_log: 2,
        ..BarState::default()
    });
    let dir = spool_dir();
    let mut config = mock_config(&mock, dir.clone());
    config.history.read_only = true;
    let (_source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    let path = "/klines?symbol=eurusd&interval=30m&limit=1";

    // Two concurrent requests share one newest-row probe per source (per-key
    // coalescing). Retention may be queried once per cold-cache racer, but the
    // later request must reuse it.
    let (first, second) = tokio::join!(
        get_response(&service.addr, path),
        get_response(&service.addr, path),
    );
    assert_eq!(200, first.unwrap().status);
    assert_eq!(200, second.unwrap().status);

    let statements = mock.snapshot().statements;
    let latest = |statements: &[String], table: &str| {
        statements
            .iter()
            .filter(|sql| {
                sql.starts_with("SELECT ts, CAST(open AS VARCHAR)")
                    && sql.contains("ORDER BY ts DESC LIMIT 1")
                    && sql.contains(table)
            })
            .count()
    };
    assert_eq!(1, latest(&statements, "bars_5m_"), "{statements:?}");
    assert_eq!(1, latest(&statements, "bars_1m_"), "{statements:?}");
    let retention = |statements: &[String]| {
        statements
            .iter()
            .filter(|sql| sql.starts_with("SELECT CAST(`keep` AS VARCHAR)"))
            .count()
    };
    let after_pair = retention(&statements);
    assert!(after_pair >= 1, "{statements:?}");

    // A later request inside the retention TTL does not repeat the KEEP probe.
    let third = get_response(&service.addr, path).await.unwrap();
    assert_eq!(200, third.status);
    let after = mock.snapshot().statements;
    assert_eq!(after_pair, retention(&after), "{after:?}");

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn catalog_reuses_a_newest_bar_within_the_ttl() {
    let base = 1_735_689_600_000;
    let mut row = BarRow::new(base * 1_000);
    row.apply_trade(&history_trade(1, base, "1", "1"));
    row.sealed = true;
    let mock = MockHistory::start(&[(SEC_MS, row)]).await;
    let config = mock_config(&mock, spool_dir());
    let catalog = HistoryCatalog::with_ttl(
        Arc::new(HistoryStore::new(&config.history).unwrap()),
        Arc::new(tokio::sync::Semaphore::new(8)),
        Duration::from_secs(60),
        Duration::from_secs(60),
    );
    assert!(
        catalog
            .latest_bar(SEC_MS, "eurusd")
            .await
            .unwrap()
            .is_some()
    );
    let count = || {
        mock.snapshot()
            .statements
            .iter()
            .filter(|sql| {
                sql.starts_with("SELECT ts, CAST(open AS VARCHAR)")
                    && sql.contains("ORDER BY ts DESC LIMIT 1")
            })
            .count()
    };
    let before = count();
    assert!(
        catalog
            .latest_bar(SEC_MS, "eurusd")
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(before, count(), "a hit inside the TTL must not re-query");
}

#[tokio::test]
async fn rollup_range_probe_errors_return_503_instead_of_falling_back() {
    let base = 1_735_689_600_000;
    let mut row = BarRow::new(base * 1_000);
    row.apply_trade(&history_trade(1, base, "1", "1"));
    row.sealed = true;
    let mock = MockHistory::start(&[(MIN_MS, row)]).await;
    mock.state.lock().unwrap().state = Some(BarState {
        sealed_through_us: (base + 60_000) * 1_000,
        first_ts_us: base * 1_000,
        last_log: 1,
        ..BarState::default()
    });
    let dir = spool_dir();
    let mut config = mock_config(&mock, dir.clone());
    config.history.read_only = true;
    let (_source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    mock.fail_range_probe.store(true, Ordering::SeqCst);

    let path = format!("/klines?symbol=eurusd&interval=30m&startTime={base}&limit=1");
    let response = get_response(&service.addr, &path).await.unwrap();
    assert_eq!(response.status, 503);
    assert_eq!(response.body["error"], "store unavailable");
    let statements = mock.snapshot().statements;
    assert!(statements.iter().any(|statement| {
        statement.starts_with("SELECT ts, CAST(")
            && statement.contains("FROM bars_5m_")
            && statement.contains("ORDER BY seq DESC")
    }));
    // An explicit range uses the range probe; the global newest-bar probe is
    // skipped instead of being issued and discarded.
    assert!(!statements.iter().any(|statement| {
        statement.starts_with("SELECT ts, CAST(") && statement.contains("ORDER BY ts DESC LIMIT 1")
    }));

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn source_gap_holds_finality_even_when_later_event_time_arrives() {
    let mock = MockHistory::start(&[]).await;
    let dir = spool_dir();
    let config = mock_config(&mock, dir.clone());
    let (source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    let addr = service.addr.clone();
    let base = 1_735_689_600_000;
    source_tx
        .send(Ok(trade_message(history_trade(1, base, "1", "1"))))
        .await
        .unwrap();
    source_tx
        .send(Ok(watermark_message(base + 1_000)))
        .await
        .unwrap();
    mock.wait_for(|state| {
        state
            .state
            .as_ref()
            .is_some_and(|state| state.sealed_through_us == (base + 1_000) * 1_000)
    })
    .await;

    source_tx
        .send(Ok(gap_message(base + 10_000)))
        .await
        .unwrap();
    let mut later = watermark_message(base + 20_000);
    later.market_seq = 2;
    later.log_index = 3;
    source_tx.send(Ok(later)).await.unwrap();
    mock.wait_for(|state| state.gaps.iter().filter(|(_, _, open)| *open).count() >= 1)
        .await;
    let mut observed = None;
    for _ in 0..100 {
        let status: Value = get_json(&addr, "/history/status").await.unwrap();
        if status["symbols"]["eurusd"]["writer"]["observed_watermark_us"] == (base + 20_000) * 1_000
        {
            observed = Some(status);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let status = observed.expect("later event watermark reached the writer");
    assert_eq!(
        status["symbols"]["eurusd"]["event_watermark_ms"],
        base + 20_000
    );
    assert_eq!(status["symbols"]["eurusd"]["input_incomplete"], true);
    assert_eq!(status["symbols"]["eurusd"]["lagging"], true);
    assert_eq!(status["symbols"]["eurusd"]["authoritative_finality"], false);
    assert_eq!(
        status["symbols"]["eurusd"]["sealed_through_us"],
        (base + 1_000) * 1_000
    );

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn non_trade_log_entries_do_not_create_history_gaps() {
    let mock = MockHistory::start(&[]).await;
    let dir = spool_dir();
    let config = mock_config(&mock, dir.clone());
    let (source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    let base = 1_735_689_600_000;

    // Raft log indices advance for every applied entry, including cancels and
    // rest-only batches that produce no fill. Only fills reach history, so a
    // 1 -> 5 jump (and an ordinal jump inside one entry) is normal and must
    // never be recorded as a lost input range.
    source_tx
        .send(Ok(trade_message(history_trade(1, base, "1", "1"))))
        .await
        .unwrap();
    let mut second = history_trade(5, base + 2_000, "2", "2");
    second.ordinal = 3;
    source_tx.send(Ok(trade_message(second))).await.unwrap();
    let snapshot = mock
        .wait_for(|state| {
            [SEC_MS, MIN_MS, FIVE_MIN_MS].iter().all(|interval| {
                state
                    .bars
                    .contains_key(&(*interval, "eurusd".to_string(), base * 1_000))
            }) && state
                .bars
                .contains_key(&(SEC_MS, "eurusd".to_string(), (base + 2_000) * 1_000))
        })
        .await;
    assert!(
        snapshot.gaps.is_empty(),
        "normal log-index jumps produced gaps: {:?}",
        snapshot.gaps
    );

    // A real continuity signal still records an input-loss range.
    source_tx
        .send(Ok(gap_message(base + 10_000)))
        .await
        .unwrap();
    let snapshot = mock
        .wait_for(|state| state.gaps.iter().any(|(_, _, open)| *open))
        .await;
    let (start, end, _) = snapshot
        .gaps
        .iter()
        .find(|(_, _, open)| *open)
        .copied()
        .unwrap();
    assert!(end > start);

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn startup_single_window_gap_closes_after_exact_rewrite() {
    let base = 1_735_689_600_000;
    let mut old = BarRow::new(base * 1_000);
    old.apply_trade(&history_trade(1, base, "1", "1"));
    old.sealed = true;
    old.seq = 1;
    let mock = MockHistory::start(&[
        (SEC_MS, old.clone()),
        (MIN_MS, old.clone()),
        (FIVE_MIN_MS, old),
    ])
    .await;
    mock.state.lock().unwrap().state = Some(BarState {
        sealed_through_us: base * 1_000 - 1,
        first_ts_us: base * 1_000,
        ..BarState::default()
    });
    // A previous attempt left the exact one-second window open (for example a
    // crash between the row upsert and the gap close). The notice is scoped to
    // the materialized interval that was being rewritten.
    mock.state
        .lock()
        .unwrap()
        .gaps
        .push((base * 1_000, (base + 1_000) * 1_000, true));
    mock.state.lock().unwrap().gap_intervals.push(Some(SEC_MS));
    let dir = spool_dir();
    let config = mock_config(&mock, dir.clone());
    let (source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();

    // The durable cursor is behind the blocked window, so the exact trade is
    // replayed; rewriting the sealed window is the proof that closes the gap.
    source_tx
        .send(Ok(trade_message(history_trade(1, base, "1", "1"))))
        .await
        .unwrap();
    let snapshot = mock
        .wait_for(|state| {
            state.gaps.iter().any(|(start, end, open)| {
                *start == base * 1_000 && *end == (base + 1_000) * 1_000 && !*open
            })
        })
        .await;
    assert!(
        snapshot
            .gaps
            .iter()
            .rfind(|(start, end, _)| { *start == base * 1_000 && *end == (base + 1_000) * 1_000 })
            .is_some_and(|(_, _, open)| !*open),
        "repaired window left an open gap: {:?}",
        snapshot.gaps
    );
    let mut final_status = None;
    for _ in 0..300 {
        let status: Value = get_json(&service.addr, "/history/status").await.unwrap();
        if status["symbols"]["eurusd"]["authoritative_finality"] == true {
            final_status = Some(status);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let status = final_status.expect("gap close restored authoritative finality");
    assert_eq!(status["symbols"]["eurusd"]["input_incomplete"], false);
    assert_eq!(status["symbols"]["eurusd"]["lagging"], false);
    assert_eq!(status["symbols"]["eurusd"]["open_gap_count"], 0);

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn unrelated_durable_gap_holds_finality_after_full_replay() {
    let base = 1_735_689_600_000;
    let start_us = base * 1_000;
    let end_us = (base + 30_000) * 1_000;
    let mock = MockHistory::start(&[]).await;
    mock.state
        .lock()
        .unwrap()
        .gaps
        .push((start_us, end_us, true));
    let dir = spool_dir();
    let config = mock_config(&mock, dir.clone());
    let (source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    for trade in [
        history_trade(1, base, "1", "1"),
        history_trade(2, base + 2_000, "2", "2"),
    ] {
        source_tx.send(Ok(trade_message(trade))).await.unwrap();
    }
    mock.wait_for(|state| {
        [SEC_MS, MIN_MS, FIVE_MIN_MS].iter().all(|interval| {
            state
                .bars
                .contains_key(&(*interval, "eurusd".to_string(), base * 1_000))
        }) && state
            .bars
            .contains_key(&(SEC_MS, "eurusd".to_string(), (base + 2_000) * 1_000))
    })
    .await;

    // Replaying every retained trade does not prove that the frames lost
    // inside the unrelated range were recovered. The gap stays open and
    // finality stays held until an exact repair closes it.
    let status: Value = get_json(&service.addr, "/history/status").await.unwrap();
    assert_eq!(status["symbols"]["eurusd"]["input_incomplete"], true);
    assert_eq!(status["symbols"]["eurusd"]["lagging"], true);
    assert_eq!(status["symbols"]["eurusd"]["authoritative_finality"], false);
    assert_eq!(status["symbols"]["eurusd"]["open_gap_count"], 1);
    assert_eq!(
        status["symbols"]["eurusd"]["open_gaps"][0],
        serde_json::json!([start_us, end_us])
    );
    assert!(
        mock.snapshot()
            .gaps
            .iter()
            .any(|(start, end, open)| *start == start_us && *end == end_us && *open)
    );

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn benign_reconnect_does_not_hold_history_finality() {
    let mock = MockHistory::start(&[]).await;
    let dir = spool_dir();
    let config = mock_config(&mock, dir.clone());
    let (source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    let base = 1_735_689_600_000;
    source_tx
        .send(Ok(trade_message(history_trade(1, base, "1", "1"))))
        .await
        .unwrap();
    source_tx
        .send(Ok(watermark_message(base + 1_000)))
        .await
        .unwrap();
    mock.wait_for(|state| {
        state
            .state
            .as_ref()
            .is_some_and(|state| state.sealed_through_us == (base + 1_000) * 1_000)
    })
    .await;

    // The transport telling us it reconnected after a successful resync is a
    // liveness event. The preceding `Reconnect` already marked the history
    // incomplete if frames could have been missed.
    source_tx
        .send(Err(
            matchengine_marketdata::source::SourceError::reconnected("test", "resubscribed").into(),
        ))
        .await
        .unwrap();
    let mut later = watermark_message(base + 3_000);
    later.market_seq = 2;
    later.log_index = 2;
    source_tx.send(Ok(later)).await.unwrap();
    let mut observed = None;
    for _ in 0..300 {
        let status: Value = get_json(&service.addr, "/history/status").await.unwrap();
        if status["symbols"]["eurusd"]["event_watermark_ms"] == base + 3_000
            && status["symbols"]["eurusd"]["authoritative_finality"] == true
        {
            observed = Some(status);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let status = observed.expect("benign reconnect kept authoritative finality");
    assert_eq!(status["symbols"]["eurusd"]["input_incomplete"], false);
    assert_eq!(status["symbols"]["eurusd"]["lagging"], false);
    assert!(mock.snapshot().gaps.iter().all(|(_, _, open)| !*open));

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_second_loss_gets_its_own_durable_gap() {
    let mock = MockHistory::start(&[]).await;
    let dir = spool_dir();
    let config = mock_config(&mock, dir.clone());
    let (source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    let base = 1_735_689_600_000;
    source_tx
        .send(Ok(trade_message(history_trade(1, base, "1", "1"))))
        .await
        .unwrap();
    source_tx
        .send(Ok(watermark_message(base + 1_000)))
        .await
        .unwrap();
    source_tx
        .send(Ok(gap_message(base + 10_000)))
        .await
        .unwrap();
    let first = mock
        .wait_for(|state| state.gaps.iter().filter(|(_, _, open)| *open).count() >= 1)
        .await;
    let first_start = first
        .gaps
        .iter()
        .find(|(_, _, open)| *open)
        .map(|(start, _, _)| *start)
        .unwrap();

    // A later loss must not be folded into the first range: repairing the
    // first gap cannot prove that the second loss was recovered.
    let mut later = watermark_message(base + 20_000);
    later.market_seq = 2;
    later.log_index = 2;
    source_tx.send(Ok(later)).await.unwrap();
    let mut second_gap = gap_message(base + 30_000);
    second_gap.market_seq = 3;
    second_gap.log_index = 3;
    source_tx.send(Ok(second_gap)).await.unwrap();
    let snapshot = mock
        .wait_for(|state| {
            let mut starts: Vec<u64> = state
                .gaps
                .iter()
                .filter(|(_, _, open)| *open)
                .map(|(start, _, _)| *start)
                .collect();
            starts.sort_unstable();
            starts.dedup();
            starts.len() >= 2
        })
        .await;
    let mut starts: Vec<u64> = snapshot
        .gaps
        .iter()
        .filter(|(_, _, open)| *open)
        .map(|(start, _, _)| *start)
        .collect();
    starts.sort_unstable();
    starts.dedup();
    assert!(starts.contains(&first_start));
    assert!(starts.iter().any(|start| *start > first_start));

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn serves_exact_mark_and_index_klines_from_tdengine() {
    let Ok(url) = std::env::var("TDENGINE_URL") else {
        eprintln!("TDENGINE_URL unset; skipping TDengine mark history test");
        return;
    };
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let database = format!(
        "mdhist_price_{}_{}",
        std::process::id(),
        nanos % 1_000_000_000
    );
    let spec = SymbolSpec {
        symbol: "btcusdt-perp".to_string(),
        symbol_id: 0,
        base_asset: "BTC".to_string(),
        quote_asset: "USDT".to_string(),
    };
    let mut config = Config::for_test("127.0.0.1:0");
    config.history.enabled = true;
    config.history.url = url;
    config.history.database = database.clone();
    config.history.auto_create = true;
    config.history.keep_days = 365;
    config.history.replica = 1;
    config.history.vgroups = 1;
    let dir = spool_dir();
    config.history.spool_dir = dir.clone();
    config.symbols = vec![spec.clone()];

    let store = HistoryStore::new(&config.history).unwrap();
    let _ = store.drop_database().await;
    let (_source_tx, source) = ready_source(32);
    let service = start(config.clone(), vec![(spec, source)]).await.unwrap();
    let addr = service.addr.clone();

    let base_ms = (SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64)
        / 60_000
        * 60_000;
    for (offset_ms, mark, index) in [
        (0u64, "60000.123456789012345678", "59990.000000000000000001"),
        (
            1_000,
            "60005.000000000000000002",
            "59995.500000000000000003",
        ),
        (
            2_000,
            "59999.999999999999999999",
            "59989.999999999999999999",
        ),
    ] {
        store
            .upsert_price_tick(
                "btcusdt-perp",
                base_ms + offset_ms,
                mark.parse().unwrap(),
                index.parse().unwrap(),
            )
            .await
            .unwrap();
    }

    let mark_path = format!(
        "/fapi/v1/markPriceKlines?symbol=btcusdt-perp&interval=1m&startTime={base_ms}&limit=1"
    );
    let marks = get_json(&addr, &mark_path).await.unwrap();
    let marks = marks.as_array().unwrap();
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0][0], base_ms);
    assert_eq!(marks[0][1], "60000.123456789012345678");
    assert_eq!(marks[0][2], "60005.000000000000000002");
    assert_eq!(marks[0][3], "59999.999999999999999999");
    assert_eq!(marks[0][4], "59999.999999999999999999");
    assert_eq!(marks[0][5], "0");
    assert_eq!(marks[0][6], base_ms + 59_999);
    assert_eq!(marks[0][8], 3);

    let index_path =
        format!("/fapi/v1/indexPriceKlines?pair=BTCUSDT&interval=1m&startTime={base_ms}&limit=1");
    let indexes = get_json(&addr, &index_path).await.unwrap();
    let indexes = indexes.as_array().unwrap();
    assert_eq!(indexes[0][1], "59990.000000000000000001");
    assert_eq!(indexes[0][2], "59995.500000000000000003");
    assert_eq!(indexes[0][3], "59989.999999999999999999");
    assert_eq!(indexes[0][4], "59989.999999999999999999");
    assert_eq!(indexes[0][8], 3);

    // A 1s read exposes the individual observations.
    let seconds = get_json(
        &addr,
        &format!(
            "/fapi/v1/markPriceKlines?symbol=btcusdt-perp&interval=1s&startTime={base_ms}&limit=3"
        ),
    )
    .await
    .unwrap();
    let seconds = seconds.as_array().unwrap();
    assert_eq!(seconds.len(), 3);
    assert_eq!(seconds[1][1], "60005.000000000000000002");
    assert_eq!(seconds[2][4], "59999.999999999999999999");

    // With no window, the handler anchors on the newest stored tick. This is
    // the path that issues LAST(ts); MAX(ts) is rejected by TDengine.
    let default_rows = get_json(
        &addr,
        "/fapi/v1/markPriceKlines?symbol=btcusdt-perp&interval=1s&limit=3",
    )
    .await
    .unwrap();
    assert_eq!(default_rows.as_array().unwrap().len(), 3);

    service.shutdown().await;
    let _ = store.drop_database().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn tdengine_verifies_an_operator_managed_schema_without_writes() {
    let Ok(url) = std::env::var("TDENGINE_URL") else {
        eprintln!("TDENGINE_URL unset; skipping TDengine schema verification test");
        return;
    };
    let spec = SymbolSpec {
        symbol: "eurusd".to_string(),
        symbol_id: 0,
        base_asset: "EUR".to_string(),
        quote_asset: "USD".to_string(),
    };
    let database = test_database("mdhist_schema");
    let writer = HistoryConfig {
        url: url.clone(),
        database: database.clone(),
        auto_create: true,
        replica: 1,
        vgroups: 1,
        ..HistoryConfig::default()
    };
    let store = HistoryStore::new(&writer).unwrap();
    let _ = store.drop_database().await;
    store
        .ensure_schema(&writer, std::slice::from_ref(&spec))
        .await
        .unwrap();

    // The read-only gate verifies the same operator-managed schema without
    // issuing DDL/DML or depending on a lab-specific symbol table.
    let reader = HistoryConfig {
        url,
        database,
        read_only: true,
        auto_create: false,
        ..HistoryConfig::default()
    };
    store
        .verify_schema(&reader, std::slice::from_ref(&spec))
        .await
        .unwrap();
    store.drop_database().await.unwrap();
}

#[tokio::test]
async fn tdengine_shortened_keep_returns_410_and_rejects_a_longer_expectation() {
    let Ok(url) = std::env::var("TDENGINE_URL") else {
        eprintln!("TDENGINE_URL unset; skipping TDengine short-KEEP test");
        return;
    };
    let database = test_database("mdhist_keep");
    let spec = mock_spec();
    let writer = HistoryConfig {
        enabled: true,
        url: url.clone(),
        database: database.clone(),
        auto_create: true,
        keep_days: 3_650,
        replica: 1,
        vgroups: 1,
        ..HistoryConfig::default()
    };
    let store = HistoryStore::new(&writer).unwrap();
    let _ = store.drop_database().await;
    store
        .ensure_schema(&writer, std::slice::from_ref(&spec))
        .await
        .unwrap();
    assert_eq!(3_650, store.verified_retention().await.unwrap().keep_days);

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let now_us = now_ms * 1_000;
    let first_us = (now_ms - 60 * 86_400_000) * 1_000;
    let sealed_us = (now_ms - 2_000) * 1_000;
    store
        .sql(&format!(
            "INSERT INTO bar_state_eurusd VALUES \
             ({now_us}, {sealed_us}, {first_us}, 0, 0, 0, 0, 'keep-test', 1)"
        ))
        .await
        .unwrap();

    // Simulate an operator shortening the production ten-year retention to
    // thirty days. TDengine 3.3.6.13 accepts the shorter KEEP because it still
    // satisfies KEEP >= 3 * DURATION.
    store
        .sql(&format!("ALTER DATABASE {database} KEEP 30"))
        .await
        .unwrap();
    assert_eq!(30, store.verified_retention().await.unwrap().keep_days);

    let mut config = Config::for_test("127.0.0.1:0");
    config.history = HistoryConfig {
        enabled: true,
        read_only: true,
        url: url.clone(),
        database: database.clone(),
        auto_create: false,
        keep_days: 30,
        replica: 1,
        vgroups: 1,
        spool_dir: spool_dir(),
        ..HistoryConfig::default()
    };
    config.symbols = vec![spec.clone()];
    let (_source_tx, source) = ready_source(8);
    let service = start(config, vec![(spec.clone(), source)]).await.unwrap();
    let addr = service.addr.clone();

    // Forty days ago is inside the sixty-day listing history but outside the
    // shortened thirty-day KEEP. It must be 410, not synthetic empty bars.
    let expired_ms = now_ms - 40 * 86_400_000;
    let expired = format!("/klines?symbol=eurusd&interval=1s&startTime={expired_ms}&limit=1");
    let response = get_response(&addr, &expired).await.unwrap();
    assert_eq!(410, response.status);
    assert_eq!("30", response.headers.get("x-bar-retention-days").unwrap());
    let expired_bars = format!(
        "/bars?symbol=eurusd&interval=1s&startTimeUs={}&endTimeUs={}",
        expired_ms * 1_000,
        expired_ms * 1_000
    );
    let response = get_response(&addr, &expired_bars).await.unwrap();
    assert_eq!(410, response.status);

    // Older than the first stored event, not just older than KEEP: keep the
    // documented pre-listing empty response.
    let pre_listing_ms = now_ms - 70 * 86_400_000;
    let pre_listing =
        format!("/klines?symbol=eurusd&interval=1s&startTime={pre_listing_ms}&limit=1");
    let response = get_response(&addr, &pre_listing).await.unwrap();
    assert_eq!(200, response.status);
    assert_eq!(serde_json::json!([]), response.body);
    let pre_listing_bars = format!(
        "/bars?symbol=eurusd&interval=1s&startTimeUs={}&endTimeUs={}",
        pre_listing_ms * 1_000,
        pre_listing_ms * 1_000
    );
    let response = get_response(&addr, &pre_listing_bars).await.unwrap();
    assert_eq!(200, response.status);

    // A writer that expects the old, longer retention must refuse to start
    // against the shortened database.
    let stale_writer = HistoryConfig {
        url,
        database: database.clone(),
        auto_create: false,
        read_only: false,
        keep_days: 3_650,
        replica: 1,
        vgroups: 1,
        ..HistoryConfig::default()
    };
    assert!(
        store
            .verify_schema(&stale_writer, std::slice::from_ref(&spec))
            .await
            .is_err()
    );

    service.shutdown().await;
    store.drop_database().await.unwrap();
}

#[tokio::test]
async fn tdengine_database_duration_allows_one_day_keep() {
    let Ok(url) = std::env::var("TDENGINE_URL") else {
        eprintln!("TDENGINE_URL unset; skipping TDengine one-day-KEEP test");
        return;
    };
    let database = test_database("mdhist_keep1");
    let spec = mock_spec();
    let config = HistoryConfig {
        enabled: true,
        url,
        database: database.clone(),
        auto_create: true,
        keep_days: 1,
        replica: 1,
        vgroups: 1,
        ..HistoryConfig::default()
    };
    let store = HistoryStore::new(&config).unwrap();
    let _ = store.drop_database().await;
    // TDengine requires KEEP >= 3 * DURATION; the schema writer must build a
    // compatible duration for a one-day retention.
    store
        .ensure_schema(&config, std::slice::from_ref(&spec))
        .await
        .unwrap();
    assert_eq!(1, store.verified_retention().await.unwrap().keep_days);
    store.drop_database().await.unwrap();
}

#[tokio::test]
async fn tdengine_duplicate_now_replaces_rows_while_audit_rows_stay_distinct() {
    let Ok(url) = std::env::var("TDENGINE_URL") else {
        eprintln!("TDENGINE_URL unset; skipping TDengine duplicate-NOW test");
        return;
    };
    let database = test_database("mdhist_dup");
    let spec = mock_spec();
    let config = HistoryConfig {
        enabled: true,
        url,
        database: database.clone(),
        auto_create: true,
        keep_days: 30,
        replica: 1,
        vgroups: 1,
        ..HistoryConfig::default()
    };
    let store = HistoryStore::new(&config).unwrap();
    let _ = store.drop_database().await;
    store
        .ensure_schema(&config, std::slice::from_ref(&spec))
        .await
        .unwrap();
    let now_us = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64;

    // TDengine treats the primary timestamp as the row key: a second insert
    // at the same microsecond replaces the first row. This is the live
    // duplicate-NOW behavior the audit allocator must avoid.
    store
        .sql("CREATE TABLE IF NOT EXISTS duplicate_now (ts TIMESTAMP, v INT)")
        .await
        .unwrap();
    store
        .sql(&format!("INSERT INTO duplicate_now VALUES ({now_us}, 1)"))
        .await
        .unwrap();
    store
        .sql(&format!("INSERT INTO duplicate_now VALUES ({now_us}, 2)"))
        .await
        .unwrap();
    let rows = store
        .sql("SELECT ts, v FROM duplicate_now ORDER BY ts")
        .await
        .unwrap();
    assert_eq!(1, rows.len());
    assert_eq!(2, rows[0][1].as_u64().unwrap());

    // Rapidly written state/gap/revision rows use one monotonic allocator, so
    // none of them overwrite a sibling even when wall time does not advance.
    for rev in 0..4u64 {
        state::write_state(
            &store,
            "eurusd",
            now_us,
            now_us.saturating_sub(10 * 86_400_000_000),
            rev,
            0,
            0,
            0,
            "duplicate-now-test",
            rev + 1,
        )
        .await
        .unwrap();
        state::append_gap(
            &store,
            "eurusd",
            now_us + rev,
            now_us + rev + 1,
            true,
            None,
            state::GAP_REASON_FEED,
            "duplicate-now-test",
        )
        .await
        .unwrap();
        state::append_revision(
            &store,
            "eurusd",
            "1s",
            now_us + rev * 1_000,
            rev as u32,
            "{\"rev\":0}",
            "{\"rev\":1}",
            "dup-now-test",
        )
        .await
        .unwrap();
    }
    let state = store
        .sql("SELECT ts FROM bar_state_eurusd ORDER BY ts")
        .await
        .unwrap();
    let gaps = store
        .sql("SELECT ts FROM bar_gaps_eurusd ORDER BY ts")
        .await
        .unwrap();
    let revisions = store
        .sql("SELECT ts FROM bar_revisions_eurusd ORDER BY ts")
        .await
        .unwrap();
    assert_eq!(4, state.len());
    assert_eq!(4, gaps.len());
    assert_eq!(4, revisions.len());
    for rows in [state, gaps, revisions] {
        let mut seen = std::collections::HashSet::new();
        for row in rows {
            assert!(
                seen.insert(row[0].to_string()),
                "audit row timestamp was reused: {row:?}"
            );
        }
    }

    store.drop_database().await.unwrap();
}

#[tokio::test]
async fn tdengine_replica_three_schema_spans_three_dnodes() {
    let Ok(url) = std::env::var("TDENGINE_HA_URL") else {
        eprintln!("TDENGINE_HA_URL unset; skipping TDengine HA schema test");
        return;
    };
    let database = test_database("mdhist_ha");
    let spec = mock_spec();
    let config = HistoryConfig {
        enabled: true,
        url,
        database: database.clone(),
        auto_create: true,
        keep_days: 30,
        replica: 3,
        vgroups: 3,
        ..HistoryConfig::default()
    };
    let store = HistoryStore::new(&config).unwrap();
    let _ = store.drop_database().await;
    store
        .ensure_schema(&config, std::slice::from_ref(&spec))
        .await
        .unwrap();

    let meta = store
        .sql(&format!(
            "SELECT `replica`, `vgroups` FROM information_schema.ins_databases WHERE name='{database}'"
        ))
        .await
        .unwrap();
    assert_eq!(1, meta.len());
    assert_eq!(3, meta[0][0].as_u64().unwrap());
    assert_eq!(3, meta[0][1].as_u64().unwrap());

    let vnodes = store.sql("SHOW VNODES").await.unwrap();
    let mut dnodes = std::collections::BTreeSet::new();
    let mut groups: std::collections::BTreeMap<u64, usize> = std::collections::BTreeMap::new();
    for row in vnodes {
        if row.get(2).and_then(Value::as_str) != Some(database.as_str()) {
            continue;
        }
        let dnode = row[0].as_u64().unwrap();
        let group = row[1].as_u64().unwrap();
        dnodes.insert(dnode);
        *groups.entry(group).or_default() += 1;
    }
    assert_eq!(
        3,
        dnodes.len(),
        "replicas must span three dnodes: {groups:?}"
    );
    assert_eq!(3, groups.len(), "three vgroups requested: {groups:?}");
    assert!(
        groups.values().all(|replicas| *replicas == 3),
        "every vgroup must have three replicas: {groups:?}"
    );

    let ts_ms = current_ms();
    let mut row = BarRow::new(ts_ms * 1_000);
    row.apply_trade(&history_trade(1, ts_ms, "1.25", "2"));
    row.sealed = true;
    row.seq = 1;
    store
        .upsert(MIN_MS, "eurusd", std::slice::from_ref(&row))
        .await
        .unwrap();
    let bars = store
        .bars(MIN_MS, "eurusd", row.ts_us, row.ts_us + MIN_MS * 1_000)
        .await
        .unwrap();
    assert_eq!(1, bars.len());
    assert_eq!(row.close, bars[0].close);

    store.drop_database().await.unwrap();
}

#[tokio::test]
async fn tdengine_non_utc_server_keeps_utc_interval_windows() {
    let Ok(url) = std::env::var("TDENGINE_TZ_URL") else {
        eprintln!("TDENGINE_TZ_URL unset; skipping TDengine non-UTC interval test");
        return;
    };
    let database = test_database("mdhist_tz");
    let spec = mock_spec();
    let config = HistoryConfig {
        enabled: true,
        url,
        database: database.clone(),
        auto_create: true,
        keep_days: 30,
        replica: 1,
        vgroups: 1,
        ..HistoryConfig::default()
    };
    let store = HistoryStore::new(&config).unwrap();
    let _ = store.drop_database().await;
    store
        .ensure_schema(&config, std::slice::from_ref(&spec))
        .await
        .unwrap();
    let zone = store.sql("SELECT timezone()").await.unwrap();
    let zone = zone[0][0].as_str().unwrap_or_default();
    assert!(
        !zone.to_ascii_uppercase().contains("UTC"),
        "TDENGINE_TZ_URL must point at a non-UTC server: {zone}"
    );

    // 2026-12-01 00:00:00Z through the last second of that UTC day.
    let day_ms = 86_400_000u64;
    let base_ms = 1_796_083_200_000u64;
    let mut rows = Vec::new();
    for (seq, offset_ms) in [
        (1u64, 0u64),
        (2, 30 * 60_000),
        (3, 12 * 3_600_000),
        (4, day_ms - 1_000),
    ] {
        let mut row = BarRow::new((base_ms + offset_ms) * 1_000);
        row.apply_trade(&history_trade(seq, base_ms + offset_ms, "1.25", "1"));
        row.sealed = true;
        row.seq = seq;
        rows.push(row);
    }
    store.upsert(MIN_MS, "eurusd", &rows).await.unwrap();

    // 24h is a fixed-width UTC window even when the TDengine server itself is
    // not UTC; a calendar `1d` query would anchor at local midnight instead.
    let bars = store
        .rollup(
            day_ms,
            MIN_MS,
            "eurusd",
            base_ms * 1_000,
            (base_ms + day_ms) * 1_000,
        )
        .await
        .unwrap();
    assert_eq!(1, bars.len(), "24h rollup split at a non-UTC boundary");
    assert_eq!(base_ms * 1_000, bars[0].ts_us);
    let local_days = store
        .sql(&format!(
            "SELECT _wstart AS ts, COUNT(*) FROM bars_1m_eurusd \
             WHERE ts >= {} AND ts < {} INTERVAL(1d)",
            base_ms * 1_000,
            (base_ms + day_ms) * 1_000
        ))
        .await
        .unwrap();
    assert!(
        local_days.len() > 1,
        "non-UTC server did not use local calendar days: {local_days:?}"
    );

    store.drop_database().await.unwrap();
}

async fn sql_post(client: &reqwest::Client, url: &str, sql: &str) -> Value {
    let response = client
        .post(url)
        .basic_auth("root", Some("taosdata"))
        .body(sql.to_string())
        .send()
        .await
        .unwrap();
    let body: Value = response.json().await.unwrap();
    assert_eq!(
        0,
        body["code"].as_i64().unwrap(),
        "SQL failed: {sql}: {body}"
    );
    body
}

#[tokio::test]
async fn tdengine_upgrades_a_legacy_gap_stable() {
    let Ok(url) = std::env::var("TDENGINE_URL") else {
        eprintln!("TDENGINE_URL unset; skipping TDengine gap-schema test");
        return;
    };
    let base = url.trim_end_matches('/');
    let client = reqwest::Client::new();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let database = format!(
        "mdhist_gap_{}_{}",
        std::process::id(),
        nanos % 1_000_000_000
    );
    sql_post(
        &client,
        &format!("{base}/rest/sql"),
        &format!(
            "CREATE DATABASE {database} PRECISION 'us' KEEP 3650 VGROUPS 1 REPLICA 1 \
             CACHEMODEL 'last_row'"
        ),
    )
    .await;
    // The pre-#16 schema has no interval/reason/detail columns.
    sql_post(
        &client,
        &format!("{base}/rest/sql/{database}"),
        "CREATE STABLE bar_gaps (ts TIMESTAMP, gap_start TIMESTAMP, gap_end TIMESTAMP, \
         open BOOL) TAGS (symbol VARCHAR(32))",
    )
    .await;
    sql_post(
        &client,
        &format!("{base}/rest/sql/{database}"),
        "CREATE TABLE bar_gaps_eurusd USING bar_gaps TAGS ('eurusd')",
    )
    .await;

    let config = HistoryConfig {
        url: base.to_string(),
        database: database.clone(),
        auto_create: true,
        ..HistoryConfig::default()
    };
    let store = HistoryStore::new(&config).unwrap();
    let spec = SymbolSpec {
        symbol: "eurusd".to_string(),
        symbol_id: 0,
        base_asset: "EUR".to_string(),
        quote_asset: "USD".to_string(),
    };
    store
        .ensure_schema(&config, std::slice::from_ref(&spec))
        .await
        .unwrap();

    let described = sql_post(
        &client,
        &format!("{base}/rest/sql/{database}"),
        "DESCRIBE bar_gaps",
    )
    .await;
    let columns: Vec<&str> = described["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row[0].as_str())
        .collect();
    for expected in ["i", "reason", "detail"] {
        assert!(
            columns.contains(&expected),
            "gap column {expected} missing after migration: {columns:?}"
        );
    }

    state::append_gap(
        &store,
        "eurusd",
        1_000,
        2_000,
        true,
        Some(SEC_MS),
        state::GAP_REASON_LOCAL,
        "migration test",
    )
    .await
    .unwrap();
    state::append_gap(
        &store,
        "eurusd",
        3_000,
        4_000,
        true,
        None,
        state::GAP_REASON_FEED,
        "feed wide",
    )
    .await
    .unwrap();
    let gaps = state::load_gaps(&store, "eurusd").await.unwrap();
    assert_eq!(2, gaps.len());
    let scoped = gaps
        .iter()
        .find(|gap| gap.interval_ms == Some(SEC_MS))
        .expect("interval-scoped gap");
    assert_eq!(state::GAP_REASON_LOCAL, scoped.reason);
    assert_eq!("migration test", scoped.detail);
    let global = gaps
        .iter()
        .find(|gap| gap.interval_ms.is_none())
        .expect("feed-wide gap");
    assert_eq!(state::GAP_REASON_FEED, global.reason);
    assert_eq!("feed wide", global.detail);

    sql_post(
        &client,
        &format!("{base}/rest/sql"),
        &format!("DROP DATABASE IF EXISTS {database}"),
    )
    .await;
}

#[tokio::test]
async fn dynamic_symbol_add_materializes_bars_and_retirement_keeps_rows() {
    let mock = MockHistory::start(&[]).await;
    let dir = spool_dir();
    let config = mock_config(&mock, dir);
    let static_spec = mock_spec();
    let shared = Arc::new(Mutex::new(SharedState::default()));
    let mut shared_by_symbol = HashMap::new();
    shared_by_symbol.insert(static_spec.symbol.clone(), shared);
    let registry = Arc::new(Mutex::new(Registry::default()));
    let stats = Arc::new(Stats::default());
    let (_stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let health = Arc::new(TaskHealth::new());
    let runtime = matchengine_marketdata::history::runtime::start(
        config.history.clone(),
        &[static_spec],
        shared_by_symbol,
        registry,
        stats,
        stop_rx,
        health,
    )
    .await
    .expect("history runtime");

    let dynamic = SymbolSpec {
        symbol: "dynusd".to_string(),
        symbol_id: 7,
        base_asset: "DYN".to_string(),
        quote_asset: "USD".to_string(),
    };
    let dynamic_shared = Arc::new(Mutex::new(SharedState::default()));
    let (reply, ack) = tokio::sync::oneshot::channel();
    runtime
        .control
        .send(HistoryControl::AddSymbol {
            spec: dynamic.clone(),
            shared: dynamic_shared,
            owns: Arc::new(AtomicBool::new(true)),
            bootstrap: false,
            reply,
        })
        .await
        .expect("control channel");
    ack.await.expect("add acknowledgement").expect("add symbol");

    let base = 1_735_689_600_000;
    let mut trade = history_trade(1, base + 1_000, "2.0", "0.5");
    trade.symbol = dynamic.symbol.clone();
    trade.symbol_id = u64::from(dynamic.symbol_id);
    runtime
        .tx
        .send(HistoryEvent::Trade(trade))
        .await
        .expect("trade event");
    runtime
        .tx
        .send(HistoryEvent::Watermark {
            symbol: dynamic.symbol.clone(),
            ts_ms: base + 60_000,
        })
        .await
        .expect("watermark event");
    mock.wait_for(|state| {
        state
            .bars
            .contains_key(&(SEC_MS, "dynusd".to_string(), (base + 1_000) * 1_000))
    })
    .await;

    let (reply, ack) = tokio::sync::oneshot::channel();
    runtime
        .control
        .send(HistoryControl::RemoveSymbol {
            symbol: dynamic.symbol.clone(),
            reply,
        })
        .await
        .expect("control channel");
    ack.await.expect("remove acknowledgement");

    let snapshot = mock.snapshot();
    assert!(
        snapshot
            .bars
            .contains_key(&(SEC_MS, "dynusd".to_string(), (base + 1_000) * 1_000)),
        "retired symbol keeps its durable rows"
    );
    runtime.shutdown().await;
}

#[tokio::test]
async fn discovery_file_adds_a_symbol_with_dynamic_history_and_retires_it() {
    let mock = MockHistory::start(&[]).await;
    let dir = spool_dir();
    let mut config = Config::for_discovery_test("127.0.0.1:0");
    config.history.enabled = true;
    config.history.url = mock.url.clone();
    config.history.database = "mock_bars".to_string();
    config.history.auto_create = true;
    config.history.batch_rows = 1;
    config.history.seal_lag_ms = 0;
    config.history.spool_dir = dir.clone();
    config.history.rest_tail_enabled = false;

    let registration_dir = std::env::temp_dir().join(format!(
        "md-discovery-history-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(&registration_dir).unwrap();
    let registration_path = registration_dir.join("registrations.json");
    let factory = Arc::new(DiscoveryFactory::default());
    config.discovery = DiscoveryConfig {
        enabled: true,
        cell: "test-cell".to_string(),
        file: Some(registration_path.clone()),
        source_factory: Some(factory.clone()),
        ttl_ms: 300,
        grace_ms: 600,
        file_poll_ms: 50,
        max_symbols: 8,
        ..DiscoveryConfig::default()
    };
    let running = start(config, Vec::new()).await.expect("service start");

    std::fs::write(
        &registration_path,
        serde_json::to_vec(&vec![discovery_registration("dynusd", 7)]).unwrap(),
    )
    .unwrap();
    wait_for_live_symbol(&running.addr, "dynusd").await;

    let source = factory.sender("dynusd");
    let base = 1_735_689_600_000;
    let mut trade = history_trade(1, base + 1_000, "2.0", "0.5");
    trade.symbol = "dynusd".to_string();
    trade.symbol_id = 7;
    let mut message = trade_message(trade);
    message.symbol_id = 7;
    source.send(Ok(message)).await.unwrap();
    let mut watermark = watermark_message(base + 60_000);
    watermark.symbol_id = 7;
    source.send(Ok(watermark)).await.unwrap();

    mock.wait_for(|state| {
        state
            .bars
            .contains_key(&(SEC_MS, "dynusd".to_string(), (base + 1_000) * 1_000))
    })
    .await;

    let klines = format!(
        "/klines?symbol=dynusd&interval=1s&startTime={}&limit=1",
        base + 1_000
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(response) = get_response(&running.addr, &klines).await
            && response.status == 200
            && response
                .body
                .as_array()
                .is_some_and(|rows| !rows.is_empty())
        {
            break;
        }
        let last = get_response(&running.addr, &klines).await;
        let statements: Vec<String> = mock
            .snapshot()
            .statements
            .iter()
            .filter(|statement| statement.contains("CAST(open AS VARCHAR)"))
            .rev()
            .take(3)
            .cloned()
            .collect();
        assert!(
            tokio::time::Instant::now() < deadline,
            "dynamic symbol klines never appeared: {last:?}; recent SQL: {statements:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let status = get_response(&running.addr, "/history/status")
        .await
        .expect("history status");
    assert_eq!(200, status.status);
    assert!(
        status.body["symbols"].get("dynusd").is_some(),
        "dynamic symbol is in the history catalogue: {}",
        status.body
    );

    std::fs::write(&registration_path, b"[]").unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let info = get_response(&running.addr, "/info").await.expect("info");
        let absent = info.body["symbols"]
            .as_array()
            .is_some_and(|symbols| symbols.iter().all(|entry| entry["symbol"] != "dynusd"));
        if absent {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "retired symbol never left /info"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let retired = get_response(&running.addr, &klines)
        .await
        .expect("retired klines");
    assert_eq!(200, retired.status);
    assert!(
        retired.body.as_array().is_some_and(|rows| !rows.is_empty()),
        "retired symbol keeps durable history: {}",
        retired.body
    );

    running.shutdown().await;
    std::fs::remove_dir_all(registration_dir).ok();
}

#[tokio::test]
async fn discovery_read_only_serves_klines_for_discovered_symbol() {
    let base = 1_735_689_600_000u64;
    let mut bar = BarRow::new((base + 1_000) * 1_000);
    bar.apply_trade(&history_trade(1, base + 1_000, "2.0", "0.5"));
    bar.seq = 1;
    bar.sealed = true;
    let mock = MockHistory::start(&[]).await;
    {
        let mut guard = mock.state.lock().unwrap();
        guard
            .bars
            .insert((SEC_MS, "dynusd".to_string(), bar.ts_us), bar.clone());
        guard.state = Some(BarState {
            sealed_through_us: (base + 2_000) * 1_000,
            first_ts_us: bar.ts_us,
            last_log: 1,
            ..BarState::default()
        });
    }
    let dir = spool_dir();
    let mut config = Config::for_discovery_test("127.0.0.1:0");
    config.history.enabled = true;
    config.history.read_only = true;
    config.history.url = mock.url.clone();
    config.history.database = "mock_bars".to_string();
    config.history.auto_create = true;
    config.history.batch_rows = 1;
    config.history.seal_lag_ms = 0;
    config.history.spool_dir = dir.clone();
    config.history.rest_tail_enabled = false;

    let registration_dir = std::env::temp_dir().join(format!(
        "md-discovery-readonly-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(&registration_dir).unwrap();
    let registration_path = registration_dir.join("registrations.json");
    let factory = Arc::new(DiscoveryFactory::default());
    config.discovery = DiscoveryConfig {
        enabled: true,
        cell: "test-cell".to_string(),
        file: Some(registration_path.clone()),
        source_factory: Some(factory),
        ttl_ms: 300,
        grace_ms: 600,
        file_poll_ms: 50,
        max_symbols: 8,
        ..DiscoveryConfig::default()
    };
    let running = start(config, Vec::new()).await.expect("service start");
    std::fs::write(
        &registration_path,
        serde_json::to_vec(&vec![discovery_registration("dynusd", 7)]).unwrap(),
    )
    .unwrap();
    wait_for_live_symbol(&running.addr, "dynusd").await;

    let klines = format!(
        "/klines?symbol=dynusd&interval=1s&startTime={}&endTime={}&limit=1",
        base + 1_000,
        base + 2_000
    );
    let response = get_response(&running.addr, &klines)
        .await
        .expect("read-only klines response");
    assert_eq!(200, response.status, "{:?}", response.body);
    let rows = response.body.as_array().expect("klines array");
    assert_eq!(1, rows.len(), "{rows:?}");
    assert_eq!(base + 1_000, rows[0][0].as_u64().unwrap());

    let status = get_response(&running.addr, "/history/status")
        .await
        .expect("history status");
    assert_eq!(200, status.status);
    assert!(
        status.body["symbols"].get("dynusd").is_some(),
        "read-only history status lists the discovered symbol: {}",
        status.body
    );
    let discovery = get_response(&running.addr, "/discovery/status")
        .await
        .expect("discovery status");
    assert_eq!(
        Some(false),
        discovery.body["symbols"]["dynusd"]["history_ready"].as_bool(),
        "a read-only replica still delegates writer readiness to the writer: {}",
        discovery.body["symbols"]["dynusd"]
    );

    running.shutdown().await;
    std::fs::remove_dir_all(registration_dir).ok();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn discovery_multi_replica_restart_hands_over_the_history_lease() {
    let mock = MockHistory::start(&[]).await;
    let lease = mock_lease_api().await;
    let registration_dir = std::env::temp_dir().join(format!(
        "md-discovery-lease-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(&registration_dir).unwrap();
    let registration_path = registration_dir.join("registrations.json");
    std::fs::write(
        &registration_path,
        serde_json::to_vec(&vec![discovery_registration("dynusd", 7)]).unwrap(),
    )
    .unwrap();

    let make_config = |identity: &str, spool: &str, factory: &Arc<DiscoveryFactory>| {
        let mut config = Config::for_discovery_test("127.0.0.1:0");
        config.history.enabled = true;
        config.history.url = mock.url.clone();
        config.history.database = "mock_bars".to_string();
        config.history.auto_create = true;
        config.history.batch_rows = 1;
        config.history.seal_lag_ms = 0;
        config.history.spool_dir = spool.to_string();
        config.history.rest_tail_enabled = false;
        config.history.lease_name_prefix = Some("history".to_string());
        config.history.lease_namespace = "test".to_string();
        config.history.lease_identity = identity.to_string();
        config.history.lease_endpoint = Some(lease.url.clone());
        config.history.lease_ttl_secs = 5;
        config.history.lease_renew_ms = 1_000;
        config.discovery = DiscoveryConfig {
            enabled: true,
            cell: "test-cell".to_string(),
            file: Some(registration_path.clone()),
            source_factory: Some(factory.clone()),
            ttl_ms: 300,
            grace_ms: 600,
            file_poll_ms: 50,
            max_symbols: 8,
            ..DiscoveryConfig::default()
        };
        config
    };

    let factory_a = Arc::new(DiscoveryFactory::default());
    let service_a = start(
        make_config("writer-a", &spool_dir(), &factory_a),
        Vec::new(),
    )
    .await
    .expect("replica A start");
    wait_for_live_symbol_with_status(&service_a.addr, "dynusd").await;
    wait_lease_holder(&lease.state, "history-dynusd", "writer-a").await;

    let source_a = factory_a.sender("dynusd");
    let base = 1_735_689_600_000;
    let mut trade = history_trade(1, base + 1_000, "2.0", "0.5");
    trade.symbol = "dynusd".to_string();
    trade.symbol_id = 7;
    let mut message = trade_message(trade);
    message.symbol_id = 7;
    source_a.send(Ok(message)).await.unwrap();
    let mut watermark = watermark_message(base + 60_000);
    watermark.symbol_id = 7;
    source_a.send(Ok(watermark)).await.unwrap();
    mock.wait_for(|state| {
        state
            .bars
            .contains_key(&(SEC_MS, "dynusd".to_string(), (base + 1_000) * 1_000))
    })
    .await;

    let factory_b = Arc::new(DiscoveryFactory::default());
    let service_b = start(
        make_config("writer-b", &spool_dir(), &factory_b),
        Vec::new(),
    )
    .await
    .expect("replica B start");
    wait_for_live_symbol(&service_b.addr, "dynusd").await;
    assert_eq!(
        lease_holder(&lease.state, "history-dynusd").as_deref(),
        Some("writer-a"),
        "the standby replica must not steal a live lease"
    );

    // The standby replica consumes the same feed while A owns the Lease. It
    // must keep its builder warm without writing bars or gap rows until it
    // actually owns the symbol.
    let source_b = factory_b.sender("dynusd");
    let mut trade = history_trade(2, base + 120_000, "3.0", "0.25");
    trade.symbol = "dynusd".to_string();
    trade.symbol_id = 7;
    let mut message = trade_message(trade.clone());
    message.symbol_id = 7;
    source_b.send(Ok(message)).await.unwrap();
    let mut watermark = watermark_message(base + 180_000);
    watermark.symbol_id = 7;
    source_b.send(Ok(watermark)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    let standby = mock.snapshot();
    assert!(
        !standby
            .bars
            .contains_key(&(SEC_MS, "dynusd".to_string(), (base + 120_000) * 1_000)),
        "standby replica wrote a historical bar without owning the Lease"
    );
    assert!(
        standby.gaps.is_empty(),
        "standby replica wrote gap rows without owning the Lease: {:?}",
        standby.gaps
    );

    // The owner writes the same trade; after A shuts down, B takes over and
    // writes the next bar.
    let mut owner_trade = trade;
    owner_trade.log_index = 2;
    let mut message = trade_message(owner_trade);
    message.symbol_id = 7;
    source_a.send(Ok(message)).await.unwrap();
    let mut watermark = watermark_message(base + 180_000);
    watermark.symbol_id = 7;
    source_a.send(Ok(watermark)).await.unwrap();
    mock.wait_for(|state| {
        state
            .bars
            .contains_key(&(SEC_MS, "dynusd".to_string(), (base + 120_000) * 1_000))
    })
    .await;

    service_a.shutdown().await;
    wait_lease_holder(&lease.state, "history-dynusd", "writer-b").await;

    let mut trade = history_trade(3, base + 240_000, "4.0", "0.5");
    trade.symbol = "dynusd".to_string();
    trade.symbol_id = 7;
    let mut message = trade_message(trade);
    message.symbol_id = 7;
    source_b.send(Ok(message)).await.unwrap();
    let mut watermark = watermark_message(base + 300_000);
    watermark.symbol_id = 7;
    source_b.send(Ok(watermark)).await.unwrap();
    mock.wait_for(|state| {
        state
            .bars
            .contains_key(&(SEC_MS, "dynusd".to_string(), (base + 240_000) * 1_000))
    })
    .await;

    service_b.shutdown().await;
    std::fs::remove_dir_all(registration_dir).ok();
}

#[tokio::test]
async fn dynamic_add_over_existing_history_records_a_discovery_gap() {
    let mock = MockHistory::start(&[]).await;
    let base = 1_735_689_600_000;
    let dir = spool_dir();
    let config = mock_config(&mock, dir);
    let static_spec = mock_spec();
    let shared = Arc::new(Mutex::new(SharedState::default()));
    let mut shared_by_symbol = HashMap::new();
    shared_by_symbol.insert(static_spec.symbol.clone(), shared);
    let registry = Arc::new(Mutex::new(Registry::default()));
    let stats = Arc::new(Stats::default());
    let (_stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let health = Arc::new(TaskHealth::new());
    let runtime = matchengine_marketdata::history::runtime::start(
        config.history.clone(),
        &[static_spec],
        shared_by_symbol,
        registry,
        stats,
        stop_rx,
        health,
    )
    .await
    .expect("history runtime");
    // Seed durable state after startup: the startup checkpoint writes the
    // static symbol's (empty) bar_state through the shared mock slot.
    {
        let mut state = mock.state.lock().unwrap();
        state.state = Some(BarState {
            sealed_through_us: base * 1_000,
            first_ts_us: base * 1_000,
            revision: 0,
            repair_floor_seq: 0,
            last_log: 1,
            last_ord: 0,
            writer_epoch: "old-writer".to_string(),
            fence: 1,
        });
    }

    let dynamic = SymbolSpec {
        symbol: "dynusd".to_string(),
        symbol_id: 7,
        base_asset: "DYN".to_string(),
        quote_asset: "USD".to_string(),
    };
    let (reply, ack) = tokio::sync::oneshot::channel();
    runtime
        .control
        .send(HistoryControl::AddSymbol {
            spec: dynamic,
            shared: Arc::new(Mutex::new(SharedState::default())),
            owns: Arc::new(AtomicBool::new(true)),
            bootstrap: false,
            reply,
        })
        .await
        .expect("control channel");
    ack.await.expect("ack").expect("add symbol");

    let snapshot = mock.snapshot();
    assert!(
        snapshot
            .gaps
            .iter()
            .any(|(start, _, open)| *start == base * 1_000 && *open),
        "dynamic discovery over durable history records an open gap: {:?}",
        snapshot.gaps
    );
    runtime.shutdown().await;
}

#[tokio::test]
async fn bootstrap_dynamic_add_resumes_history_without_a_discovery_gap() {
    let mock = MockHistory::start(&[]).await;
    let base = 1_735_689_600_000;
    let dir = spool_dir();
    let config = mock_config(&mock, dir);
    let runtime = matchengine_marketdata::history::runtime::start(
        config.history.clone(),
        &[],
        HashMap::new(),
        Arc::new(Mutex::new(Registry::default())),
        Arc::new(Stats::default()),
        tokio::sync::watch::channel(false).1,
        Arc::new(TaskHealth::new()),
    )
    .await
    .expect("history runtime");
    {
        let mut state = mock.state.lock().unwrap();
        state.state = Some(BarState {
            sealed_through_us: base * 1_000,
            first_ts_us: base * 1_000,
            last_log: 1,
            last_ord: 0,
            writer_epoch: "old-writer".to_string(),
            fence: 1,
            ..BarState::default()
        });
    }
    let dynamic = SymbolSpec {
        symbol: "dynusd".to_string(),
        symbol_id: 7,
        base_asset: "DYN".to_string(),
        quote_asset: "USD".to_string(),
    };
    let (reply, ack) = tokio::sync::oneshot::channel();
    runtime
        .control
        .send(HistoryControl::AddSymbol {
            spec: dynamic,
            shared: Arc::new(Mutex::new(SharedState::default())),
            owns: Arc::new(AtomicBool::new(true)),
            bootstrap: true,
            reply,
        })
        .await
        .expect("control channel");
    ack.await.expect("ack").expect("add symbol");
    let snapshot = mock.snapshot();
    assert!(
        snapshot.gaps.is_empty(),
        "bootstrap discovery resumes durable history without a gap: {:?}",
        snapshot.gaps
    );
    runtime.shutdown().await;
}

#[tokio::test]
async fn tdengine_timeout_and_circuit_breaker_back_off_and_recover() {
    let mock = MockHistory::start(&[]).await;
    mock.delay_ms.store(300, Ordering::SeqCst);
    let mut config = HistoryConfig {
        url: mock.url.clone(),
        database: "mock_bars".to_string(),
        query_timeout_ms: 50,
        retry_ms: 30,
        retry_max_ms: 120,
        failure_threshold: 2,
        ..HistoryConfig::default()
    };
    let store = HistoryStore::new(&config).unwrap();
    let first = store.sql("SELECT SERVER_VERSION()").await.unwrap_err();
    assert_eq!(first.kind(), std::io::ErrorKind::TimedOut, "{first}");
    let health = store.health();
    assert_eq!(health.timed_out, 1);
    assert_eq!(health.total_failures, 1);
    assert!(!health.circuit_open);

    let second = store.sql("SELECT SERVER_VERSION()").await.unwrap_err();
    assert_eq!(second.kind(), std::io::ErrorKind::TimedOut, "{second}");
    let health = store.health();
    assert_eq!(health.timed_out, 2);
    assert!(health.circuit_open);
    assert!(health.open_until_ms.is_some());

    let before = mock.snapshot().statements.len();
    let rejected = store.sql("SELECT SERVER_VERSION()").await.unwrap_err();
    assert!(rejected.to_string().contains("circuit open"), "{rejected}");
    let health = store.health();
    assert_eq!(health.rejected, 1);
    assert_eq!(before, mock.snapshot().statements.len());

    // After the backoff, a single half-open probe is admitted; once the store
    // answers again the breaker closes.
    tokio::time::sleep(Duration::from_millis(80)).await;
    mock.delay_ms.store(0, Ordering::SeqCst);
    let rows = store.sql("SELECT SERVER_VERSION()").await.unwrap();
    assert_eq!(rows.len(), 1);
    let health = store.health();
    assert!(!health.circuit_open);
    assert_eq!(health.consecutive_failures, 0);
    assert_eq!(health.last_error, None);
    assert!(health.total_successes >= 1);

    // `sql_retry` performs bounded transient retries with backoff; a memory
    // exhaustion response is not retried forever.
    mock.fail_memory.store(true, Ordering::SeqCst);
    let mut retry_config = config.clone();
    retry_config.failure_threshold = 10;
    let retry_store = HistoryStore::new(&retry_config).unwrap();
    let statements_before = mock.snapshot().statements.len();
    let error = retry_store
        .sql_retry("SELECT SERVER_VERSION()", 3)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("1850"), "{error}");
    assert!(mock.snapshot().statements.len() >= statements_before + 3);
    config.failure_threshold = 2;
}

#[tokio::test]
async fn tdengine_outage_surfaces_health_ready_and_recovers_without_bar_loss() {
    let mock = MockHistory::start(&[]).await;
    let dir = spool_dir();
    let mut config = mock_config(&mock, dir.clone());
    config.history.retry_ms = 50;
    config.history.retry_max_ms = 200;
    config.history.query_timeout_ms = 200;
    config.history.failure_threshold = 2;
    config.history.state_prune_interval_secs = 1;
    config.heartbeat_timeout = Duration::from_secs(300);
    let (source_tx, source) = ready_source(64);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    let addr = service.addr.clone();
    let base = 1_735_689_600_000u64;

    source_tx
        .send(Ok(trade_message(history_trade(1, base, "1", "1"))))
        .await
        .unwrap();
    mock.wait_for(|state| {
        [SEC_MS, MIN_MS, FIVE_MIN_MS].iter().all(|interval| {
            state
                .bars
                .contains_key(&(*interval, "eurusd".to_string(), base * 1_000))
        })
    })
    .await;
    // Wait for the feed-generation snapshot to make the symbol ready.
    let mut initially_ready = false;
    for _ in 0..100 {
        if let Some(response) = get_response(&addr, "/ready").await
            && response.status == 200
        {
            initially_ready = true;
            assert_eq!(response.body["history"]["ready"], true);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(initially_ready, "/ready never became 200 before outage");

    mock.fail_memory.store(true, Ordering::SeqCst);
    let extra = 12u64;
    for index in 0..extra {
        let seq = index + 2;
        let ts_ms = base + 1_000 + index * 1_000;
        source_tx
            .send(Ok(trade_message(history_trade(seq, ts_ms, "1.1", "1"))))
            .await
            .unwrap();
    }

    let mut opened = None;
    for _ in 0..200 {
        if let Some(response) = get_response(&addr, "/health").await
            && response.body["history"]["circuit_open"] == true
        {
            opened = Some(response);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let health = opened.expect("breaker never opened during TDengine outage");
    assert_eq!(health.status, 200, "liveness stays up while spooling");
    assert_eq!(health.body["status"], "degraded");
    assert_eq!(health.body["history"]["store_available"], false);
    assert_eq!(health.body["history"]["ready"], false);
    assert!(
        health.body["history"]["store"]["total_failures"]
            .as_u64()
            .unwrap()
            >= 2
    );
    let ready = get_response(&addr, "/ready").await.unwrap();
    assert_eq!(ready.status, 503);
    assert_eq!(ready.body["ready"], false);
    assert_eq!(ready.body["history"]["ready"], false);
    // The breaker can enter a half-open probe between /health and /metrics.
    // Observe an open interval on each endpoint while the outage is active.
    let metrics = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(metrics) = get_json(&addr, "/metrics").await
                && metrics["history"]["circuit_open"] == true
            {
                break metrics;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("metrics never reported the open history circuit");
    assert_eq!(metrics["history"]["degraded"], true);
    assert_eq!(metrics["history_dropped_events"], 0);

    // Every trade consumed during the outage is durable in the local spool
    // before the store recovers, so eviction/restart can rewind from it.
    let mut spooled_lines = 0usize;
    for _ in 0..100 {
        spooled_lines = 0;
        if let Ok(entries) = std::fs::read_dir(std::path::PathBuf::from(&dir).join("eurusd")) {
            for entry in entries.flatten() {
                if entry.path().extension().and_then(|value| value.to_str()) == Some("trades")
                    && let Ok(text) = std::fs::read_to_string(entry.path())
                {
                    spooled_lines += text.lines().filter(|line| !line.trim().is_empty()).count();
                }
            }
        }
        if spooled_lines >= (extra + 1) as usize {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        spooled_lines >= (extra + 1) as usize,
        "outage trades were not spooled: {spooled_lines}"
    );

    // The breaker must stop the per-symbol query fan-out while TDengine is
    // exhausted; only bounded half-open probes may hit the store.
    let before = mock.snapshot().statements.len();
    tokio::time::sleep(Duration::from_millis(600)).await;
    let after = mock.snapshot().statements.len();
    assert!(
        after.saturating_sub(before) <= 8,
        "queries spiked while the circuit was open: {before} -> {after}"
    );

    mock.fail_memory.store(false, Ordering::SeqCst);
    let expected_log = extra + 1;
    let mut recovered = false;
    let mut last_ready = None;
    let mut last_bar_count = 0usize;
    let mut last_total_trades = 0u64;
    let mut last_state_log = None;
    for _ in 0..300 {
        let snapshot = mock.snapshot();
        let one_seconds: Vec<&BarRow> = snapshot
            .bars
            .iter()
            .filter_map(|(key, row)| {
                (key.0 == SEC_MS
                    && key.1 == "eurusd"
                    && key.2 >= base * 1_000
                    && key.2 < (base + (extra + 1) * 1_000) * 1_000)
                    .then_some(row)
            })
            .collect();
        let total_trades: u64 = one_seconds.iter().map(|row| row.trades).sum();
        last_bar_count = one_seconds.len();
        last_total_trades = total_trades;
        last_state_log = snapshot.state.as_ref().map(|state| state.last_log);
        if snapshot
            .state
            .as_ref()
            .is_some_and(|state| state.last_log == expected_log)
            && one_seconds.len() == (extra + 1) as usize
            && total_trades == extra + 1
        {
            last_ready = get_response(&addr, "/ready").await;
            if let Some(response) = &last_ready
                && response.status == 200
                && response.body["history"]["ready"] == true
            {
                recovered = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let final_snapshot = mock.snapshot();
    assert!(
        recovered,
        "writer did not recover; state_log={last_state_log:?} bars={last_bar_count} trades={last_total_trades} ready_status={:?} ready={:?} history={:?} symbol_ready={:?} bar_keys={:?} inserts={} last_statements={:?}",
        last_ready.as_ref().map(|r| r.status),
        last_ready.as_ref().map(|r| r.body["ready"].clone()),
        last_ready
            .as_ref()
            .map(|r| r.body["history"]["ready"].clone()),
        last_ready
            .as_ref()
            .map(|r| r.body["symbols"]["eurusd"]["ready"].clone()),
        final_snapshot.bars.keys().take(5).collect::<Vec<_>>(),
        final_snapshot
            .statements
            .iter()
            .filter(|sql| sql.starts_with("INSERT INTO bars"))
            .count(),
        final_snapshot
            .statements
            .iter()
            .rev()
            .take(8)
            .collect::<Vec<_>>()
    );
    let health = get_response(&addr, "/health").await.unwrap();
    assert_eq!(health.status, 200);
    assert_eq!(health.body["status"], "ok");
    assert_eq!(health.body["history"]["ready"], true);
    assert_eq!(health.body["history"]["store_available"], true);
    let status: Value = get_json(&addr, "/history/status").await.unwrap();
    assert_eq!(status["symbols"]["eurusd"]["lagging"], false);
    assert_eq!(status["symbols"]["eurusd"]["authoritative_finality"], true);

    let snapshot = mock.snapshot();
    assert_eq!(
        snapshot
            .bars
            .get(&(MIN_MS, "eurusd".to_string(), base * 1_000))
            .expect("1m bar")
            .trades,
        extra + 1
    );
    assert_eq!(
        snapshot
            .bars
            .get(&(FIVE_MIN_MS, "eurusd".to_string(), base * 1_000))
            .expect("5m bar")
            .trades,
        extra + 1
    );
    assert!(snapshot.gaps.iter().all(|(_, _, open)| !*open));
    let metrics = get_json(&addr, "/metrics").await.unwrap();
    assert_eq!(metrics["history_dropped_events"], 0);
    assert_eq!(metrics["history_dropped_rows"], 0);
    assert!(
        metrics["history"]["store"]["total_failures"]
            .as_u64()
            .unwrap()
            >= 2
    );

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn state_and_gap_tables_are_compacted_and_retained() {
    let mock = MockHistory::start(&[]).await;
    let dir = spool_dir();
    let mut config = mock_config(&mock, dir.clone());
    config.history.state_prune_interval_secs = 1;
    config.history.gap_retention_days = 30;
    let now_us_value = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_micros() as u64;
    let old_ts = now_us_value.saturating_sub(40 * 86_400_000_000);
    let recent_ts = now_us_value.saturating_sub(1_000_000);
    {
        let mut state = mock.state.lock().unwrap();
        state.push_gap(100, 200, false, Some(SEC_MS), old_ts);
        state.push_gap(300, 400, false, Some(SEC_MS), recent_ts);
    }
    let (source_tx, source) = ready_source(8);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    let base = 1_735_689_600_000;
    source_tx
        .send(Ok(trade_message(history_trade(1, base, "1", "1"))))
        .await
        .unwrap();

    let mut pruned = None;
    for _ in 0..200 {
        let snapshot = mock.snapshot();
        if snapshot.state_deletes >= 1
            && snapshot.gap_deletes >= 1
            && snapshot.gaps.len() == 1
            && snapshot.gaps[0].0 == 300
        {
            pruned = Some(snapshot);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let snapshot = pruned.expect("maintenance did not prune state/gap tables");
    assert!(
        snapshot
            .statements
            .iter()
            .any(|sql| sql.starts_with("DELETE FROM bar_state_eurusd WHERE ts < "))
    );
    assert!(
        snapshot
            .statements
            .iter()
            .any(|sql| sql.starts_with("DELETE FROM bar_gaps_eurusd WHERE ts < "))
    );
    assert!(
        snapshot.state.is_some(),
        "compaction must keep the newest bar_state row"
    );
    assert_eq!(snapshot.gaps[0].0, 300);
    assert_eq!(snapshot.gaps[0].1, 400);

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn gap_loading_is_paginated_deduped_and_ignores_degenerate_loss_notices() {
    let mock = MockHistory::start(&[]).await;
    {
        let mut state = mock.state.lock().unwrap();
        // 80 distinct gaps over three pages; each key first appears open and
        // is superseded by a newer closed notice.
        for index in 0..80u64 {
            let start = (index + 1) * 1_000_000;
            let end = start + 1_000;
            state.push_gap(start, end, true, Some(SEC_MS), 1_000 + index * 2);
            state.push_gap(start, end, false, Some(SEC_MS), 1_001 + index * 2);
        }
        // A zero-start watermark-drop artifact, a non-zero same-watermark
        // `feed input lost` artifact, and a genuinely newer open notice.
        state.push_gap(0, 1, true, None, 500);
        state.push_gap(500_000, 500_001, true, None, 501);
        state.push_gap(999_000_000, 1_000_000_000, true, None, 900);
    }
    let config = HistoryConfig {
        url: mock.url.clone(),
        database: "mock_bars".to_string(),
        gap_page_limit: 32,
        ..HistoryConfig::default()
    };
    let store = HistoryStore::new(&config).unwrap();
    let gaps = state::load_gaps(&store, "eurusd").await.unwrap();
    assert_eq!(gaps.len(), 81);
    assert!(gaps.iter().all(|gap| !state::is_degenerate_gap(gap)));
    let open: Vec<_> = gaps.iter().filter(|gap| gap.open).collect();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].start_us, 999_000_000);
    assert_eq!(open[0].end_us, 1_000_000_000);
    assert!(
        gaps.iter()
            .filter(|gap| gap.interval_ms == Some(SEC_MS))
            .all(|gap| !gap.open)
    );
    assert_eq!(
        gaps.iter()
            .filter(|gap| gap.interval_ms == Some(SEC_MS))
            .count(),
        80
    );
    let statements = mock.snapshot().statements;
    assert!(
        statements.len() >= 3,
        "expected paged reads: {statements:?}"
    );
    assert!(
        statements.iter().all(|sql| sql.contains("LIMIT 32")),
        "unbounded gap query: {statements:?}"
    );
    assert!(statements.iter().skip(1).all(|sql| sql.contains("ts < ")));
}

#[tokio::test]
async fn fast_bars_batch_within_delay_and_routine_state_checkpoints_throttle() {
    let mock = MockHistory::start(&[]).await;
    let dir = spool_dir();
    let mut config = mock_config(&mock, dir.clone());
    config.history.batch_rows = 10;
    config.history.flush_delay_ms = 1_500;
    config.history.checkpoint_interval_ms = 10_000;
    let (source_tx, source) = ready_source(32);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    let base = 1_735_689_600_000;
    let state_inserts = |state: &MockHistoryState| {
        state
            .statements
            .iter()
            .filter(|sql| sql.starts_with("INSERT INTO bar_state_eurusd"))
            .count()
    };
    let startup = mock.wait_for(|state| state.state.is_some()).await;
    assert_eq!(1, state_inserts(&startup));

    let first_ms = base + 10_000;
    let second_ms = base + 11_000;
    source_tx
        .send(Ok(trade_message(history_trade(1, first_ms, "1", "1"))))
        .await
        .unwrap();
    source_tx
        .send(Ok(trade_message(history_trade(2, second_ms, "2", "1"))))
        .await
        .unwrap();
    mock.wait_for(|state| {
        state
            .bars
            .contains_key(&(MIN_MS, "eurusd".to_string(), base * 1_000))
            && state
                .bars
                .contains_key(&(FIVE_MIN_MS, "eurusd".to_string(), base * 1_000))
            && state
                .state
                .as_ref()
                .is_some_and(|value| value.first_ts_us == first_ms * 1_000)
            && state_inserts(state) >= 2
    })
    .await;
    let deferred = mock.snapshot();
    assert!(
        !deferred
            .bars
            .contains_key(&(SEC_MS, "eurusd".to_string(), base * 1_000)),
        "1s rows must wait for the micro-batch delay"
    );
    assert_eq!(
        0,
        deferred
            .statements
            .iter()
            .filter(|sql| sql.starts_with("INSERT INTO bars_1s_"))
            .count()
    );
    assert_eq!(2, state_inserts(&deferred));
    let structural_state = deferred.state.as_ref().unwrap();
    assert_eq!(0, structural_state.last_log);
    assert!(structural_state.sealed_through_us < first_ms * 1_000);

    let batched = mock
        .wait_for(|state| {
            state
                .bars
                .contains_key(&(SEC_MS, "eurusd".to_string(), first_ms * 1_000))
                && state
                    .bars
                    .contains_key(&(SEC_MS, "eurusd".to_string(), second_ms * 1_000))
        })
        .await;
    let fast_inserts: Vec<&String> = batched
        .statements
        .iter()
        .filter(|sql| sql.starts_with("INSERT INTO bars_1s_"))
        .collect();
    assert_eq!(
        1,
        fast_inserts.len(),
        "two 1s bars must share one batch insert: {fast_inserts:#?}"
    );
    let values = fast_inserts[0].split_once(" VALUES ").unwrap().1;
    assert_eq!(2, tuples(values).len(), "batch carried two rows");
    assert_eq!(2, state_inserts(&batched));
    assert_eq!(0, batched.state.as_ref().unwrap().last_log);

    service.shutdown().await;
    let final_snapshot = mock.snapshot();
    let final_state = final_snapshot.state.as_ref().expect("forced final state");
    assert_eq!(3, state_inserts(&final_snapshot));
    assert_eq!(2, final_state.last_log);
    assert!(final_state.sealed_through_us >= second_ms * 1_000);
    assert!(
        final_snapshot.gaps.iter().all(|(_, _, open)| !*open),
        "micro-batching must not create gaps: {:?}",
        final_snapshot.gaps
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn revision_change_checkpoints_immediately_outside_the_cadence() {
    let mock = MockHistory::start(&[]).await;
    let dir = spool_dir();
    let mut config = mock_config(&mock, dir.clone());
    config.history.flush_delay_ms = 0;
    config.history.checkpoint_interval_ms = 10_000;
    let (source_tx, source) = ready_source(32);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    let base = 1_735_689_600_000;

    source_tx
        .send(Ok(trade_message(history_trade(1, base + 60_000, "1", "1"))))
        .await
        .unwrap();
    source_tx
        .send(Ok(watermark_message(base + 300_000)))
        .await
        .unwrap();
    mock.wait_for(|state| {
        state
            .bars
            .get(&(FIVE_MIN_MS, "eurusd".to_string(), base * 1_000))
            .is_some_and(|row| row.sealed)
    })
    .await;
    let before = mock.snapshot();
    assert_eq!(1, before.state.as_ref().unwrap().last_log);
    let state_inserts_before = before
        .statements
        .iter()
        .filter(|sql| sql.starts_with("INSERT INTO bar_state_eurusd"))
        .count();

    source_tx
        .send(Ok(trade_message(history_trade(2, base + 1_000, "2", "1"))))
        .await
        .unwrap();
    let after = mock
        .wait_for(|state| {
            state
                .bars
                .get(&(FIVE_MIN_MS, "eurusd".to_string(), base * 1_000))
                .is_some_and(|row| row.trades == 2 && row.rev == 1)
                && state
                    .state
                    .as_ref()
                    .is_some_and(|value| value.revision >= 1)
        })
        .await;
    let state_inserts_after = after
        .statements
        .iter()
        .filter(|sql| sql.starts_with("INSERT INTO bar_state_eurusd"))
        .count();
    assert!(
        state_inserts_after > state_inserts_before,
        "a bar revision must force an immediate bar_state checkpoint"
    );
    assert!(
        after
            .statements
            .iter()
            .any(|sql| sql.starts_with("INSERT INTO bar_revisions_")),
        "revision audit row missing"
    );
    assert!(after.gaps.iter().all(|(_, _, open)| !*open));
    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn crash_between_throttled_checkpoints_recovers_without_gaps_or_lost_finality() {
    let mock = MockHistory::start(&[]).await;
    let dir = spool_dir();
    let make_config = |checkpoint_interval_ms: u64| {
        let mut config = mock_config(&mock, dir.clone());
        config.history.flush_delay_ms = 0;
        config.history.checkpoint_interval_ms = checkpoint_interval_ms;
        config
    };
    let base = 1_735_689_600_000;
    let first_ms = base + 10_000;
    let second_ms = base + 11_000;
    let (source_tx, source) = ready_source(32);
    let service = start(make_config(10_000), vec![(mock_spec(), source)])
        .await
        .unwrap();
    source_tx
        .send(Ok(trade_message(history_trade(1, first_ms, "1", "1"))))
        .await
        .unwrap();
    let warm = mock
        .wait_for(|state| {
            state
                .state
                .as_ref()
                .is_some_and(|value| value.last_log == 1)
                && state
                    .bars
                    .contains_key(&(SEC_MS, "eurusd".to_string(), first_ms * 1_000))
        })
        .await;
    assert!(
        warm.state
            .as_ref()
            .is_some_and(|value| value.sealed_through_us >= first_ms * 1_000)
    );

    source_tx
        .send(Ok(trade_message(history_trade(2, second_ms, "2", "1"))))
        .await
        .unwrap();
    let before_crash = mock
        .wait_for(|state| {
            state
                .bars
                .contains_key(&(SEC_MS, "eurusd".to_string(), second_ms * 1_000))
        })
        .await;
    let state = before_crash.state.as_ref().unwrap();
    assert_eq!(
        1, state.last_log,
        "routine checkpoint must throttle behind the second trade"
    );
    assert!(state.sealed_through_us >= first_ms * 1_000);
    assert!(state.sealed_through_us < second_ms * 1_000);

    // Drop only the checkpoint, simulating a crash between bar persistence and
    // the throttled bar_state write.
    mock.fail_all.store(true, Ordering::SeqCst);
    service.shutdown().await;
    mock.fail_all.store(false, Ordering::SeqCst);
    let crashed = mock.snapshot();
    assert_eq!(1, crashed.state.as_ref().unwrap().last_log);
    assert!(
        crashed
            .bars
            .contains_key(&(SEC_MS, "eurusd".to_string(), second_ms * 1_000))
    );

    let (_replacement_tx, replacement_source) = ready_source(8);
    let replacement = start(make_config(10_000), vec![(mock_spec(), replacement_source)])
        .await
        .unwrap();
    let recovered = mock
        .wait_for(|state| {
            state
                .state
                .as_ref()
                .is_some_and(|value| value.last_log == 2)
                && state
                    .bars
                    .get(&(SEC_MS, "eurusd".to_string(), second_ms * 1_000))
                    .is_some_and(|row| row.trades == 1)
        })
        .await;
    assert!(
        recovered.gaps.iter().all(|(_, _, open)| !*open),
        "recovered writer must not record gaps: {:?}",
        recovered.gaps
    );
    let status = get_json(&replacement.addr, "/history/status")
        .await
        .unwrap();
    assert_eq!(status["symbols"]["eurusd"]["lagging"], false);
    assert_eq!(status["symbols"]["eurusd"]["authoritative_finality"], true);
    replacement.shutdown().await;
    let final_state = mock.snapshot().state.unwrap();
    assert_eq!(2, final_state.last_log);
    assert!(final_state.sealed_through_us >= first_ms * 1_000);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn renewal_failure_refreshes_fence_and_healthy_fast_path_resumes() {
    let mock = MockHistory::start(&[]).await;
    let lease = mock_lease_api().await;
    let dir = spool_dir();
    let mut config = mock_config(&mock, dir.clone());
    configure_history_lease(&mut config, &lease, "writer-a");
    let (source_tx, source) = ready_source(32);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    wait_lease_holder(&lease.state, "history-eurusd", "writer-a").await;
    let base = 1_735_689_600_000;
    let fence_selects = || {
        mock.snapshot()
            .statements
            .iter()
            .filter(|sql| sql.starts_with("SELECT ts, sealed_through"))
            .count()
    };

    source_tx
        .send(Ok(trade_message(history_trade(1, base, "1", "1"))))
        .await
        .unwrap();
    mock.wait_for(|state| {
        state
            .bars
            .contains_key(&(SEC_MS, "eurusd".to_string(), base * 1_000))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    let healthy_fence_selects = fence_selects();
    assert!(
        healthy_fence_selects >= 2,
        "startup should read state and verify its fence"
    );
    assert_eq!(
        healthy_fence_selects,
        fence_selects(),
        "healthy steady-state uptakes must not fence SELECT"
    );

    lease.fail.store(true, Ordering::SeqCst);
    source_tx
        .send(Ok(trade_message(history_trade(2, base + 1_000, "2", "1"))))
        .await
        .unwrap();
    let failure_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while lease.failed_requests.load(Ordering::SeqCst) == 0 {
        assert!(
            tokio::time::Instant::now() < failure_deadline,
            "lease renewal was never attempted"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let recheck_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while fence_selects() <= healthy_fence_selects {
        assert!(
            tokio::time::Instant::now() < recheck_deadline,
            "renewal failure did not trigger a durable fence recheck"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    mock.wait_for(|state| {
        state
            .bars
            .contains_key(&(SEC_MS, "eurusd".to_string(), (base + 1_000) * 1_000))
    })
    .await;
    let health = get_response(&service.addr, "/health").await.unwrap();
    assert_eq!(
        200, health.status,
        "transient renewal failure must not fence"
    );

    lease.fail.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let resumed_baseline = fence_selects();
    source_tx
        .send(Ok(trade_message(history_trade(3, base + 2_000, "3", "1"))))
        .await
        .unwrap();
    mock.wait_for(|state| {
        state
            .bars
            .contains_key(&(SEC_MS, "eurusd".to_string(), (base + 2_000) * 1_000))
    })
    .await;
    assert_eq!(
        resumed_baseline,
        fence_selects(),
        "healthy ownership must return to the unfenced fast path"
    );

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn stale_writer_fence_is_rejected_after_renewal_uncertainty() {
    let mock = MockHistory::start(&[]).await;
    let lease = mock_lease_api().await;
    let dir = spool_dir();
    let mut config = mock_config(&mock, dir.clone());
    configure_history_lease(&mut config, &lease, "writer-a");
    let (source_tx, source) = ready_source(32);
    let service = start(config, vec![(mock_spec(), source)]).await.unwrap();
    wait_lease_holder(&lease.state, "history-eurusd", "writer-a").await;
    let base = 1_735_689_600_000;
    mock.wait_for(|state| state.state.is_some()).await;
    source_tx
        .send(Ok(trade_message(history_trade(1, base, "1", "1"))))
        .await
        .unwrap();
    mock.wait_for(|state| {
        state
            .bars
            .contains_key(&(SEC_MS, "eurusd".to_string(), base * 1_000))
    })
    .await;

    lease.fail.store(true, Ordering::SeqCst);
    {
        let mut state = mock.state.lock().unwrap();
        let durable = state.state.as_mut().expect("startup state");
        durable.fence = 2;
    }
    source_tx
        .send(Ok(trade_message(history_trade(2, base + 1_000, "2", "1"))))
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let reason = service.failure_reason();
        if reason.contains("history writer fenced") && reason.contains("stale storage fence") {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "stale writer was not fenced: {reason:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(*service.failure().borrow());
    let snapshot = mock.snapshot();
    assert!(
        snapshot
            .bars
            .contains_key(&(SEC_MS, "eurusd".to_string(), base * 1_000))
    );
    assert!(
        !snapshot
            .bars
            .contains_key(&(SEC_MS, "eurusd".to_string(), (base + 1_000) * 1_000)),
        "a stale fence must reject new writes"
    );
    let health = get_response(&service.addr, "/health").await.unwrap();
    assert_eq!(503, health.status);

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}
