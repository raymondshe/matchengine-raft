//! `bar_state`, `bar_gaps` and `bar_revisions` accessors.
//!
//! TDengine is the system of record. The newest `bar_state` row is the writer's
//! cursor and watermark; gaps and revisions are append-only audit tables.

use std::io;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use serde_json::Value;

use super::tdengine::HistoryStore;
use super::tdengine::boolean;
use super::tdengine::required_bigint_u64;
use super::tdengine::required_int_u32;
use super::tdengine::required_string;
use super::tdengine::sql_literal;
use super::tdengine::timestamp_us;
use crate::config::history_table_name;

#[derive(Clone, Debug, Default)]
pub struct BarState {
    pub sealed_through_us: u64,
    pub first_ts_us: u64,
    pub revision: u64,
    pub repair_floor_seq: u64,
    pub last_log: u64,
    pub last_ord: u32,
    pub writer_epoch: String,
    /// Monotonic fencing token. A writer may only publish if its fence is at
    /// least the newest persisted fence.
    pub fence: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BarGap {
    pub start_us: u64,
    pub end_us: u64,
    pub open: bool,
    pub noticed_us: u64,
    /// Materialized interval (`1s`/`1m`/`5m`) this notice is scoped to.
    /// `None` means every interval (a feed-wide input loss or a legacy row).
    pub interval_ms: Option<u64>,
    /// 1 local re-derivation/spool, 2 feed gap, 3 import/REST missing.
    pub reason: u8,
    pub detail: String,
}

pub const GAP_REASON_LOCAL: u8 = 1;
pub const GAP_REASON_FEED: u8 = 2;
pub const GAP_REASON_IMPORT: u8 = 3;

fn ident(symbol: &str) -> io::Result<String> {
    let name = history_table_name(symbol);
    if name.is_empty()
        || name.len() > 32
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(io::Error::other(format!(
            "invalid history symbol {symbol:?}"
        )));
    }
    Ok(name)
}

fn quote(value: &str) -> String {
    sql_literal(value)
}

/// Strictly increasing microsecond timestamp for append-only audit rows.
///
/// TDengine uses `ts` as the only primary key, so two audit writes that fall
/// in the same microsecond would overwrite each other. A process-local
/// monotonic allocator removes that collision for the live writer and REST
/// tail, which share this module. Cross-process writers are excluded by the
/// single-writer lease/replica gate.
static LAST_AUDIT_US: AtomicU64 = AtomicU64::new(0);

fn audit_ts_us() -> u64 {
    let mut observed = LAST_AUDIT_US.load(Ordering::Relaxed);
    loop {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_micros() as u64;
        let next = now.max(observed.saturating_add(1));
        match LAST_AUDIT_US.compare_exchange_weak(
            observed,
            next,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => return next,
            Err(current) => observed = current,
        }
    }
}

fn parse_state_row(row: &[Value]) -> io::Result<BarState> {
    if row.len() < 8 {
        return Err(io::Error::other(format!(
            "short bar_state row: {} columns",
            row.len()
        )));
    }
    // `ts` is the state-row key. It is not exposed in BarState, but decoding it
    // ensures a malformed TIMESTAMP never hides a corrupt newest row.
    timestamp_us(&row[0], "bar_state.ts")?;
    let fence = match row.get(8) {
        None | Some(Value::Null) => 0,
        Some(value) => required_bigint_u64(value, "bar_state.fence")?,
    };
    Ok(BarState {
        sealed_through_us: timestamp_us(&row[1], "bar_state.sealed_through")?,
        first_ts_us: timestamp_us(&row[2], "bar_state.first_ts")?,
        revision: required_bigint_u64(&row[3], "bar_state.revision")?,
        repair_floor_seq: required_bigint_u64(&row[4], "bar_state.repair_floor_seq")?,
        last_log: required_bigint_u64(&row[5], "bar_state.last_log")?,
        last_ord: required_int_u32(&row[6], "bar_state.last_ord")?,
        writer_epoch: required_string(&row[7], "bar_state.writer_epoch")?.to_string(),
        fence,
    })
}

