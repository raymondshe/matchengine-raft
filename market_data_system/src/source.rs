//! Feed ingestion.
//!
//! The production design consumes Aeron multicast. This reference implementation
//! uses the engine's existing `--market-data-log` JSONL file as its demo
//! transport: it replays the file from the start and follows new lines. The
//! `FrameSource` stream is the seam where an Aeron subscriber plugs in without
//! touching the assembler, hub or WebSocket layers.

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use futures_util::Stream;
use serde::Deserialize;
use tokio::fs::File;
use tokio::io::AsyncBufReadExt;
use tokio::io::BufReader;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use matchengine_raft::market_data::MarketMessage;
use matchengine_raft::market_data::request::SnapshotRequest;

/// One decoded feed item or a transport error.
pub type Item = io::Result<MarketMessage>;

/// Why a source can no longer prove that its sequenced tape is complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceErrorKind {
    /// A transport/poll failure may have dropped frames.
    Loss,
    /// The transport disconnected or is about to reconnect.
    Reconnect,
    /// The transport reconnected after a disconnect. The preceding
    /// `Reconnect` already invalidated the generation and requested the
    /// snapshot; this signal is the liveness confirmation.
    Reconnected,
    /// The watchdog detected a stalled source and requested one restart.
    Stalled,
    /// A frame could not be decoded, so its position is unknown.
    Decode,
    /// A decoded frame violated the feed's configured identity
    /// (`symbol_id`, subject/stream or body/stream consistency). The frame was
    /// discarded and the symbol is quarantined.
    Semantic,
}

impl SourceErrorKind {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Loss => "source_loss",
            Self::Reconnect => "source_reconnect",
            Self::Reconnected => "source_reconnected",
            Self::Stalled => "source_stalled",
            Self::Decode => "decode_error",
            Self::Semantic => "semantic_mismatch",
        }
    }
}

/// Typed source-loss signal carried by the existing `io::Result` stream.
///
/// Keeping the transport-neutral [`Item`] alias unchanged lets wrappers such as
/// the JSONL archiver forward errors without a parallel control channel. The
/// feed recovers the type through `io::Error::get_ref` and `Error::downcast_ref`.
#[derive(Debug, Clone)]
pub struct SourceError {
    kind: SourceErrorKind,
    source: &'static str,
    message: String,
    symbol_id: Option<u32>,
    stream_id: Option<u16>,
}

impl SourceError {
    pub fn loss(source: &'static str, message: impl Into<String>) -> Self {
        Self::new(SourceErrorKind::Loss, source, message)
    }

    pub fn reconnect(source: &'static str, message: impl Into<String>) -> Self {
        Self::new(SourceErrorKind::Reconnect, source, message)
    }

    pub fn reconnected(source: &'static str, message: impl Into<String>) -> Self {
        Self::new(SourceErrorKind::Reconnected, source, message)
    }

    /// Emitted once per stalled episode before the one restart attempt.
    pub fn stalled(source: &'static str, message: impl Into<String>) -> Self {
        Self::new(SourceErrorKind::Stalled, source, message)
    }

    pub fn decode(source: &'static str, message: impl Into<String>) -> Self {
        Self::new(SourceErrorKind::Decode, source, message)
    }

    /// A decoded frame contradicted the configured feed identity.
    pub fn semantic(source: &'static str, message: impl Into<String>) -> Self {
        Self::new(SourceErrorKind::Semantic, source, message)
    }

    fn new(kind: SourceErrorKind, source: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            source,
            message: message.into(),
            symbol_id: None,
            stream_id: None,
        }
    }

    pub fn with_symbol_id(mut self, symbol_id: u32) -> Self {
        self.symbol_id = Some(symbol_id);
        self
    }

    pub fn with_stream_id(mut self, stream_id: u16) -> Self {
        self.stream_id = Some(stream_id);
        self
    }

    pub fn kind(&self) -> SourceErrorKind {
        self.kind
    }

    pub fn source(&self) -> &'static str {
        self.source
    }

    pub fn symbol_id(&self) -> Option<u32> {
        self.symbol_id
    }

    pub fn stream_id(&self) -> Option<u16> {
        self.stream_id
    }

    pub fn into_io_error(self) -> io::Error {
        let kind = match self.kind {
            SourceErrorKind::Decode => io::ErrorKind::InvalidData,
            SourceErrorKind::Semantic => io::ErrorKind::InvalidData,
            SourceErrorKind::Reconnect
            | SourceErrorKind::Reconnected
            | SourceErrorKind::Stalled => io::ErrorKind::ConnectionAborted,
            SourceErrorKind::Loss => io::ErrorKind::ConnectionReset,
        };
        io::Error::new(kind, self)
    }
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {}: {}",
            self.source,
            self.kind.reason(),
            self.message
        )
    }
}

