//! End-to-end historical bars against a real TDengine `taosAdapter`.
//!
//! Skipped unless `TDENGINE_URL` is set (for example
//! `TDENGINE_URL=http://127.0.0.1:16041`). Each run uses a fresh database and
//! drops it afterwards, so it never touches the lab's `market_bars`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_marketdata::Config;
use matchengine_marketdata::RunningService;
use matchengine_marketdata::SymbolSpec;
use matchengine_marketdata::channel_source;
use matchengine_marketdata::history::BarRow;
use matchengine_marketdata::history::FIVE_MIN_MS;
use matchengine_marketdata::history::HistoryTrade;
use matchengine_marketdata::history::MIN_MS;
use matchengine_marketdata::history::SEC_MS;
use matchengine_marketdata::history::decimal;
use matchengine_marketdata::history::query;
use matchengine_marketdata::history::state::BarState;
use matchengine_marketdata::history::tdengine::HistoryStore;
use matchengine_marketdata::start;
use matchengine_raft::market_data::MarketMessage;
use matchengine_raft::market_data::MessageBody;
use matchengine_raft::market_data::STREAM_TRADE;
use matchengine_raft::market_data::TradeRecord;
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

async fn get_json(addr: &str, path: &str) -> Option<Value> {
    let mut stream = TcpStream::connect(addr).await.ok()?;
    let request = format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.ok()?;
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response).await;
    let text = String::from_utf8_lossy(&response);
    let body = text.split_once("\r\n\r\n")?.1;
    serde_json::from_str(body).ok()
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
    config.symbols = vec![spec.clone()];

    let store = HistoryStore::new(&config.history).unwrap();
    let _ = store.drop_database().await;
    let (source_tx, source) = channel_source(32);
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

    service.shutdown().await;
    store.drop_database().await.expect("drop test database");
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

#[derive(Clone, Default)]
struct MockHistoryState {
    bars: BTreeMap<(u64, String, u64), BarRow>,
    state: Option<BarState>,
    statements: Vec<String>,
    gaps: Vec<(u64, u64, bool)>,
}

struct MockHistory {
    url: String,
    state: Arc<Mutex<MockHistoryState>>,
    fail_minute: Arc<AtomicBool>,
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
        let task_state = state.clone();
        let task_fail = fail_minute.clone();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let state = task_state.clone();
                let fail_minute = task_fail.clone();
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
                    let body = {
                        let mut guard = state.lock().unwrap();
                        guard.statements.push(sql.clone());
                        let response = if sql.starts_with("INSERT INTO bars_1m_")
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

fn mock_sql_response(sql: &str, state: &mut MockHistoryState) -> serde_json::Value {
    let data = if sql == "SELECT SERVER_VERSION()" {
        serde_json::json!([["mock"]])
    } else if sql.starts_with("SELECT ts, sealed_through") {
        state.state.as_ref().map_or_else(
            || serde_json::json!([]),
            |value| {
                serde_json::json!([[
                    0,
                    value.sealed_through_us,
                    value.first_ts_us,
                    value.revision,
                    value.repair_floor_seq,
                    value.last_log,
                    value.last_ord,
                    value.writer_epoch
                ]])
            },
        )
    } else if sql.starts_with("INSERT INTO bar_state_") {
        let values = tuple_values(sql.split_once(" VALUES ").unwrap().1);
        state.state = Some(BarState {
            sealed_through_us: values[1].parse().unwrap(),
            first_ts_us: values[2].parse().unwrap(),
            revision: values[3].parse().unwrap(),
            repair_floor_seq: values[4].parse().unwrap(),
            last_log: values[5].parse().unwrap(),
            last_ord: values[6].parse().unwrap(),
            writer_epoch: values[7].trim_matches('\'').to_string(),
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
        state.gaps.push((
            values[1].parse().unwrap(),
            values[2].parse().unwrap(),
            values[3].parse::<u32>().unwrap() != 0,
        ));
        serde_json::json!([])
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
    } else if sql.starts_with("SELECT ts FROM bars_") {
        let (interval, symbol) = selected_bar_table(sql);
        state
            .bars
            .keys()
            .filter(|(candidate_interval, name, _)| {
                *candidate_interval == interval && name.as_str() == symbol
            })
            .map(|(_, _, ts)| *ts)
            .max()
            .map_or_else(|| serde_json::json!([]), |ts| serde_json::json!([[ts]]))
    } else if sql.starts_with("SELECT 1 FROM bars_") {
        let (interval, symbol) = selected_bar_table(sql);
        let exists = state.bars.keys().any(|(candidate_interval, name, _)| {
            *candidate_interval == interval && name.as_str() == symbol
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
    (number("ts >= "), to)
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
    let optional = |value: Option<u64>| {
        value.map_or_else(|| serde_json::Value::Null, |value| serde_json::json!(value))
    };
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
        optional(row.last_ts_us),
        optional(row.first_log),
        row.first_ord,
        optional(row.last_log),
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
    let (source_tx, source) = channel_source(32);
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
    let snapshot = mock
        .wait_for(|state| {
            state
                .bars
                .get(&(FIVE_MIN_MS, "eurusd".to_string(), base * 1_000))
                .is_some_and(|row| row.trades == 3 && row.rev == 2)
                && state
                    .bars
                    .get(&(MIN_MS, "eurusd".to_string(), (base + 60_000) * 1_000))
                    .is_some_and(|row| row.trades == 2 && row.rev == 1)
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
    let (source_tx, source) = channel_source(8);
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
    let (source_tx, source) = channel_source(8);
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

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn failed_interval_does_not_advance_state_and_empty_spool_restart_replays() {
    let mock = MockHistory::start(&[]).await;
    mock.fail_minute.store(true, Ordering::SeqCst);
    let dir = spool_dir();
    let config = mock_config(&mock, dir.clone());
    let (source_tx, source) = channel_source(8);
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
    assert!(snapshot.gaps.iter().any(|(_, _, open)| *open));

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
    let (source_tx, source) = channel_source(8);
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

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}
