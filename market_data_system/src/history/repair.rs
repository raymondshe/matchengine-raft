//! Explicit, audited history repair/replay.
//!
//! This path never closes a gap on its own. An operator supplies an exact
//! microsecond range, an actor, a reason, an authoritative input source and
//! explicit `confirm`/`complete` assertions. The planner accepts only open
//! gaps fully contained in that range (a partial overlap is rejected), derives
//! sealed bars deterministically from the supplied trades, records revisions
//! for any changed stored rows, closes the exact gap keys and writes a durable
//! `bar_imports` audit row plus the closing `bar_gaps` detail.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;
use std::path::PathBuf;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use serde::Deserialize;
use serde::Serialize;

use super::BarRow;
use super::FIVE_MIN_MS;
use super::HistoryTrade;
use super::MIN_MS;
use super::SEC_MS;
use super::decimal;
use super::spool;
use super::state;
use super::state::BarGap;
use super::tdengine::HistoryStore;
use crate::config::validate_history_symbol;

/// Stored rows recovered from an explicit archive are tagged archive (1).
pub const SOURCE_ARCHIVE: i8 = 1;

const MAX_INPUT_BYTES: u64 = 256 * 1024 * 1024;
const MAX_ACTOR_CHARS: usize = 48;
const MAX_REASON_CHARS: usize = 120;
const REPAIR_BATCH_ROWS: usize = 200;

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RepairSource {
    /// Read trades from the history writer's retained local spool.
    #[default]
    Spool,
    /// Read trades from a JSONL file under the history spool directory.
    File,
}

impl RepairSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Spool => "spool",
            Self::File => "file",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct RepairRequest {
    pub symbol: String,
    /// Inclusive start of the exact repair range in microseconds.
    pub from_us: u64,
    /// Exclusive end of the exact repair range in microseconds.
    pub to_us: u64,
    pub actor: String,
    pub reason: String,
    #[serde(default)]
    pub source: RepairSource,
    /// Relative JSONL path under the spool directory for `source = "file"`.
    #[serde(default)]
    pub path: Option<String>,
    /// Explicit operator confirmation; missing/false is rejected.
    #[serde(default)]
    pub confirm: bool,
    /// Explicit assertion that the supplied input covers the full range.
    #[serde(default)]
    pub complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepairError {
    Invalid(String),
    Conflict(String),
    Store(String),
}

impl fmt::Display for RepairError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) | Self::Conflict(message) | Self::Store(message) => {
                f.write_str(message)
            }
        }
    }
}

impl std::error::Error for RepairError {}

#[derive(Debug, Clone, Serialize)]
pub struct RepairRowCounts {
    #[serde(rename = "1s")]
    pub one_sec: usize,
    #[serde(rename = "1m")]
    pub one_min: usize,
    #[serde(rename = "5m")]
    pub five_min: usize,
}

impl RepairRowCounts {
    fn merge(&mut self, interval_ms: u64, count: usize) {
        match interval_ms {
            SEC_MS => self.one_sec += count,
            MIN_MS => self.one_min += count,
            FIVE_MIN_MS => self.five_min += count,
            _ => {}
        }
    }

