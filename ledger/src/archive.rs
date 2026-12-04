//! Reader for the engine's `events_bridge` JSONL archive.
//!
//! The bridge appends one `MatchEvent` per line (plus an optional `node_id`)
//! after it has fsynced the previous page and before it advances its own
//! cursor. Replaying that file into the ledger is the out-of-band resync path
//! for a cursor that outlived the engine's retained event window.

use std::fmt;
use std::fs::File;
use std::io;
use std::io::BufRead;
use std::io::BufReader;
use std::path::Path;

use matchengine_raft::match_result::EventId;
use matchengine_raft::match_result::MatchEvent;
use serde::Deserialize;

use crate::ingest::IngestError;
use crate::ingest::engine_event_from_match;
use crate::types::EngineEvent;

/// One JSONL record: the bridge's optional node tag plus the flattened event.
#[derive(Debug, Deserialize)]
struct ArchiveRecord {
    #[serde(default, rename = "node_id")]
    _node_id: Option<u64>,
    #[serde(flatten)]
    event: MatchEvent,
}

#[derive(Debug)]
pub enum ArchiveError {
    Io(io::Error),
    Json {
        line: u64,
        source: serde_json::Error,
    },
    Ingest {
        line: u64,
        source: IngestError,
    },
}

impl fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "archive I/O: {error}"),
            Self::Json { line, source } => {
                write!(f, "archive line {line} is not a match event: {source}")
            }
            Self::Ingest { line, source } => {
                write!(f, "archive line {line} failed validation: {source}")
            }
        }
    }
}

impl std::error::Error for ArchiveError {}

impl From<io::Error> for ArchiveError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Sequential reader that skips events at or before the supplied cursor.
pub struct ArchiveReader {
    reader: BufReader<File>,
    last: Option<EventId>,
    line: u64,
}

impl ArchiveReader {
    pub fn open(path: impl AsRef<Path>, after: Option<EventId>) -> io::Result<Self> {
        Ok(Self {
            reader: BufReader::new(File::open(path)?),
            last: after,
            line: 0,
        })
    }

    /// Reads at most `limit` applicable events. Duplicate lines from a bridge
    /// restart are skipped because event ids are ordered and stable.
    pub fn next_batch(&mut self, limit: usize) -> Result<Vec<EngineEvent>, ArchiveError> {
        let mut events = Vec::with_capacity(limit.min(1024));
        let mut line = String::new();
        while events.len() < limit {
            line.clear();
            if self.reader.read_line(&mut line)? == 0 {
                break;
            }
            self.line = self.line.saturating_add(1);
            let record = line.trim();
            if record.is_empty() {
                continue;
            }
            let record: ArchiveRecord =
                serde_json::from_str(record).map_err(|source| ArchiveError::Json {
                    line: self.line,
                    source,
                })?;
            if self.last.is_some_and(|last| record.event.event_id <= last) {
                continue;
            }
            let event =
                engine_event_from_match(&record.event).map_err(|source| ArchiveError::Ingest {
                    line: self.line,
                    source,
                })?;
            self.last = Some(event.event_id);
            events.push(event);
        }
        Ok(events)
    }

    pub fn last_event_id(&self) -> Option<EventId> {
        self.last
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::time::SystemTime;
    use std::time::UNIX_EPOCH;

    use matchengine_raft::match_result::MatchEventKind;
    use matchengine_raft::order_book::Fixed;
    use matchengine_raft::order_book::MatchErrors;
    use matchengine_raft::order_book::OrderSide;
    use matchengine_raft::order_book::VolumeUnit;
    use serde::Serialize;

    use super::*;

    #[derive(Serialize)]
    struct Line<'a> {
        node_id: u64,
        #[serde(flatten)]
        event: &'a MatchEvent,
    }

    fn rested(log_index: u64, sequence: u64) -> MatchEvent {
        MatchEvent {
            event_id: EventId {
                log_index,
                ordinal: 0,
            },
            kind: MatchEventKind::Rested,
            order_sequence: sequence,
            side: OrderSide::Buy,
            counterparty_sequence: None,
            previous_sequence: None,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            quote_volume: Fixed::ZERO,
            volume_unit: VolumeUnit::Base,
            taker_fee_asset: None,
            maker_fee_asset: None,
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
            error: MatchErrors::NONE,
            reason: None,
        }
    }

    fn write_archive(events: &[MatchEvent]) -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "matchengine-ledger-archive-{}-{}-{}.jsonl",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let mut file = std::fs::File::create(&path).unwrap();
        for event in events {
            let line = serde_json::to_string(&Line { node_id: 7, event }).unwrap();
            writeln!(file, "{line}").unwrap();
        }
        path
    }

    #[test]
    fn skips_the_cursor_and_duplicate_lines() {
        let first = rested(1, 10);
        let second = rested(2, 11);
        let path = write_archive(&[first, second, second]);
        let mut reader = ArchiveReader::open(
            &path,
            Some(EventId {
                log_index: 1,
                ordinal: 0,
            }),
        )
        .unwrap();
        let events = reader.next_batch(10).unwrap();
        assert_eq!(1, events.len());
        assert_eq!(2, events[0].event_id.log_index);
        assert_eq!(11, events[0].order_sequence);
        assert_eq!(reader.last_event_id().unwrap().log_index, 2);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn limits_batches_without_losing_the_reader_position() {
        let path = write_archive(&[rested(1, 10), rested(2, 11), rested(3, 12)]);
        let mut reader = ArchiveReader::open(&path, None).unwrap();
        assert_eq!(2, reader.next_batch(2).unwrap().len());
        let rest = reader.next_batch(2).unwrap();
        assert_eq!(1, rest.len());
        assert_eq!(3, rest[0].event_id.log_index);
        assert!(reader.next_batch(2).unwrap().is_empty());
        let _ = std::fs::remove_file(path);
    }
}