fn parse_gap_row(row: &[Value]) -> io::Result<BarGap> {
    if row.len() < 4 {
        return Err(io::Error::other(format!(
            "short bar_gaps row: {} columns",
            row.len()
        )));
    }
    let interval_ms = match row.get(4) {
        None | Some(Value::Null) => None,
        Some(value) => {
            let label = required_string(value, "bar_gaps.i")?;
            Some(super::interval_from_label(label).ok_or_else(|| {
                io::Error::other(format!("invalid bar_gaps interval label: {label:?}"))
            })?)
        }
    };
    let reason = match row.get(5) {
        None | Some(Value::Null) => 0,
        Some(value) => u8::try_from(required_int_u32(value, "bar_gaps.reason")?)
            .map_err(|_| io::Error::other(format!("bar_gaps.reason out of range: {value:?}")))?,
    };
    let detail = match row.get(6) {
        None | Some(Value::Null) => String::new(),
        Some(value) => required_string(value, "bar_gaps.detail")?.to_string(),
    };
    Ok(BarGap {
        start_us: timestamp_us(&row[1], "bar_gaps.gap_start")?,
        end_us: timestamp_us(&row[2], "bar_gaps.gap_end")?,
        open: boolean(&row[3], "bar_gaps.open")?,
        noticed_us: timestamp_us(&row[0], "bar_gaps.ts")?,
        interval_ms,
        reason,
        detail,
    })
}

pub async fn read_state(store: &HistoryStore, symbol: &str) -> io::Result<Option<BarState>> {
    let name = ident(symbol)?;
    let statement = format!(
        "SELECT ts, sealed_through, first_ts, revision, repair_floor_seq, last_log, last_ord, writer_epoch, fence FROM bar_state_{name} ORDER BY fence DESC, ts DESC LIMIT 1"
    );
    // A reader may start before the writer has applied the `fence` migration.
    // Fall back to the legacy eight-column shape; a missing column is the only
    // error this fallback may mask.
    let rows = match store.sql(&statement).await {
        Ok(rows) => rows,
        Err(error) if error.to_string().contains("Invalid column name") => {
            store
                .sql(&format!("SELECT ts, sealed_through, first_ts, revision, repair_floor_seq, last_log, last_ord, writer_epoch FROM bar_state_{name} ORDER BY ts DESC LIMIT 1"))
                .await?
        }
        Err(error) => return Err(error),
    };
    if let Some(row) = rows.first() {
        return parse_state_row(row).map(Some);
    }
    // Old deployments (P0) have no bar_state row. Seed the cursor from the
    // newest materialized bar so a replacement writer never rewinds.
    let rows = store
        .sql(&format!(
            "SELECT ts, last_log, last_ord, last_ts FROM bars_1s_{name} ORDER BY ts DESC LIMIT 1"
        ))
        .await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    if row.len() < 4 {
        return Err(io::Error::other(format!(
            "short fallback bar row: {} columns",
            row.len()
        )));
    }
    Ok(Some(BarState {
        sealed_through_us: timestamp_us(&row[3], "bars.last_ts")?,
        first_ts_us: timestamp_us(&row[0], "bars.ts")?,
        last_log: required_bigint_u64(&row[1], "bars.last_log")?,
        last_ord: required_int_u32(&row[2], "bars.last_ord")?,
        ..BarState::default()
    }))
}

#[allow(clippy::too_many_arguments)]
pub async fn write_state(
    store: &HistoryStore,
    symbol: &str,
    sealed_through_us: u64,
    first_ts_us: u64,
    revision: u64,
    repair_floor_seq: u64,
    last_log: u64,
    last_ord: u32,
    writer_epoch: &str,
    fence: u64,
) -> io::Result<()> {
    let table = format!("bar_state_{}", ident(symbol)?);
    store
        .sql(&format!(
            "INSERT INTO {table} VALUES ({}, {sealed_through_us}, {first_ts_us}, {revision}, \
             {repair_floor_seq}, {last_log}, {last_ord}, {}, {fence})",
            audit_ts_us(),
            quote(writer_epoch)
        ))
        .await
        .map(|_| ())
}