    pub fn total(&self) -> usize {
        self.one_sec + self.one_min + self.five_min
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RepairedGap {
    pub interval_ms: Option<u64>,
    pub start_us: u64,
    pub end_us: u64,
    pub reason: u8,
}

#[derive(Debug, Clone, Serialize)]
pub struct RepairReport {
    pub repair_id: String,
    pub symbol: String,
    pub from_us: u64,
    pub to_us: u64,
    pub actor: String,
    pub reason: String,
    pub source: String,
    pub input_sha256: String,
    pub trades: usize,
    pub trades_inside_gaps: usize,
    pub rows_derived: RepairRowCounts,
    pub rows_written: RepairRowCounts,
    pub rows_revised: RepairRowCounts,
    pub rows_unchanged: RepairRowCounts,
    pub gaps_closed: Vec<RepairedGap>,
    pub audit: String,
}

#[derive(Debug, Clone)]
pub struct LoadedRepairInput {
    pub trades: Vec<HistoryTrade>,
    pub sha256: String,
}

#[derive(Debug, Clone)]
pub struct RepairPlan {
    pub repair_id: String,
    pub request: RepairRequest,
    pub input: LoadedRepairInput,
    pub gaps: Vec<BarGap>,
    pub rows: Vec<(u64, Vec<BarRow>)>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Normalizes and validates an operator repair request.
pub fn normalize_request(mut request: RepairRequest) -> Result<RepairRequest, RepairError> {
    let symbol = request.symbol.trim().to_ascii_lowercase();
    validate_history_symbol(&symbol)
        .map_err(|error| RepairError::Invalid(error.replace('\n', " ")))?;
    request.symbol = symbol;
    if request.from_us == 0 || request.to_us <= request.from_us {
        return Err(RepairError::Invalid(
            "from_us must be positive and less than to_us".to_string(),
        ));
    }
    request.actor = request.actor.trim().to_string();
    if request.actor.is_empty()
        || request.actor.chars().count() > MAX_ACTOR_CHARS
        || request
            .actor
            .chars()
            .any(|ch| ch.is_control() || !(ch.is_ascii_graphic() || ch == ' '))
    {
        return Err(RepairError::Invalid(format!(
            "actor must be 1..={MAX_ACTOR_CHARS} printable ASCII characters"
        )));
    }
    request.reason = request.reason.trim().to_string();
    if request.reason.is_empty()
        || request.reason.chars().count() > MAX_REASON_CHARS
        || request.reason.chars().any(char::is_control)
    {
        return Err(RepairError::Invalid(format!(
            "reason must be 1..={MAX_REASON_CHARS} printable characters"
        )));
    }
    if !request.confirm {
        return Err(RepairError::Invalid(
            "repair requires explicit confirm=true".to_string(),
        ));
    }
    if !request.complete {
        return Err(RepairError::Invalid(
            "repair requires explicit complete=true asserting the source covers the full range"
                .to_string(),
        ));
    }
    match request.source {
        RepairSource::File => {
            let path = request
                .path
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    RepairError::Invalid("source=file requires a relative path".to_string())
                })?;
            validate_relative_repair_path(path)?;
            request.path = Some(path.to_string());
        }
        RepairSource::Spool => {
            if request.path.is_some() {
                return Err(RepairError::Invalid(
                    "source=spool does not accept path".to_string(),
                ));
            }
        }
    }
    Ok(request)
}

fn validate_relative_repair_path(relative: &str) -> Result<(), RepairError> {
    let relative_path = Path::new(relative);
    if relative.is_empty() || relative_path.is_absolute() {
        return Err(RepairError::Invalid(
            "path must be relative to the history spool directory".to_string(),
        ));
    }
    for component in relative_path.components() {
        if !matches!(component, std::path::Component::Normal(_)) {
            return Err(RepairError::Invalid(
                "path must not contain . or .. components".to_string(),
            ));
        }
    }
    Ok(())
}

/// Resolves a relative repair input path under `root`, rejecting traversal,
/// absolute paths and symlinks escaping the spool directory.
pub fn safe_repair_path(root: &Path, relative: &str) -> Result<PathBuf, RepairError> {
    validate_relative_repair_path(relative)?;
    let relative_path = Path::new(relative);
    let root = root.canonicalize().map_err(|error| {
        RepairError::Store(format!(
            "repair root {} is unavailable: {error}",
            root.display()
        ))
    })?;
    let candidate = root.join(relative_path).canonicalize().map_err(|error| {
        RepairError::Invalid(format!(
            "repair input {relative:?} is not readable: {error}"
        ))
    })?;
    if !candidate.starts_with(&root) {
        return Err(RepairError::Invalid(
            "repair input escapes the history spool directory".to_string(),
        ));
    }
    if !candidate.is_file() {
        return Err(RepairError::Invalid(
            "repair input is not a regular file".to_string(),
        ));
    }
    Ok(candidate)
}

/// Parses JSONL `HistoryTrade` lines and enforces the exact symbol/range.
pub fn parse_repair_jsonl(
    bytes: &[u8],
    symbol: &str,
    from_us: u64,
    to_us: u64,
) -> Result<Vec<HistoryTrade>, RepairError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|error| RepairError::Invalid(format!("repair input is not UTF-8: {error}")))?;
    let mut by_position: BTreeMap<(u64, u32), HistoryTrade> = BTreeMap::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let trade: HistoryTrade = serde_json::from_str(line).map_err(|error| {
            RepairError::Invalid(format!(
                "repair input line {} is not a HistoryTrade record: {error}",
                index + 1
            ))
        })?;
        validate_trade(&trade, symbol, from_us, to_us, index + 1)?;
        by_position
            .entry((trade.log_index, trade.ordinal))
            .or_insert(trade);
    }
    Ok(by_position.into_values().collect())
}

fn validate_trade(
    trade: &HistoryTrade,
    symbol: &str,
    from_us: u64,
    to_us: u64,
    line: usize,
) -> Result<(), RepairError> {
    if trade.symbol != symbol {
        return Err(RepairError::Invalid(format!(
            "repair input line {line} symbol {:?} does not match requested symbol {symbol:?}",
            trade.symbol
        )));
    }
    let ts_us = trade
        .ts_ms
        .checked_mul(1_000)
        .ok_or_else(|| RepairError::Invalid(format!("repair input line {line} ts_ms overflows")))?;
    if ts_us < from_us || ts_us >= to_us {
        return Err(RepairError::Invalid(format!(
            "repair input line {line} timestamp {ts_us}us is outside the requested range [{from_us}, {to_us})us"
        )));
    }
    if decimal::parse(&trade.price.to_string()).is_none()
        || decimal::parse(&trade.volume.to_string()).is_none()
    {
        return Err(RepairError::Invalid(format!(
            "repair input line {line} has an invalid price or volume"
        )));
    }
    Ok(())
}

fn hash_trades(trades: &[HistoryTrade]) -> String {
    let mut hasher = blake3::Hasher::new();
    for trade in trades {
        if let Ok(line) = serde_json::to_vec(trade) {
            hasher.update(&line);
            hasher.update(b"\n");
        }
    }
    hasher.finalize().to_hex().to_string()
}