impl std::error::Error for SourceError {}

impl From<SourceError> for io::Error {
    fn from(error: SourceError) -> Self {
        error.into_io_error()
    }
}

/// Non-blocking handle used by WebSocket sessions and the feed to ask the
/// engine for a fresh depth snapshot on stream 2010.
///
/// This type is transport-neutral: the Aeron source hands the receiver to its
/// blocking publisher thread, and the NATS source keeps the async receiver in
/// its Tokio task. A full queue is reported to the caller and never blocks the
/// session.
#[derive(Clone, Debug)]
pub struct SnapshotRequester {
    queue: SnapshotQueue,
    symbol_id: u32,
    next_id: Arc<AtomicU64>,
    /// Last client-triggered request, shared by all cloned requesters for this
    /// symbol. Recovery/startup requests bypass it.
    gate: Arc<Mutex<Option<Instant>>>,
}

#[derive(Clone, Debug)]
enum SnapshotQueue {
    Blocking(std::sync::mpsc::SyncSender<SnapshotRequest>),
    Async(mpsc::Sender<SnapshotRequest>),
}

const SNAPSHOT_REQUEST_DEBOUNCE: Duration = Duration::from_secs(1);
const SNAPSHOT_QUEUE_CAPACITY: usize = 64;

impl SnapshotRequester {
    /// Creates a requester and the blocking receiver handed to the Aeron
    /// publisher thread.
    pub fn channel(symbol_id: u32) -> (Self, std::sync::mpsc::Receiver<SnapshotRequest>) {
        let (tx, rx) = std::sync::mpsc::sync_channel(SNAPSHOT_QUEUE_CAPACITY);
        (
            Self {
                queue: SnapshotQueue::Blocking(tx),
                symbol_id,
                next_id: Arc::new(AtomicU64::new(1)),
                gate: Arc::new(Mutex::new(None)),
            },
            rx,
        )
    }

    /// Creates a requester and the async receiver handed to a Tokio transport
    /// such as the NATS source.
    pub fn tokio_channel(symbol_id: u32) -> (Self, tokio::sync::mpsc::Receiver<SnapshotRequest>) {
        let (tx, rx) = mpsc::channel(SNAPSHOT_QUEUE_CAPACITY);
        (
            Self {
                queue: SnapshotQueue::Async(tx),
                symbol_id,
                next_id: Arc::new(AtomicU64::new(1)),
                gate: Arc::new(Mutex::new(None)),
            },
            rx,
        )
    }

    /// Queues one recovery/startup request. Never blocks; false means the
    /// bounded transport queue is full or the publisher has stopped.
    pub fn request(&self, depth_levels: u16) -> bool {
        let request = SnapshotRequest::new(
            self.symbol_id,
            depth_levels,
            self.next_id.fetch_add(1, Ordering::Relaxed),
        );
        match &self.queue {
            SnapshotQueue::Blocking(tx) => tx.try_send(request).is_ok(),
            SnapshotQueue::Async(tx) => tx.try_send(request).is_ok(),
        }
    }

    /// Client-triggered request, coalesced per symbol. A subscription storm on
    /// an empty cache produces at most one request per debounce window.
    pub fn request_coalesced(&self, depth_levels: u16) -> bool {
        let now = Instant::now();
        {
            let mut last = self.gate.lock().expect("snapshot gate lock");
            if last.is_some_and(|previous| now.duration_since(previous) < SNAPSHOT_REQUEST_DEBOUNCE)
            {
                return false;
            }
            *last = Some(now);
        }
        self.request(depth_levels)
    }
}

/// A stream of decoded market-data messages.
///
/// The production adapter (Aeron) and the demo adapters both implement this
/// stream; everything downstream is transport-agnostic.
pub trait FrameSource: Stream<Item = Item> + Send + Unpin + 'static {}