/// Appends a revision audit row if `(open_ts, rev)` is not already recorded.
#[allow(clippy::too_many_arguments)]
pub async fn append_revision(
    store: &HistoryStore,
    symbol: &str,
    interval: &str,
    open_ts_us: u64,
    rev: u32,
    old_json: &str,
    new_json: &str,
    source: &str,
) -> io::Result<()> {
    let table = format!("bar_revisions_{}", ident(symbol)?);
    let existing = store
        .sql(&format!(
            "SELECT COUNT(*) FROM {table} WHERE open_ts={open_ts_us} AND rev={rev} AND i={}",
            quote(interval)
        ))
        .await?;
    let count = match existing.first() {
        None => 0,
        Some(row) if row.len() == 1 => required_bigint_u64(&row[0], "bar_revisions.count")?,
        Some(row) => {
            return Err(io::Error::other(format!(
                "invalid revision-count row: {} columns",
                row.len()
            )));
        }
    };
    if count > 0 {
        return Ok(());
    }
    store
        .sql(&format!(
            "INSERT INTO {table} VALUES ({}, {}, {open_ts_us}, {rev}, {}, {}, {})",
            audit_ts_us(),
            quote(interval),
            quote(old_json),
            quote(new_json),
            quote(source)
        ))
        .await
        .map(|_| ())
}

#[allow(clippy::too_many_arguments)]
pub async fn append_gap(
    store: &HistoryStore,
    symbol: &str,
    start_us: u64,
    end_us: u64,
    open: bool,
    interval_ms: Option<u64>,
    reason: u8,
    detail: &str,
) -> io::Result<()> {
    let table = format!("bar_gaps_{}", ident(symbol)?);
    let interval = match interval_ms {
        Some(interval_ms) => {
            let label = super::interval_label(interval_ms).ok_or_else(|| {
                io::Error::other(format!("invalid bar_gaps interval {interval_ms}ms"))
            })?;
            quote(label)
        }
        None => "NULL".to_string(),
    };
    store
        .sql(&format!(
            "INSERT INTO {table} VALUES ({}, {start_us}, {end_us}, {}, {interval}, {reason}, {})",
            audit_ts_us(),
            if open { "true" } else { "false" },
            quote(detail)
        ))
        .await
        .map(|_| ())
}

/// Appends one durable import/repair audit row to `bar_imports`.
pub async fn append_import(
    store: &HistoryStore,
    symbol: &str,
    file_name: &str,
    sha256: &str,
    row_count: u64,
    status: &str,
) -> io::Result<()> {
    let table = format!("bar_imports_{}", ident(symbol)?);
    store
        .sql(&format!(
            "INSERT INTO {table} VALUES ({}, {}, {}, {row_count}, {})",
            audit_ts_us(),
            quote(file_name),
            quote(sha256),
            quote(status)
        ))
        .await
        .map(|_| ())
}

/// Reduces the append-only gap table: newest notice per
/// `(interval, start, end)` wins. `None` interval means every interval.
pub async fn load_gaps(store: &HistoryStore, symbol: &str) -> io::Result<Vec<BarGap>> {
    load_gaps_filtered(store, symbol, None).await
}

/// Gap notices that overlap `[start_us, end_us)`. Used by the read path so a
/// query does not scan an append-only audit table for the whole symbol.
pub async fn load_gaps_overlapping(
    store: &HistoryStore,
    symbol: &str,
    start_us: u64,
    end_us: u64,
) -> io::Result<Vec<BarGap>> {
    load_gaps_filtered(store, symbol, Some((start_us, end_us))).await
}

/// A notice no wider than one microsecond (such as the legacy `0..1 µs`
/// feed-wide row or a same-watermark `feed input lost` row from a dropped
/// advisory watermark) is not a missing materialized window: bars are at
/// least one second wide. Ignoring it keeps finality from being held forever
/// by an empty range.
pub fn is_degenerate_gap(gap: &BarGap) -> bool {
    gap.end_us <= gap.start_us.saturating_add(1)
}

