//! Rolling local trade spool for the historical writer.
//!
//! Every consumed trade is appended as one JSON line to
//! `<spool_dir>/<symbol>/<day>.trades`, where `day` is the UTC day number. The
//! file is fsynced on a short cadence by the writer task. A same-pod restart
//! replays from the newest bar cursor; a replacement pod with an empty spool
//! falls back to the bar row's own cursor.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::fs::File;
use std::fs::OpenOptions;
use std::io::BufRead;
use std::io::BufReader;
use std::io::BufWriter;
use std::io::Read;
use std::io::Seek;
use std::io::SeekFrom;
use std::io::Write;
use std::path::PathBuf;
use std::time::Instant;

use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::HistoryTrade;
use crate::config::history_table_name;

const DAY_MS: u64 = 86_400_000;
const TAIL_SCAN_BYTES: usize = 64 * 1024;
const MAX_TAIL_BYTES: u64 = 1024 * 1024;

type Writer = (u64, BufWriter<File>);

/// Finds the last newline at or before `len`, scanning backwards in bounded
/// chunks instead of loading the whole day file.
fn last_newline(file: &mut File, len: u64) -> std::io::Result<Option<u64>> {
    let mut buffer = vec![0u8; TAIL_SCAN_BYTES];
    let mut end = len;
    while end > 0 {
        let start = end.saturating_sub(buffer.len() as u64);
        let count = (end - start) as usize;
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut buffer[..count])?;
        if let Some(position) = buffer[..count].iter().rposition(|byte| *byte == b'\n') {
            return Ok(Some(start + position as u64));
        }
        end = start;
    }
    Ok(None)
}

/// Repairs one spool file ending:
/// - a complete JSON record without its trailing newline is kept and terminated;
/// - a partial/torn record is truncated to the previous newline.
fn repair_tail(path: &std::path::Path) -> std::io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(());
    }
    let tail_start = last_newline(&mut file, len)?.map_or(0, |position| position + 1);
    let tail_len = len.saturating_sub(tail_start);
    if tail_len == 0 {
        return Ok(());
    }
    if tail_len > MAX_TAIL_BYTES {
        file.set_len(tail_start)?;
        file.sync_data()?;
        return Ok(());
    }
    file.seek(SeekFrom::Start(tail_start))?;
    let mut tail = vec![0u8; tail_len as usize];
    file.read_exact(&mut tail)?;
    if serde_json::from_slice::<HistoryTrade>(&tail).is_ok() {
        file.seek(SeekFrom::End(0))?;
        file.write_all(b"\n")?;
    } else {
        file.set_len(tail_start)?;
    }
    file.sync_data()?;
    Ok(())
}

/// Repairs every writer file under the spool root. Called before the writer
/// actor starts, so no local append can race the truncation.
fn repair_tails(dir: &std::path::Path) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let files = match std::fs::read_dir(&path) {
            Ok(files) => files,
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "spool directory scan failed");
                continue;
            }
        };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().and_then(|value| value.to_str()) != Some("trades") {
                continue;
            }
            if let Err(error) = repair_tail(&path) {
                tracing::warn!(%error, path = %path.display(), "spool tail repair failed");
            }
        }
    }
    Ok(())
}

pub struct TradeSpool {
    dir: PathBuf,
    days: u64,
    /// Writer-specific files let replicas share an RWX spool PVC without
    /// interleaving buffered JSON writes. Replay reads every writer's files.
    writer_id: String,
    writers: HashMap<String, Writer>,
    last_sync: Instant,
}