/// Loads exact repair inputs from the retained spool or an operator file.
pub fn load_repair_input(
    spool_root: &Path,
    request: &RepairRequest,
) -> Result<LoadedRepairInput, RepairError> {
    let (trades, sha256) = match request.source {
        RepairSource::Spool => {
            let from_ms = request.from_us / 1_000;
            let to_ms = request.to_us.div_ceil(1_000);
            let trades = spool::read_spool_range(
                spool_root,
                &request.symbol,
                Some(from_ms),
                Some(to_ms),
                None,
            )
            .map_err(|error| {
                RepairError::Store(format!("read repair spool for {}: {error}", request.symbol))
            })?;
            let trades = trades
                .into_iter()
                .filter(|trade| {
                    let ts_us = trade.ts_ms.saturating_mul(1_000);
                    trade.symbol == request.symbol
                        && ts_us >= request.from_us
                        && ts_us < request.to_us
                })
                .collect::<Vec<_>>();
            let sha256 = hash_trades(&trades);
            (trades, sha256)
        }
        RepairSource::File => {
            let path = request.path.as_deref().ok_or_else(|| {
                RepairError::Invalid("source=file requires a relative path".to_string())
            })?;
            let path = safe_repair_path(spool_root, path)?;
            let metadata = std::fs::metadata(&path).map_err(|error| {
                RepairError::Store(format!("stat repair input {}: {error}", path.display()))
            })?;
            if metadata.len() > MAX_INPUT_BYTES {
                return Err(RepairError::Invalid(format!(
                    "repair input is {} bytes; limit is {MAX_INPUT_BYTES}",
                    metadata.len()
                )));
            }
            let bytes = std::fs::read(&path).map_err(|error| {
                RepairError::Store(format!("read repair input {}: {error}", path.display()))
            })?;
            let sha256 = blake3::hash(&bytes).to_hex().to_string();
            let trades =
                parse_repair_jsonl(&bytes, &request.symbol, request.from_us, request.to_us)?;
            (trades, sha256)
        }
    };
    if trades.is_empty() {
        return Err(RepairError::Conflict(format!(
            "no {} trades found in [{}, {})us; refusing to close a gap without input",
            request.symbol, request.from_us, request.to_us
        )));
    }
    Ok(LoadedRepairInput { trades, sha256 })
}

pub fn make_repair_id(now_ms: u64, sha256: &str) -> String {
    let suffix: String = sha256.chars().take(8).collect();
    format!("r{now_ms}-{suffix}")
}

fn bar_data_equal(left: &BarRow, right: &BarRow) -> bool {
    left.ts_us == right.ts_us
        && left.open == right.open
        && left.high == right.high
        && left.low == right.low
        && left.close == right.close
        && left.volume == right.volume
        && left.quote_volume == right.quote_volume
        && left.taker_base == right.taker_base
        && left.taker_quote == right.taker_quote
        && left.trades == right.trades
        && left.last_ts_us == right.last_ts_us
        && left.first_log == right.first_log
        && left.first_ord == right.first_ord
        && left.last_log == right.last_log
        && left.last_ord == right.last_ord
}

fn derive_interval_rows(trades: &[HistoryTrade], interval_ms: u64, gaps: &[BarGap]) -> Vec<BarRow> {
    let width_us = interval_ms.saturating_mul(1_000);
    if width_us == 0 {
        return Vec::new();
    }
    let mut windows: BTreeMap<u64, BarRow> = BTreeMap::new();
    for trade in trades {
        let ts_us = trade.ts_ms.saturating_mul(1_000);
        let window = ts_us / width_us * width_us;
        let row = windows.entry(window).or_insert_with(|| {
            let mut row = BarRow::new(window);
            row.source = SOURCE_ARCHIVE;
            row.sealed = true;
            row
        });
        row.apply_trade(trade);
    }
    windows
        .into_values()
        .filter(|row| {
            let row_end = row.ts_us.saturating_add(width_us);
            gaps.iter().any(|gap| {
                (gap.interval_ms.is_none() || gap.interval_ms == Some(interval_ms))
                    && row.ts_us < gap.end_us
                    && row_end > gap.start_us
            })
        })
        .collect()
}