impl<T> FrameSource for T where T: Stream<Item = Item> + Send + Unpin + 'static {}

/// Boxed source handed to [`crate::start`].
pub type BoxedSource = Box<dyn FrameSource>;

/// One JSONL line: the node id plus the flattened [`MarketMessage`].
#[derive(Debug, Deserialize)]
struct JsonlRecord {
    #[allow(dead_code)]
    node_id: u64,
    #[serde(flatten)]
    message: MarketMessage,
}

/// A driverless source for tests.
pub fn channel_source(capacity: usize) -> (mpsc::Sender<Item>, BoxedSource) {
    let (tx, rx) = mpsc::channel(capacity);
    (tx, Box::new(ReceiverStream::new(rx)))
}

/// Replays `path` from the start and then follows appended lines.
///
/// The engine's JSONL sink is append-only; a restart appends replayed entries
/// again, which the assembler dedupes by `(stream, market_seq, sub_seq)`. A
/// truncated file is reopened from the beginning (a fresh deployment).
pub fn jsonl_source(path: PathBuf) -> BoxedSource {
    let (tx, rx) = mpsc::channel(4_096);
    tokio::spawn(async move {
        run_jsonl(path, tx).await;
    });
    Box::new(ReceiverStream::new(rx))
}

async fn run_jsonl(path: PathBuf, tx: mpsc::Sender<Item>) {
    let mut position = 0u64;
    loop {
        match open_and_read(&path, &mut position, &tx).await {
            ReadOutcome::Closed => return,
            ReadOutcome::Reopen => continue,
        }
    }
}

enum ReadOutcome {
    Closed,
    Reopen,
}

fn decode_jsonl_line(line: &str) -> Result<MarketMessage, SourceError> {
    serde_json::from_str::<JsonlRecord>(line)
        .map(|record| record.message)
        .map_err(|error| {
            // A syntactically valid record can still fail field decoding; keep
            // its symbol id when available so the feed can reject a misrouted
            // loss signal instead of stale-ing another symbol.
            let symbol_id = serde_json::from_str::<serde_json::Value>(line)
                .ok()
                .and_then(|value| value.get("symbol_id")?.as_u64())
                .and_then(|value| u32::try_from(value).ok());
            let mut signal =
                SourceError::decode("jsonl", format!("invalid market-data JSONL line: {error}"));
            if let Some(symbol_id) = symbol_id {
                signal = signal.with_symbol_id(symbol_id);
            }
            signal
        })
}