impl TradeSpool {
    pub fn open(dir: impl Into<PathBuf>, days: u64, writer_id: &str) -> std::io::Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        repair_tails(&dir)?;
        Ok(Self {
            dir,
            days: days.max(1),
            writer_id: writer_file_id(writer_id),
            writers: HashMap::new(),
            last_sync: Instant::now(),
        })
    }

    fn day(ts_ms: u64) -> u64 {
        ts_ms / DAY_MS
    }

    fn path(&self, symbol: &str, day: u64) -> PathBuf {
        self.dir
            .join(history_table_name(symbol))
            .join(format!("{day}-{}.trades", self.writer_id))
    }

    pub fn append(&mut self, trade: &HistoryTrade) -> std::io::Result<()> {
        let day = Self::day(trade.ts_ms);
        let symbol = history_table_name(&trade.symbol);
        let needs_new = self
            .writers
            .get(&symbol)
            .is_none_or(|(current, _)| *current != day);
        if needs_new {
            if let Some((_, mut old)) = self.writers.remove(&symbol) {
                old.flush()?;
            }
            let path = self.path(&trade.symbol, day);
            std::fs::create_dir_all(path.parent().expect("spool file parent"))?;
            let file = OpenOptions::new().create(true).append(true).open(path)?;
            self.writers
                .insert(symbol.clone(), (day, BufWriter::new(file)));
        }
        let (_, writer) = self
            .writers
            .get_mut(&symbol)
            .expect("writer inserted above");
        serde_json::to_writer(&mut *writer, trade).map_err(std::io::Error::other)?;
        writer.write_all(b"\n")?;
        Ok(())
    }

    /// Flushes and drops one retired symbol's open spool writer so rotating
    /// chains do not retain one file handle and buffer per historical symbol.
    pub fn close_symbol(&mut self, symbol: &str) -> std::io::Result<()> {
        let symbol = history_table_name(symbol);
        if let Some((_, mut writer)) = self.writers.remove(&symbol) {
            writer.flush()?;
            writer.get_ref().sync_data()?;
        }
        Ok(())
    }

    /// Flush and fsync all open spool files. Call on the writer's 1 s cadence.
    pub fn sync(&mut self) -> std::io::Result<()> {
        for (_, writer) in self.writers.values_mut() {
            writer.flush()?;
            writer.get_ref().sync_data()?;
        }
        self.last_sync = Instant::now();
        Ok(())
    }

    pub fn since_sync(&self) -> std::time::Duration {
        self.last_sync.elapsed()
    }

    /// Replay trades strictly after `(log_index, ordinal)` for one symbol.
    pub fn replay(
        &self,
        symbol: &str,
        after: Option<(u64, u32)>,
    ) -> std::io::Result<Vec<HistoryTrade>> {
        let trades = self.read_symbol(symbol, None, None, None)?;
        Ok(trades
            .into_iter()
            .filter(|trade| {
                let position = (trade.log_index, trade.ordinal);
                after.is_none_or(|cursor| position > cursor)
            })
            .collect())
    }

    /// Exact retained inputs in `[from_ms, to_ms)`, deduplicated by engine
    /// position and ordered by log position for replay. Window re-derivation
    /// separately folds them in event-time order.
    pub fn replay_range(
        &self,
        symbol: &str,
        from_ms: u64,
        to_ms: u64,
    ) -> std::io::Result<Vec<HistoryTrade>> {
        self.read_symbol(symbol, Some(from_ms), Some(to_ms), None)
    }

    /// Same as `replay_range`, bounded by the trade currently being ingested.
    /// Startup replay must not fold queued future positions into an early row
    /// and then apply those positions a second time.
    pub fn replay_range_until(
        &mut self,
        symbol: &str,
        from_ms: u64,
        to_ms: u64,
        through: (u64, u32),
    ) -> std::io::Result<Vec<HistoryTrade>> {
        // The live append immediately before this command may still be in the
        // BufWriter. Make it visible to the exact-window read without forcing a
        // full fsync on every revision.
        let writer_key = history_table_name(symbol);
        if let Some((_, writer)) = self.writers.get_mut(&writer_key) {
            writer.flush()?;
        }
        self.read_symbol(symbol, Some(from_ms), Some(to_ms), Some(through))
    }

    fn read_symbol(
        &self,
        symbol: &str,
        from_ms: Option<u64>,
        to_ms: Option<u64>,
        through: Option<(u64, u32)>,
    ) -> std::io::Result<Vec<HistoryTrade>> {
        read_spool_range(&self.dir, symbol, from_ms, to_ms, through)
    }

    /// Remove spool files older than the configured retention window.
    pub fn prune(&self, now_ms: u64) -> std::io::Result<()> {
        let cutoff = Self::day(now_ms).saturating_sub(self.days);
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let files = match std::fs::read_dir(&path) {
                Ok(files) => files,
                Err(_) => continue,
            };
            for file in files.flatten() {
                let Some(day) = spool_file_day(&file.path()) else {
                    continue;
                };
                if day < cutoff {
                    let _ = std::fs::remove_file(file.path());
                }
            }
        }
        Ok(())
    }
}