/// Plans an exact repair from already-loaded trades and durable open gaps.
pub fn plan_repair(
    request: &RepairRequest,
    open_gaps: &[BarGap],
    input: LoadedRepairInput,
) -> Result<RepairPlan, RepairError> {
    let open: Vec<BarGap> = open_gaps.iter().filter(|gap| gap.open).cloned().collect();
    let overlaps = open
        .iter()
        .any(|gap| gap.end_us > request.from_us && gap.start_us < request.to_us);
    if !overlaps {
        return Err(RepairError::Conflict(format!(
            "no open gap overlaps [{}, {})us for {}",
            request.from_us, request.to_us, request.symbol
        )));
    }
    for gap in &open {
        let overlaps = gap.end_us > request.from_us && gap.start_us < request.to_us;
        let contained = gap.start_us >= request.from_us && gap.end_us <= request.to_us;
        if overlaps && !contained {
            return Err(RepairError::Conflict(format!(
                "repair range [{}, {})us partially overlaps open gap [{}, {})us; cover the exact gap range",
                request.from_us, request.to_us, gap.start_us, gap.end_us
            )));
        }
    }
    let mut gaps: Vec<BarGap> = open
        .into_iter()
        .filter(|gap| gap.start_us >= request.from_us && gap.end_us <= request.to_us)
        .collect();
    gaps.sort_by_key(|gap| (gap.start_us, gap.end_us, gap.interval_ms));
    if gaps.is_empty() {
        return Err(RepairError::Conflict(format!(
            "no open gap is fully contained in [{}, {})us for {}",
            request.from_us, request.to_us, request.symbol
        )));
    }
    let trades_inside_gaps = input
        .trades
        .iter()
        .filter(|trade| {
            let ts_us = trade.ts_ms.saturating_mul(1_000);
            gaps.iter()
                .any(|gap| ts_us >= gap.start_us && ts_us < gap.end_us)
        })
        .count();
    if trades_inside_gaps == 0 {
        return Err(RepairError::Conflict(
            "the supplied input has no trades inside the requested gaps; refusing to close them"
                .to_string(),
        ));
    }
    let mut intervals = BTreeSet::new();
    for gap in &gaps {
        match gap.interval_ms {
            Some(interval) => {
                intervals.insert(interval);
            }
            None => {
                intervals.insert(SEC_MS);
                intervals.insert(MIN_MS);
                intervals.insert(FIVE_MIN_MS);
            }
        }
    }
    let mut rows = Vec::new();
    for interval_ms in intervals {
        let rows_for_interval = derive_interval_rows(&input.trades, interval_ms, &gaps);
        for row in &rows_for_interval {
            decimal::validate_bar(row).map_err(|error| {
                RepairError::Invalid(format!("derived bar is invalid: {error}"))
            })?;
        }
        if !rows_for_interval.is_empty() {
            rows.push((interval_ms, rows_for_interval));
        }
    }
    if rows.is_empty() {
        return Err(RepairError::Conflict(
            "no repairable bar windows were derived from the supplied trades".to_string(),
        ));
    }
    let repair_id = make_repair_id(now_ms(), &input.sha256);
    Ok(RepairPlan {
        repair_id,
        request: request.clone(),
        input,
        gaps,
        rows,
    })
}

fn audit_detail(plan: &RepairPlan) -> String {
    let detail = format!(
        "repair={} actor={} sha256={}: {}",
        plan.repair_id,
        plan.request.actor,
        &plan.input.sha256[..plan.input.sha256.len().min(16)],
        plan.request.reason
    );
    detail.chars().take(240).collect()
}

fn audit_file_name(plan: &RepairPlan) -> String {
    format!(
        "repair:{}:{}:{}:{}-{}",
        plan.repair_id,
        plan.request.source.as_str(),
        plan.request.actor,
        plan.request.from_us,
        plan.request.to_us
    )
}

async fn append_failure_audit(
    store: &HistoryStore,
    symbol: &str,
    request: &RepairRequest,
    sha256: &str,
    trades: usize,
    status: &str,
) {
    let file_name = format!(
        "repair:{}:{}:{}:{}-{}",
        status,
        request.source.as_str(),
        request.actor,
        request.from_us,
        request.to_us
    );
    if let Err(error) =
        state::append_import(store, symbol, &file_name, sha256, trades as u64, status).await
    {
        tracing::warn!(%error, %symbol, "history repair audit row failed");
    }
}