async fn open_and_read(path: &PathBuf, position: &mut u64, tx: &mpsc::Sender<Item>) -> ReadOutcome {
    let file = match File::open(path).await {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            tokio::time::sleep(Duration::from_millis(100)).await;
            return ReadOutcome::Reopen;
        }
        Err(error) => {
            let error = SourceError::loss("jsonl", format!("open failed: {error}")).into_io_error();
            if tx.send(Err(error)).await.is_err() {
                return ReadOutcome::Closed;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
            return ReadOutcome::Reopen;
        }
    };

    let mut reader = BufReader::new(file);
    let mut line = String::new();
    let mut pending = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) => {
                // EOF: wait for the writer to append, unless the file was
                // truncated or replaced underneath us.
                tokio::time::sleep(Duration::from_millis(50)).await;
                match reader.get_ref().metadata().await {
                    Ok(metadata) if metadata.len() < *position => {
                        let error = SourceError::reconnect(
                            "jsonl",
                            "file truncated or replaced; replaying from the beginning",
                        )
                        .into_io_error();
                        if tx.send(Err(error)).await.is_err() {
                            return ReadOutcome::Closed;
                        }
                        pending.clear();
                        *position = 0;
                        return ReadOutcome::Reopen;
                    }
                    Ok(_) => continue,
                    Err(error) => {
                        let error =
                            SourceError::loss("jsonl", format!("metadata read failed: {error}"))
                                .into_io_error();
                        if tx.send(Err(error)).await.is_err() {
                            return ReadOutcome::Closed;
                        }
                        pending.clear();
                        return ReadOutcome::Reopen;
                    }
                }
            }
            Ok(bytes) => {
                *position = position.saturating_add(bytes as u64);
                // A following read can catch the writer between the payload
                // and its newline. Keep the fragment and merge it with the
                // remainder instead of feeding a torn line to the decoder,
                // which would mark the symbol stale and require a resync.
                if !line.ends_with('\n') {
                    pending.push_str(&line);
                    continue;
                }
                let trimmed = if pending.is_empty() {
                    line.trim_end()
                } else {
                    pending.push_str(&line);
                    pending.trim_end()
                };
                if trimmed.is_empty() {
                    pending.clear();
                    continue;
                }
                let item = decode_jsonl_line(trimmed).map_err(SourceError::into_io_error);
                pending.clear();
                if tx.send(item).await.is_err() {
                    return ReadOutcome::Closed;
                }
            }
            Err(error) => {
                let error =
                    SourceError::loss("jsonl", format!("read failed: {error}")).into_io_error();
                if tx.send(Err(error)).await.is_err() {
                    return ReadOutcome::Closed;
                }
                pending.clear();
                return ReadOutcome::Reopen;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_errors_survive_the_io_result_boundary() {
        let error = SourceError::decode("jsonl", "bad frame")
            .with_symbol_id(7)
            .with_stream_id(2003)
            .into_io_error();
        let signal = error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<SourceError>())
            .expect("typed source error");
        assert_eq!(SourceErrorKind::Decode, signal.kind());
        assert_eq!("jsonl", signal.source());
        assert_eq!(Some(7), signal.symbol_id());
        assert_eq!(Some(2003), signal.stream_id());
    }

    #[test]
    fn malformed_jsonl_is_an_explicit_decode_error() {
        let error = decode_jsonl_line("{not-json").unwrap_err();
        assert_eq!(SourceErrorKind::Decode, error.kind());
        assert_eq!("jsonl", error.source());
        assert_eq!(None, error.symbol_id());
    }

    #[tokio::test]
    async fn partial_jsonl_line_waits_for_the_newline() {
        use std::io::Write;
        use std::time::SystemTime;
        use std::time::UNIX_EPOCH;

        use futures_util::StreamExt;
        use matchengine_raft::market_data::MessageBody;
        use matchengine_raft::market_data::STREAM_STATUS;
        use matchengine_raft::market_data::StatusRecord;

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "matchengine-jsonl-partial-{}-{nanos}",
            std::process::id()
        ));
        let message = MarketMessage {
            stream: STREAM_STATUS,
            flags: 0,
            market_seq: 1,
            sub_seq: 0,
            log_index: 2,
            ordinal: 0,
            epoch: 1,
            leader_id: 1,
            ts_ms: 1_001,
            symbol_id: 1,
            body: MessageBody::Status(StatusRecord {
                last_log_index: 2,
                last_ordinal: 0,
                last_market_seq: 1,
                last_sub_seq: 0,
                applied_index: 2,
                book_sequence: 1,
                pending_stops: 0,
            }),
        };
        let expected = message.clone();
        let mut record = serde_json::to_value(&message).unwrap();
        record["node_id"] = serde_json::json!(1);
        let line = serde_json::to_string(&record).unwrap();
        let split = line.len() / 2;
        std::fs::write(&path, &line[..split]).unwrap();

        let mut source = jsonl_source(path.clone());
        assert!(
            tokio::time::timeout(Duration::from_millis(250), source.next())
                .await
                .is_err(),
            "a torn JSONL line must not be decoded as a frame"
        );

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(&line.as_bytes()[split..]).unwrap();
        file.write_all(b"\n").unwrap();
        file.flush().unwrap();

        let item = tokio::time::timeout(Duration::from_secs(2), source.next())
            .await
            .expect("source timed out")
            .expect("source ended")
            .expect("source error");
        assert_eq!(expected, item);
        std::fs::remove_file(path).ok();
    }

    #[tokio::test]
    async fn client_snapshot_requests_are_coalesced_and_bounded() {
        let (requester, mut requests) = SnapshotRequester::tokio_channel(7);
        assert!(requester.request_coalesced(20));
        assert!(!requester.request_coalesced(20));
        assert!(requests.try_recv().is_ok());
        assert!(requests.try_recv().is_err());

        // Recovery/startup requests bypass the client debounce.
        assert!(requester.request(20));
        assert!(requests.try_recv().is_ok());

        // The transport queue itself is bounded.
        for _ in 0..SNAPSHOT_QUEUE_CAPACITY {
            assert!(requester.request(20));
        }
        assert!(!requester.request(20));
    }
}