/// Read-only spool scan used by startup replay, late-window revision and the
/// explicit repair path. It never opens writer handles or repairs tails; a
/// torn final record is ignored so a concurrent append cannot corrupt a read.
pub fn read_spool_range(
    root: &std::path::Path,
    symbol: &str,
    from_ms: Option<u64>,
    to_ms: Option<u64>,
    through: Option<(u64, u32)>,
) -> std::io::Result<Vec<HistoryTrade>> {
    let dir = root.join(history_table_name(symbol));
    let mut files = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("trades") {
                continue;
            }
            if let (Some(from), Some(to)) = (from_ms, to_ms) {
                let Some(day) = spool_file_day(&path) else {
                    continue;
                };
                let file_start = day.saturating_mul(DAY_MS);
                let file_end = file_start.saturating_add(DAY_MS);
                if file_end <= from || file_start >= to {
                    continue;
                }
            }
            files.push(path);
        }
    }
    files.sort();
    let mut by_position: BTreeMap<(u64, u32), HistoryTrade> = BTreeMap::new();
    for path in files {
        let file = File::open(&path)?;
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        loop {
            line.clear();
            let read = reader.read_line(&mut line)?;
            if read == 0 {
                break;
            }
            if line.trim().is_empty() {
                continue;
            }
            let trade: HistoryTrade = match serde_json::from_str(&line) {
                Ok(trade) => trade,
                Err(error) if !line.ends_with('\n') => {
                    // A replacement pod can observe the last append after
                    // the JSON bytes but before the newline. That record is
                    // incomplete for replay; the next restart repairs it.
                    tracing::warn!(
                        %error,
                        path = %path.display(),
                        "ignoring torn spool tail"
                    );
                    break;
                }
                Err(error) => {
                    return Err(std::io::Error::other(format!(
                        "invalid spool record in {}: {error}",
                        path.display()
                    )));
                }
            };
            if from_ms.is_some_and(|from| trade.ts_ms < from)
                || to_ms.is_some_and(|to| trade.ts_ms >= to)
                || through.is_some_and(|cursor| (trade.log_index, trade.ordinal) > cursor)
            {
                continue;
            }
            by_position
                .entry((trade.log_index, trade.ordinal))
                .or_insert(trade);
        }
    }
    Ok(by_position.into_values().collect())
}

/// Commands for the blocking spool actor. Sending these over a Tokio channel
/// keeps file writes, fsync and directory pruning off Tokio workers.
pub enum SpoolCommand {
    Append(HistoryTrade),
    Sync,
    Prune(u64),
    CloseSymbol(String),
    ReplayRange {
        symbol: String,
        from_ms: u64,
        to_ms: u64,
        through: (u64, u32),
        reply: oneshot::Sender<std::io::Result<Vec<HistoryTrade>>>,
    },
}

fn writer_file_id(writer_id: &str) -> String {
    let mut result: String = writer_id
        .chars()
        .take(64)
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                ch.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if result.is_empty() {
        result.push_str("writer");
    }
    result
}