/// Executes one explicit repair under the caller's durable writer fence.
pub async fn execute_repair(
    store: &HistoryStore,
    request: RepairRequest,
    spool_root: &Path,
    fence: u64,
) -> Result<RepairReport, RepairError> {
    let request = normalize_request(request)?;
    let symbol = request.symbol.clone();
    let loaded = match load_repair_input(spool_root, &request) {
        Ok(loaded) => loaded,
        Err(error) => {
            let empty_hash = hash_trades(&[]);
            append_failure_audit(
                store,
                &symbol,
                &request,
                &empty_hash,
                0,
                "repair-input-rejected",
            )
            .await;
            tracing::warn!(
                symbol = %symbol,
                from_us = request.from_us,
                to_us = request.to_us,
                actor = %request.actor,
                %error,
                "history repair input rejected"
            );
            return Err(error);
        }
    };
    let input_hash = loaded.sha256.clone();
    let input_trades = loaded.trades.len();
    let open_gaps = state::load_gaps(store, &symbol)
        .await
        .map_err(|error| RepairError::Store(format!("read open gaps for {symbol}: {error}")))?;
    let plan = match plan_repair(&request, &open_gaps, loaded) {
        Ok(plan) => plan,
        Err(error) => {
            append_failure_audit(
                store,
                &symbol,
                &request,
                &input_hash,
                input_trades,
                "repair-rejected",
            )
            .await;
            tracing::warn!(
                symbol = %symbol,
                from_us = request.from_us,
                to_us = request.to_us,
                actor = %request.actor,
                %error,
                "history repair rejected"
            );
            return Err(error);
        }
    };
    if let Err(error) = store.fence_check(&symbol, fence).await {
        append_failure_audit(
            store,
            &symbol,
            &request,
            &input_hash,
            input_trades,
            "repair-fence-rejected",
        )
        .await;
        tracing::warn!(
            symbol = %symbol,
            fence,
            %error,
            "history repair rejected: writer fence is not current"
        );
        return Err(RepairError::Conflict(format!(
            "history writer fence {fence} is not current for {symbol}: {error}"
        )));
    }

    let mut derived = RepairRowCounts {
        one_sec: 0,
        one_min: 0,
        five_min: 0,
    };
    let mut written = RepairRowCounts {
        one_sec: 0,
        one_min: 0,
        five_min: 0,
    };
    let mut revised = RepairRowCounts {
        one_sec: 0,
        one_min: 0,
        five_min: 0,
    };
    let mut unchanged = RepairRowCounts {
        one_sec: 0,
        one_min: 0,
        five_min: 0,
    };
    let revision_source = "repair";
    for (interval_ms, rows) in &plan.rows {
        derived.merge(*interval_ms, rows.len());
        let width_us = interval_ms.saturating_mul(1_000);
        let first_ts = rows.first().map_or(0, |row| row.ts_us);
        let last_end = rows
            .last()
            .map_or(first_ts, |row| row.ts_us.saturating_add(width_us));
        let existing = store
            .bars(*interval_ms, &symbol, first_ts, last_end)
            .await
            .map_err(|error| {
                RepairError::Store(format!(
                    "read existing {interval_ms}ms bars for {symbol}: {error}"
                ))
            })?;
        let existing: BTreeMap<u64, BarRow> =
            existing.into_iter().map(|row| (row.ts_us, row)).collect();
        let mut to_write = Vec::new();
        for row in rows {
            let mut row = row.clone();
            if let Some(old) = existing.get(&row.ts_us) {
                if old.sealed && bar_data_equal(old, &row) {
                    unchanged.merge(*interval_ms, 1);
                    continue;
                }
                if old.sealed {
                    row.sealed = true;
                    row.rev = old.rev.saturating_add(1);
                    let old_json = serde_json::to_string(old).unwrap_or_default();
                    let new_json = serde_json::to_string(&row).unwrap_or_default();
                    state::append_revision(
                        store,
                        &symbol,
                        super::interval_label(*interval_ms).unwrap_or("other"),
                        row.ts_us,
                        row.rev as u32,
                        &old_json,
                        &new_json,
                        revision_source,
                    )
                    .await
                    .map_err(|error| {
                        RepairError::Store(format!(
                            "append repair revision for {symbol} at {}us: {error}",
                            row.ts_us
                        ))
                    })?;
                    revised.merge(*interval_ms, 1);
                } else {
                    row.rev = old.rev;
                    revised.merge(*interval_ms, 1);
                }
            }
            row.sealed = true;
            row.source = SOURCE_ARCHIVE;
            to_write.push(row);
        }
        for chunk in to_write.chunks(REPAIR_BATCH_ROWS) {
            store
                .upsert_owned(*interval_ms, &symbol, chunk)
                .await
                .map_err(|error| {
                    RepairError::Store(format!(
                        "persist repaired {interval_ms}ms bars for {symbol}: {error}"
                    ))
                })?;
            written.merge(*interval_ms, chunk.len());
        }
    }
    if let Err(error) = store.fence_check(&symbol, fence).await {
        append_failure_audit(
            store,
            &symbol,
            &request,
            &input_hash,
            input_trades,
            "repair-fence-changed",
        )
        .await;
        tracing::warn!(
            symbol = %symbol,
            fence,
            %error,
            "history repair aborted: writer fence changed during repair"
        );
        return Err(RepairError::Conflict(format!(
            "history writer fence {fence} changed during repair of {symbol}: {error}"
        )));
    }

    let detail = audit_detail(&plan);
    for gap in &plan.gaps {
        state::append_gap(
            store,
            &symbol,
            gap.start_us,
            gap.end_us,
            false,
            gap.interval_ms,
            gap.reason,
            &detail,
        )
        .await
        .map_err(|error| {
            RepairError::Store(format!(
                "close repaired gap [{}, {})us for {symbol}: {error}",
                gap.start_us, gap.end_us
            ))
        })?;
    }
    let total_rows = (written.total() + unchanged.total()) as u64;
    state::append_import(
        store,
        &symbol,
        &audit_file_name(&plan),
        &plan.input.sha256,
        total_rows,
        "repair-applied",
    )
    .await
    .map_err(|error| RepairError::Store(format!("write repair audit for {symbol}: {error}")))?;

    let report = RepairReport {
        repair_id: plan.repair_id.clone(),
        symbol: symbol.clone(),
        from_us: plan.request.from_us,
        to_us: plan.request.to_us,
        actor: plan.request.actor.clone(),
        reason: plan.request.reason.clone(),
        source: plan.request.source.as_str().to_string(),
        input_sha256: plan.input.sha256.clone(),
        trades: plan.input.trades.len(),
        trades_inside_gaps: plan
            .input
            .trades
            .iter()
            .filter(|trade| {
                let ts_us = trade.ts_ms.saturating_mul(1_000);
                plan.gaps
                    .iter()
                    .any(|gap| ts_us >= gap.start_us && ts_us < gap.end_us)
            })
            .count(),
        rows_derived: derived,
        rows_written: written,
        rows_revised: revised,
        rows_unchanged: unchanged,
        gaps_closed: plan
            .gaps
            .iter()
            .map(|gap| RepairedGap {
                interval_ms: gap.interval_ms,
                start_us: gap.start_us,
                end_us: gap.end_us,
                reason: gap.reason,
            })
            .collect(),
        audit: format!(
            "bar_imports_{} status=repair-applied; bar_gaps detail repair={}",
            crate::config::history_table_name(&symbol),
            plan.repair_id
        ),
    };
    tracing::info!(
        symbol = %symbol,
        repair_id = %report.repair_id,
        actor = %report.actor,
        gaps = report.gaps_closed.len(),
        rows_written = report.rows_written.total(),
        rows_revised = report.rows_revised.total(),
        sha256 = %report.input_sha256,
        "history repair applied"
    );
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::decimal as history_decimal;
    use matchengine_raft::order_book::Fixed;

    fn trade(ts_ms: u64, price: &str, volume: &str, log_index: u64) -> HistoryTrade {
        let price: Fixed = history_decimal::parse(price).unwrap();
        let volume: Fixed = history_decimal::parse(volume).unwrap();
        HistoryTrade {
            symbol: "btcusd-270326".to_string(),
            symbol_id: 2,
            ts_ms,
            price,
            volume,
            quote_volume: price,
            taker_buy: true,
            log_index,
            ordinal: 0,
            market_seq: log_index,
        }
    }

    fn request(from_us: u64, to_us: u64) -> RepairRequest {
        RepairRequest {
            symbol: "btcusd-270326".to_string(),
            from_us,
            to_us,
            actor: "ops@lab".to_string(),
            reason: "restore archived window".to_string(),
            source: RepairSource::Spool,
            path: None,
            confirm: true,
            complete: true,
        }
    }

    fn gap(start_us: u64, end_us: u64, interval_ms: Option<u64>) -> BarGap {
        BarGap {
            start_us,
            end_us,
            open: true,
            noticed_us: 1,
            interval_ms,
            reason: state::GAP_REASON_FEED,
            detail: "feed input lost".to_string(),
        }
    }

    #[test]
    fn request_requires_confirmation_completion_and_bounds() {
        let mut req = request(1_000_000, 2_000_000);
        req.confirm = false;
        assert!(matches!(
            normalize_request(req),
            Err(RepairError::Invalid(_))
        ));
        let mut req = request(1_000_000, 2_000_000);
        req.complete = false;
        assert!(matches!(
            normalize_request(req),
            Err(RepairError::Invalid(_))
        ));
        let mut req = request(2_000_000, 2_000_000);
        req.confirm = true;
        assert!(matches!(
            normalize_request(req),
            Err(RepairError::Invalid(_))
        ));
        let mut req = request(1_000_000, 2_000_000);
        req.symbol = "BTCUSD-270326".to_string();
        req.actor = " ops ".to_string();
        req.reason = " restore ".to_string();
        let normalized = normalize_request(req).unwrap();
        assert_eq!(normalized.symbol, "btcusd-270326");
        assert_eq!(normalized.actor, "ops");
        assert_eq!(normalized.reason, "restore");
    }

    #[test]
    fn file_source_requires_safe_relative_path() {
        let mut req = request(1_000_000, 2_000_000);
        req.source = RepairSource::File;
        assert!(matches!(
            normalize_request(req.clone()),
            Err(RepairError::Invalid(_))
        ));
        req.path = Some("../escape.jsonl".to_string());
        assert!(matches!(
            normalize_request(req.clone()),
            Err(RepairError::Invalid(_))
        ));
        req.path = Some("repair/window.jsonl".to_string());
        assert!(normalize_request(req).is_ok());
    }

    #[test]
    fn jsonl_parser_rejects_wrong_symbol_range_and_bad_lines() {
        let line = serde_json::to_string(&trade(1_500, "100", "1", 1)).unwrap();
        let parsed =
            parse_repair_jsonl(line.as_bytes(), "btcusd-270326", 1_000_000, 2_000_000).unwrap();
        assert_eq!(parsed.len(), 1);
        assert!(
            parse_repair_jsonl(line.as_bytes(), "ethusd-270326", 1_000_000, 2_000_000).is_err()
        );
        assert!(
            parse_repair_jsonl(line.as_bytes(), "btcusd-270326", 1_600_000, 2_000_000).is_err()
        );
        assert!(parse_repair_jsonl(b"not json", "btcusd-270326", 1_000_000, 2_000_000).is_err());
        assert!(
            parse_repair_jsonl(b"", "btcusd-270326", 1_000_000, 2_000_000)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn file_source_reads_exact_window_and_hashes_input() {
        let root = std::env::temp_dir().join(format!("md-repair-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("repair")).unwrap();
        let first = serde_json::to_string(&trade(1_200, "100", "1", 1)).unwrap();
        let second = serde_json::to_string(&trade(1_500, "101", "2", 2)).unwrap();
        let bytes = format!("{first}\n{second}\n");
        std::fs::write(root.join("repair/window.jsonl"), bytes.as_bytes()).unwrap();
        let mut req = request(1_000_000, 2_000_000);
        req.source = RepairSource::File;
        req.path = Some("repair/window.jsonl".to_string());
        let req = normalize_request(req).unwrap();
        let loaded = load_repair_input(&root, &req).unwrap();
        assert_eq!(loaded.trades.len(), 2);
        assert_eq!(
            loaded.sha256,
            blake3::hash(bytes.as_bytes()).to_hex().to_string()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn spool_source_refuses_empty_or_missing_window() {
        let root = std::env::temp_dir().join(format!("md-repair-spool-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let req = normalize_request(request(1_000_000, 2_000_000)).unwrap();
        let error = load_repair_input(&root, &req).unwrap_err();
        assert!(matches!(error, RepairError::Conflict(_)), "{error}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn planner_rejects_partial_overlap_and_requires_trades_inside_gap() {
        let req = normalize_request(request(1_000_000, 5_000_000)).unwrap();
        let input = LoadedRepairInput {
            trades: vec![trade(3_000, "100", "1", 1)],
            sha256: "abcd1234".repeat(8),
        };
        let partial = vec![gap(500_000, 2_000_000, None)];
        assert!(matches!(
            plan_repair(&req, &partial, input.clone()),
            Err(RepairError::Conflict(_))
        ));
        let outside_trade = LoadedRepairInput {
            trades: vec![trade(9_000, "100", "1", 1)],
            sha256: "abcd1234".repeat(8),
        };
        let contained = vec![gap(2_000_000, 4_000_000, None)];
        assert!(matches!(
            plan_repair(&req, &contained, outside_trade),
            Err(RepairError::Conflict(_))
        ));
    }

    #[test]
    fn planner_derives_sealed_rows_for_every_interval_inside_gap() {
        let req = normalize_request(request(1_000_000, 4_000_000)).unwrap();
        let input = LoadedRepairInput {
            trades: vec![
                trade(1_100, "100", "1", 1),
                trade(1_600, "102", "2", 2),
                trade(2_100, "101", "3", 3),
            ],
            sha256: "abcd1234".repeat(8),
        };
        let gaps = vec![gap(1_000_000, 3_000_000, None)];
        let plan = plan_repair(&req, &gaps, input).unwrap();
        assert_eq!(plan.gaps.len(), 1);
        assert!(plan.repair_id.starts_with('r'));
        assert!(plan.repair_id.ends_with("abcd1234"));
        let intervals: Vec<u64> = plan.rows.iter().map(|(interval, _)| *interval).collect();
        assert_eq!(intervals, vec![SEC_MS, MIN_MS, FIVE_MIN_MS]);
        for (interval, rows) in &plan.rows {
            assert!(!rows.is_empty(), "interval {interval}");
            for row in rows {
                assert!(row.sealed);
                assert_eq!(row.source, SOURCE_ARCHIVE);
                let expected = if *interval == SEC_MS && row.ts_us == 1_000_000 {
                    2
                } else if *interval == SEC_MS {
                    1
                } else {
                    3
                };
                assert_eq!(row.trades, expected);
            }
        }
        let one_second = &plan.rows[0].1;
        assert_eq!(one_second.len(), 2);
        assert_eq!(one_second[0].open.to_string(), "100");
        assert_eq!(one_second[1].close.to_string(), "101");
    }

    #[test]
    fn interval_specific_gap_only_derives_that_interval() {
        let req = normalize_request(request(1_000_000, 3_000_000)).unwrap();
        let input = LoadedRepairInput {
            trades: vec![trade(1_200, "100", "1", 1)],
            sha256: "abcd1234".repeat(8),
        };
        let gaps = vec![gap(1_000_000, 2_000_000, Some(MIN_MS))];
        let plan = plan_repair(&req, &gaps, input).unwrap();
        assert_eq!(plan.rows.len(), 1);
        assert_eq!(plan.rows[0].0, MIN_MS);
    }

    #[tokio::test]
    async fn execute_repair_writes_rows_closes_exact_gap_and_audits() {
        let root = std::env::temp_dir().join(format!("md-repair-exec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("repair")).unwrap();
        let line = serde_json::to_string(&trade(1_200, "100", "1", 1)).unwrap();
        std::fs::write(root.join("repair/window.jsonl"), format!("{line}\n")).unwrap();
        let mut req = request(1_000_000, 3_000_000);
        req.source = RepairSource::File;
        req.path = Some("repair/window.jsonl".to_string());

        let gap_row = r#"{"code":0,"desc":"Success","data":[["2026-12-22T07:56:00.000000Z","1970-01-01T00:00:01.000000Z","1970-01-01T00:00:03.000000Z",true,null,2,"feed input lost"]]}"#;
        let state_row = r#"{"code":0,"desc":"Success","data":[["2026-12-22T07:56:00.000000Z","2026-12-22T07:29:39.000000Z","2026-12-21T14:33:00.000000Z",0,1,10,0,"writer-a",1]]}"#;
        let empty = r#"{"code":0,"desc":"Success","data":[]}"#;
        let url = crate::history::tdengine::respond_each(vec![
            gap_row, state_row, empty, empty, empty, empty, empty, empty, state_row, empty, empty,
        ])
        .await;
        let store = HistoryStore::new(&crate::config::HistoryConfig {
            url,
            ..crate::config::HistoryConfig::default()
        })
        .unwrap();
        let report = execute_repair(&store, req, &root, 1).await.unwrap();
        assert_eq!(report.symbol, "btcusd-270326");
        assert_eq!(report.gaps_closed.len(), 1);
        assert_eq!(report.gaps_closed[0].start_us, 1_000_000);
        assert_eq!(report.gaps_closed[0].end_us, 3_000_000);
        assert_eq!(report.rows_written.total(), 3);
        assert_eq!(report.trades, 1);
        assert!(report.audit.contains("bar_imports_btcusd_270326"));
        let _ = std::fs::remove_dir_all(&root);
    }

    async fn respond_each_counted(
        bodies: Vec<&'static str>,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;
        use std::sync::atomic::Ordering;
        use tokio::io::AsyncReadExt;
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&count);
        tokio::spawn(async move {
            for body in bodies {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut buffer = Vec::new();
                let mut chunk = [0_u8; 4096];
                let header_end = loop {
                    let Ok(size) = stream.read(&mut chunk).await else {
                        break 0;
                    };
                    if size == 0 {
                        break 0;
                    }
                    buffer.extend_from_slice(&chunk[..size]);
                    if let Some(position) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                        break position + 4;
                    }
                };
                if header_end == 0 {
                    continue;
                }
                let header = String::from_utf8_lossy(&buffer[..header_end]);
                let length = header.lines().find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                });
                if let Some(length) = length {
                    while buffer.len() < header_end + length {
                        let Ok(size) = stream.read(&mut chunk).await else {
                            break;
                        };
                        if size == 0 {
                            break;
                        }
                        buffer.extend_from_slice(&chunk[..size]);
                    }
                }
                counter.fetch_add(1, Ordering::SeqCst);
                let _ = stream
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            }
        });
        (url, count)
    }

    #[tokio::test]
    async fn missing_input_rejection_is_audited_and_keeps_gaps_open() {
        let root = std::env::temp_dir().join(format!("md-repair-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let empty = r#"{"code":0,"desc":"Success","data":[]}"#;
        let (url, requests) = respond_each_counted(vec![empty]).await;
        let store = HistoryStore::new(&crate::config::HistoryConfig {
            url,
            ..crate::config::HistoryConfig::default()
        })
        .unwrap();
        let req = normalize_request(request(1_000_000, 3_000_000)).unwrap();
        let error = execute_repair(&store, req, &root, 1).await.unwrap_err();
        assert!(matches!(error, RepairError::Conflict(_)), "{error}");
        assert!(
            requests.load(std::sync::atomic::Ordering::SeqCst) == 1,
            "rejected input attempt must append one bar_imports audit row"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn stale_fence_rejection_is_audited_before_any_write() {
        let root = std::env::temp_dir().join(format!("md-repair-fence-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("repair")).unwrap();
        let line = serde_json::to_string(&trade(1_200, "100", "1", 1)).unwrap();
        std::fs::write(root.join("repair/window.jsonl"), format!("{line}\n")).unwrap();

        let gap_row = r#"{"code":0,"desc":"Success","data":[["2026-12-22T07:56:00.000000Z","1970-01-01T00:00:01.000000Z","1970-01-01T00:00:03.000000Z",true,null,2,"feed input lost"]]}"#;
        let stale_state = r#"{"code":0,"desc":"Success","data":[["2026-12-22T07:56:00.000000Z","2026-12-22T07:29:39.000000Z","2026-12-21T14:33:00.000000Z",0,1,10,0,"writer-b",2]]}"#;
        let empty = r#"{"code":0,"desc":"Success","data":[]}"#;
        let (url, requests) = respond_each_counted(vec![gap_row, stale_state, empty]).await;
        let store = HistoryStore::new(&crate::config::HistoryConfig {
            url,
            ..crate::config::HistoryConfig::default()
        })
        .unwrap();
        let mut req = request(1_000_000, 3_000_000);
        req.source = RepairSource::File;
        req.path = Some("repair/window.jsonl".to_string());
        let req = normalize_request(req).unwrap();
        let error = execute_repair(&store, req, &root, 1).await.unwrap_err();
        assert!(matches!(error, RepairError::Conflict(_)), "{error}");
        assert!(error.to_string().contains("not current"), "{error}");
        assert!(
            requests.load(std::sync::atomic::Ordering::SeqCst) == 3,
            "stale fence attempt must query gaps, read the fence, then audit the rejection"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn safe_repair_path_rejects_traversal_and_directories() {
        let root = std::env::temp_dir().join(format!("md-repair-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("repair")).unwrap();
        std::fs::write(root.join("repair/in.jsonl"), b"{}\n").unwrap();
        assert!(safe_repair_path(&root, "repair/in.jsonl").is_ok());
        assert!(safe_repair_path(&root, "repair").is_err());
        assert!(safe_repair_path(&root, "../in.jsonl").is_err());
        assert!(safe_repair_path(&root, "/etc/passwd").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn repair_id_and_audit_detail_stay_within_schema_limits() {
        let req = normalize_request(request(1_000_000, 2_000_000)).unwrap();
        let input = LoadedRepairInput {
            trades: vec![trade(1_200, "100", "1", 1)],
            sha256: "deadbeef".repeat(8),
        };
        let plan = plan_repair(&req, &[gap(1_000_000, 2_000_000, None)], input).unwrap();
        assert_eq!(
            make_repair_id(123, "deadbeef".repeat(8).as_str()),
            "r123-deadbeef"
        );
        let detail = audit_detail(&plan);
        assert!(detail.contains("actor=ops@lab"), "{detail}");
        assert!(detail.contains("deadbeefdeadbeef"), "{detail}");
        assert!(detail.chars().count() <= 240);
        assert!(audit_file_name(&plan).len() <= 256);
    }
}