async fn load_gaps_filtered(
    store: &HistoryStore,
    symbol: &str,
    range: Option<(u64, u64)>,
) -> io::Result<Vec<BarGap>> {
    let table = format!("bar_gaps_{}", ident(symbol)?);
    let page_limit = store.gap_page_limit();
    let mut before_ts: Option<u64> = None;
    let mut seen = std::collections::HashSet::new();
    let mut gaps = Vec::new();
    let mut page_index = 0usize;
    loop {
        let mut conditions = Vec::new();
        if let Some((start, end)) = range {
            conditions.push(format!("gap_end > {start}"));
            conditions.push(format!("gap_start < {end}"));
        }
        if let Some(before) = before_ts {
            conditions.push(format!("ts < {before}"));
        }
        let filter = if conditions.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", conditions.join(" AND "))
        };
        let statement = format!(
            "SELECT ts, gap_start, gap_end, open, i, reason, detail FROM {table}{filter} \
             ORDER BY ts DESC LIMIT {page_limit}"
        );
        // A read-only instance may start before the writer has applied the
        // interval/reason/detail migration. Fall back to the legacy four-column
        // shape; those rows are treated as feed-wide gaps.
        let rows = match store.sql(&statement).await {
            Ok(rows) => rows,
            Err(error) if is_legacy_gap_schema(&error) => {
                store
                    .sql(&format!(
                        "SELECT ts, gap_start, gap_end, open FROM {table}{filter} \
                         ORDER BY ts DESC LIMIT {page_limit}"
                    ))
                    .await?
            }
            Err(error) => return Err(error),
        };
        let count = rows.len();
        let mut page_oldest = None;
        for (index, row) in rows.into_iter().enumerate() {
            let gap = parse_gap_row(&row).map_err(|error| {
                io::Error::other(format!(
                    "invalid TDengine bar_gaps row {page_index}:{index}: {error}"
                ))
            })?;
            page_oldest =
                Some(page_oldest.map_or(gap.noticed_us, |oldest: u64| oldest.min(gap.noticed_us)));
            if is_degenerate_gap(&gap) {
                continue;
            }
            if !seen.insert((gap.interval_ms, gap.start_us, gap.end_us)) {
                continue;
            }
            gaps.push(gap);
        }
        page_index += 1;
        if count < page_limit {
            break;
        }
        let Some(oldest) = page_oldest else {
            break;
        };
        if before_ts == Some(oldest) {
            break;
        }
        before_ts = Some(oldest);
    }
    Ok(gaps)
}

/// Compacts an append-only `bar_state` table to its newest row. `bar_state` is
/// a current-state checkpoint, not an audit log; the previous writer wrote a
/// row per symbol per second and accumulated millions of rows that made state
/// reads and TDengine memory pressure untenable.
pub async fn prune_state_keep_latest(store: &HistoryStore, symbol: &str) -> io::Result<bool> {
    let table = format!("bar_state_{}", ident(symbol)?);
    let rows = store
        .sql(&format!("SELECT ts FROM {table} ORDER BY ts DESC LIMIT 1"))
        .await?;
    let Some(row) = rows.first() else {
        return Ok(false);
    };
    if row.is_empty() {
        return Err(io::Error::other("short bar_state timestamp row"));
    }
    let latest = timestamp_us(&row[0], "bar_state.ts")?;
    if latest == 0 {
        return Ok(false);
    }
    store
        .sql(&format!("DELETE FROM {table} WHERE ts < {latest}"))
        .await?;
    Ok(true)
}

/// Prunes gap audit rows older than `cutoff_us`. Callers must refresh current
/// open-gap notices first (or skip pruning a symbol whose open gaps live only
/// in older rows) so an open hole is never dropped without a replacement row.
pub async fn prune_gaps_before(
    store: &HistoryStore,
    symbol: &str,
    cutoff_us: u64,
) -> io::Result<()> {
    if cutoff_us == 0 {
        return Ok(());
    }
    let table = format!("bar_gaps_{}", ident(symbol)?);
    store
        .sql(&format!("DELETE FROM {table} WHERE ts < {cutoff_us}"))
        .await
        .map(|_| ())
}