fn spool_file_day(path: &std::path::Path) -> Option<u64> {
    let name = path.file_name()?.to_str()?;
    let stem = name.strip_suffix(".trades")?;
    stem.split_once('-')
        .map(|(day, _)| day)
        .unwrap_or(stem)
        .parse()
        .ok()
}

/// Takes ownership of an opened spool and runs it on a blocking thread. When
/// the async writer drops the sender, the actor flushes and exits.
pub fn actor(mut spool: TradeSpool) -> (mpsc::Sender<SpoolCommand>, JoinHandle<()>) {
    let (tx, mut rx) = mpsc::channel::<SpoolCommand>(8_192);
    let handle = tokio::task::spawn_blocking(move || {
        while let Some(command) = rx.blocking_recv() {
            match command {
                SpoolCommand::Append(trade) => {
                    if let Err(error) = spool.append(&trade) {
                        tracing::warn!(%error, "trade spool append failed");
                    }
                }
                SpoolCommand::Sync => {
                    if let Err(error) = spool.sync() {
                        tracing::warn!(%error, "trade spool fsync failed");
                    }
                }
                SpoolCommand::Prune(now_ms) => {
                    if let Err(error) = spool.prune(now_ms) {
                        tracing::warn!(%error, "trade spool prune failed");
                    }
                }
                SpoolCommand::CloseSymbol(symbol) => {
                    if let Err(error) = spool.close_symbol(&symbol) {
                        tracing::warn!(%error, %symbol, "trade spool close failed");
                    }
                }
                SpoolCommand::ReplayRange {
                    symbol,
                    from_ms,
                    to_ms,
                    through,
                    reply,
                } => {
                    let result = spool.replay_range_until(&symbol, from_ms, to_ms, through);
                    let _ = reply.send(result);
                }
            }
        }
        let _ = spool.sync();
    });
    (tx, handle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use matchengine_raft::order_book::Fixed;

    fn trade(symbol: &str, day: u64, log_index: u64, ordinal: u32) -> HistoryTrade {
        HistoryTrade {
            symbol: symbol.to_string(),
            symbol_id: 1,
            ts_ms: day * DAY_MS + 1_000,
            price: "1.085".parse::<Fixed>().unwrap(),
            volume: "1".parse::<Fixed>().unwrap(),
            quote_volume: "1.085".parse::<Fixed>().unwrap(),
            taker_buy: true,
            log_index,
            ordinal,
            market_seq: log_index,
        }
    }

    fn temp_dir(prefix: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn spool_repairs_a_torn_tail_on_open() {
        let dir = temp_dir("md-spool-torn");
        let mut spool = TradeSpool::open(&dir, 2, "writer-a").unwrap();
        spool.append(&trade("eurusd", 100, 1, 0)).unwrap();
        spool.append(&trade("eurusd", 100, 2, 0)).unwrap();
        spool.sync().unwrap();
        let path = spool.path("eurusd", 100);
        drop(spool);
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(br#"{"log_index":3"#).unwrap();
        file.sync_all().unwrap();
        drop(file);

        let spool = TradeSpool::open(&dir, 2, "writer-a").unwrap();
        assert_eq!(spool.replay("eurusd", None).unwrap().len(), 2);
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.ends_with('\n'));
        assert!(!content.contains(r#""log_index":3"#));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn spool_replay_ignores_a_torn_tail_without_startup_repair() {
        let dir = temp_dir("md-spool-torn-read");
        let mut spool = TradeSpool::open(&dir, 2, "writer-a").unwrap();
        spool.append(&trade("eurusd", 100, 1, 0)).unwrap();
        spool.append(&trade("eurusd", 100, 2, 0)).unwrap();
        spool.sync().unwrap();
        let path = spool.path("eurusd", 100);
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(br#"{"log_index":3"#).unwrap();
        file.sync_all().unwrap();
        drop(file);
        assert_eq!(spool.replay("eurusd", None).unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn spool_repair_keeps_a_complete_unterminated_record() {
        let dir = temp_dir("md-spool-unterminated");
        let mut spool = TradeSpool::open(&dir, 2, "writer-a").unwrap();
        spool.append(&trade("eurusd", 100, 1, 0)).unwrap();
        spool.append(&trade("eurusd", 100, 2, 0)).unwrap();
        spool.sync().unwrap();
        let path = spool.path("eurusd", 100);
        drop(spool);
        let mut content = std::fs::read(&path).unwrap();
        assert_eq!(content.last(), Some(&b'\n'));
        content.pop();
        std::fs::write(&path, &content).unwrap();

        let spool = TradeSpool::open(&dir, 2, "writer-a").unwrap();
        assert_eq!(spool.replay("eurusd", None).unwrap().len(), 2);
        let repaired = std::fs::read(&path).unwrap();
        assert_eq!(repaired.last(), Some(&b'\n'));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn spool_appends_replays_and_prunes() {
        let dir = std::env::temp_dir().join(format!("md-spool-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut spool = TradeSpool::open(&dir, 2, "writer-a").unwrap();
        spool.append(&trade("eurusd", 100, 1, 0)).unwrap();
        spool.append(&trade("eurusd", 100, 2, 0)).unwrap();
        spool.append(&trade("eurusd", 103, 3, 0)).unwrap();
        spool.sync().unwrap();

        assert_eq!(spool.replay("eurusd", None).unwrap().len(), 3);
        assert_eq!(spool.replay("eurusd", Some((1, 0))).unwrap().len(), 2);
        spool.prune(105 * DAY_MS).unwrap();
        assert_eq!(spool.replay("eurusd", None).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn close_symbol_flushes_and_drops_the_open_writer() {
        let dir = temp_dir("md-spool-close");
        let mut spool = TradeSpool::open(&dir, 2, "writer-a").unwrap();
        spool.append(&trade("eurusd", 100, 1, 0)).unwrap();
        spool.append(&trade("eurusd", 100, 2, 0)).unwrap();
        assert!(spool.writers.contains_key("eurusd"));
        spool.close_symbol("eurusd").unwrap();
        assert!(!spool.writers.contains_key("eurusd"));
        let path = spool.path("eurusd", 100);
        let rows = std::fs::read_to_string(path).unwrap();
        assert_eq!(2, rows.lines().count());
        // Replay still reads the durable spool after the writer handle closes.
        assert_eq!(spool.replay("eurusd", None).unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_spool_deduplicates_writers_and_reads_exact_ranges() {
        let dir = std::env::temp_dir().join(format!("md-spool-shared-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut first = TradeSpool::open(&dir, 2, "writer-a").unwrap();
        let mut second = TradeSpool::open(&dir, 2, "writer-b").unwrap();
        let early = trade("eurusd", 100, 1, 0);
        let mut late = trade("eurusd", 100, 2, 0);
        late.ts_ms += 2_000;
        first.append(&early).unwrap();
        second.append(&early).unwrap();
        second.append(&late).unwrap();
        first.sync().unwrap();
        second.sync().unwrap();

        let replayed = first.replay("eurusd", None).unwrap();
        assert_eq!(replayed.len(), 2);
        assert_eq!(replayed[0].log_index, 1);
        assert_eq!(replayed[1].log_index, 2);
        let range = first
            .replay_range("eurusd", 100 * DAY_MS, 100 * DAY_MS + 4_000)
            .unwrap();
        assert_eq!(range.len(), 2);
        assert_eq!(range[0].log_index, 1);
        let through_second = first
            .replay_range_until("eurusd", 100 * DAY_MS, 100 * DAY_MS + 4_000, (2, 0))
            .unwrap();
        assert_eq!(through_second.len(), 2);
        let through_first = first
            .replay_range_until("eurusd", 100 * DAY_MS, 100 * DAY_MS + 4_000, (1, 0))
            .unwrap();
        assert_eq!(through_first.len(), 1);
        assert_eq!(through_first[0].log_index, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