fn is_legacy_gap_schema(error: &io::Error) -> bool {
    let message = error.to_string();
    message.contains("Invalid column name") || message.contains("SQL error 9730")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::HistoryConfig;
    use serde_json::json;

    fn state_row() -> Vec<Value> {
        vec![
            json!("2025-01-02T00:00:00.000001Z"),
            json!("2025-01-02T00:00:00.123456Z"),
            json!(1_735_776_000_000_000u64),
            json!(7),
            json!(99),
            json!(123),
            json!(4),
            json!("writer-a"),
            json!(3),
        ]
    }

    #[test]
    fn audit_timestamps_are_strictly_increasing() {
        let mut last = audit_ts_us();
        for _ in 0..1_000 {
            let next = audit_ts_us();
            assert!(next > last, "audit timestamp did not advance");
            last = next;
        }
    }

    #[test]
    fn state_timestamps_accept_iso_and_exact_numeric_microseconds() {
        let state = parse_state_row(&state_row()).unwrap();
        assert_eq!(state.sealed_through_us, 1_735_776_000_123_456);
        assert_eq!(state.first_ts_us, 1_735_776_000_000_000);
        assert_eq!(state.revision, 7);
        assert_eq!(state.writer_epoch, "writer-a");
        assert_eq!(state.fence, 3);

        // A legacy 8-column row has no fence and must still decode.
        let legacy = parse_state_row(&state_row()[..8]).unwrap();
        assert_eq!(0, legacy.fence);

        let mut numeric = state_row();
        numeric[1] = json!("1735776000123456");
        assert_eq!(
            parse_state_row(&numeric).unwrap().sealed_through_us,
            1_735_776_000_123_456
        );
    }

    #[test]
    fn state_required_timestamps_reject_null_wrong_types_and_missing_values() {
        for value in [
            Value::Null,
            json!(true),
            json!(1.5),
            json!("2025-01-02T00:00:00"),
        ] {
            let mut row = state_row();
            row[1] = value;
            assert!(parse_state_row(&row).is_err());
        }
        let mut row = state_row();
        row[0] = Value::Null;
        assert!(parse_state_row(&row).is_err());
        assert!(parse_state_row(&state_row()[..7]).is_err());
    }

    #[test]
    fn gap_decoder_uses_json_booleans_not_integer_accessors() {
        for (open, expected) in [(true, true), (false, false)] {
            let row = vec![
                json!("2025-01-02T00:00:00Z"),
                json!("2025-01-02T00:00:00.100000Z"),
                json!(1_735_776_000_200_000u64),
                json!(open),
            ];
            let gap = parse_gap_row(&row).unwrap();
            assert_eq!(gap.start_us, 1_735_776_000_100_000);
            assert_eq!(gap.end_us, 1_735_776_000_200_000);
            assert_eq!(gap.open, expected);
        }
        for value in [json!(1), json!(0), json!("true"), Value::Null] {
            let mut row = vec![json!("2025-01-02T00:00:00Z"), json!(1), json!(2), value];
            assert!(parse_gap_row(&row).is_err());
            row[1] = Value::Null;
            assert!(parse_gap_row(&row).is_err());
        }
    }

    #[tokio::test]
    async fn mock_rest_state_and_gap_rows_keep_iso_timestamps_and_bools() {
        let url = super::super::tdengine::respond_once(
            "200 OK",
            r#"{"code":0,"desc":"Success","data":[["2025-01-02T00:00:00.000001Z","2025-01-02T00:00:00.123456Z",1735776000000000,7,99,123,4,"writer-a",3]]}"#,
        )
        .await;
        let store = HistoryStore::new(&HistoryConfig {
            url,
            ..HistoryConfig::default()
        })
        .unwrap();
        let state = read_state(&store, "btc-usdt").await.unwrap().unwrap();
        assert_eq!(state.sealed_through_us, 1_735_776_000_123_456);

        let url = super::super::tdengine::respond_once(
            "200 OK",
            r#"{"code":0,"desc":"Success","data":[["2025-01-02T00:00:00.000002Z","2025-01-02T00:00:00.100000Z","2025-01-02T00:00:00.200000Z",false],["2025-01-02T00:00:00.000001Z","2025-01-02T00:00:00.100000Z","2025-01-02T00:00:00.200000Z",true]]}"#,
        )
        .await;
        let store = HistoryStore::new(&HistoryConfig {
            url,
            ..HistoryConfig::default()
        })
        .unwrap();
        let gaps = load_gaps(&store, "btc-usdt").await.unwrap();
        assert_eq!(gaps.len(), 1);
        assert!(!gaps[0].open);
        assert_eq!(gaps[0].noticed_us, 1_735_776_000_000_002);
    }

    #[tokio::test]
    async fn legacy_gap_rows_fall_back_and_decode_as_feed_wide() {
        let url = super::super::tdengine::respond_each(vec![
            r#"{"code":9730,"desc":"Invalid column name","data":[]}"#,
            r#"{"code":0,"desc":"Success","data":[["2025-01-02T00:00:00.000001Z","2025-01-02T00:00:00.100000Z","2025-01-02T00:00:00.200000Z",true]]}"#,
        ])
        .await;
        let store = HistoryStore::new(&HistoryConfig {
            url,
            ..HistoryConfig::default()
        })
        .unwrap();
        let gaps = load_gaps(&store, "btc-usdt").await.unwrap();
        assert_eq!(1, gaps.len());
        assert!(gaps[0].open);
        assert_eq!(None, gaps[0].interval_ms);
        assert_eq!(0, gaps[0].reason);
        assert!(gaps[0].detail.is_empty());
    }
}
