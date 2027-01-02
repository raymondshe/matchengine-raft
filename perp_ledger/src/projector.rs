//! PostgreSQL history projector for the perp ledger.

use std::fmt;
use std::time::Duration;
use std::time::Instant;

use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_postgres::Client;
use tokio_postgres::NoTls;
use tokio_postgres::Transaction;

use crate::client::ClientError;
use crate::client::PerpLedgerClient;
use crate::projection::ProjectionEntry;
use crate::projection::ProjectionFeedPage;

/// Ordered SQL migrations embedded in the binary.
pub const MIGRATIONS: &[(&str, &str)] = &[
    (
        "perp_0001_history",
        include_str!("../migrations/perp_0001_history.sql"),
    ),
    (
        "perp_0002_fill_order_sequence_index",
        include_str!("../migrations/perp_0002_fill_order_sequence_index.sql"),
    ),
    (
        "perp_0003_backfill_zero_timestamps",
        include_str!("../migrations/perp_0003_backfill_zero_timestamps.sql"),
    ),
];

/// Advisory-lock key serializing schema migrations across projector replicas.
const MIGRATION_LOCK_KEY: i64 = 0x5052_504a_4850_524a;

#[derive(Debug)]
pub enum ProjectorError {
    Postgres(tokio_postgres::Error),
    Ledger(ClientError),
    Protocol(String),
}

impl fmt::Display for ProjectorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Postgres(error) => write!(f, "perp projection postgres: {error}"),
            Self::Ledger(error) => write!(f, "perp projection ledger: {error}"),
            Self::Protocol(message) => write!(f, "perp projection protocol: {message}"),
        }
    }
}

impl std::error::Error for ProjectorError {}

impl From<tokio_postgres::Error> for ProjectorError {
    fn from(error: tokio_postgres::Error) -> Self {
        Self::Postgres(error)
    }
}

impl From<ClientError> for ProjectorError {
    fn from(error: ClientError) -> Self {
        Self::Ledger(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PagePlan {
    Noop {
        checkpoint: u64,
    },
    Replace {
        seq: u64,
    },
    Apply {
        entries: Vec<ProjectionEntry>,
        checkpoint: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectorProgress {
    pub checkpoint: u64,
    pub applied_entries: usize,
    pub replaced: bool,
}

impl ProjectorProgress {
    pub fn did_work(self) -> bool {
        self.applied_entries > 0 || self.replaced
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectorConfig {
    pub stream: String,
    pub batch_size: u32,
    pub poll_ms: u64,
    /// Maximum buffered feed entries committed in one PostgreSQL transaction.
    pub commit_max_entries: usize,
    /// Approximate buffered payload bytes that force a commit.
    pub commit_max_bytes: usize,
    /// Maximum age of the oldest buffered entry before one commit.
    pub commit_max_age_ms: u64,
}

impl Default for ProjectorConfig {
    fn default() -> Self {
        Self {
            stream: "perp-ledger".to_string(),
            batch_size: 512,
            poll_ms: 200,
            commit_max_entries: 1024,
            commit_max_bytes: 4 * 1024 * 1024,
            commit_max_age_ms: 1000,
        }
    }
}

/// Deterministic PostgreSQL advisory-lock key for one perp stream.
pub fn stream_lock_key(stream: &str) -> i64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"matchengine-perp-projection-lock:");
    hasher.update(stream.as_bytes());
    let bytes = hasher.finalize();
    i64::from_le_bytes(bytes.as_bytes()[..8].try_into().expect("8 bytes"))
}

pub fn plan_page(checkpoint: u64, page: &ProjectionFeedPage) -> Result<PagePlan, ProjectorError> {
    if let Some(snapshot) = &page.snapshot {
        if snapshot.seq == checkpoint {
            return Ok(PagePlan::Noop { checkpoint });
        }
        if snapshot.seq < checkpoint {
            return Err(ProjectorError::Protocol(format!(
                "perp ledger snapshot seq {} is behind projection checkpoint {checkpoint}",
                snapshot.seq
            )));
        }
        return Ok(PagePlan::Replace { seq: snapshot.seq });
    }
    let mut expected = checkpoint
        .checked_add(1)
        .ok_or_else(|| ProjectorError::Protocol("projection checkpoint overflow".to_string()))?;
    let mut entries = Vec::new();
    for entry in &page.entries {
        if entry.seq <= checkpoint {
            continue;
        }
        if entry.seq != expected {
            return Err(ProjectorError::Protocol(format!(
                "perp projection gap: checkpoint {checkpoint} expected seq {expected}, got {}",
                entry.seq
            )));
        }
        entries.push(entry.clone());
        expected = entry
            .seq
            .checked_add(1)
            .ok_or_else(|| ProjectorError::Protocol("projection seq overflow".to_string()))?;
    }
    if entries.is_empty() {
        return Ok(PagePlan::Noop { checkpoint });
    }
    let checkpoint = entries.last().map_or(checkpoint, |entry| entry.seq);
    Ok(PagePlan::Apply {
        entries,
        checkpoint,
    })
}

fn seq_i64(seq: u64) -> Result<i64, ProjectorError> {
    i64::try_from(seq)
        .map_err(|_| ProjectorError::Protocol(format!("sequence {seq} exceeds bigint")))
}

pub async fn connect(database_url: &str) -> Result<Client, ProjectorError> {
    let (client, connection) = tokio_postgres::connect(database_url, NoTls).await?;
    tokio::spawn(async move {
        if let Err(error) = connection.await {
            tracing::warn!(%error, "perp postgres projection connection closed");
        }
    });
    Ok(client)
}

pub async fn migrate(client: &mut Client) -> Result<(), ProjectorError> {
    let transaction = client.transaction().await?;
    transaction
        .execute("SELECT pg_advisory_xact_lock($1)", &[&MIGRATION_LOCK_KEY])
        .await?;
    transaction
        .batch_execute(
            "CREATE TABLE IF NOT EXISTS perp_schema_migrations (\n\
             version text PRIMARY KEY,\n\
             applied_at timestamptz NOT NULL DEFAULT now()\n\
             )",
        )
        .await?;
    for (version, sql) in MIGRATIONS {
        let applied = transaction
            .query_opt(
                "SELECT 1 FROM perp_schema_migrations WHERE version = $1",
                &[version],
            )
            .await?
            .is_some();
        if applied {
            continue;
        }
        transaction.batch_execute(sql).await?;
        transaction
            .execute(
                "INSERT INTO perp_schema_migrations (version) VALUES ($1)",
                &[version],
            )
            .await?;
    }
    transaction.commit().await?;
    Ok(())
}

pub async fn checkpoint(client: &Client, stream: &str) -> Result<Option<u64>, ProjectorError> {
    let row = client
        .query_opt(
            "SELECT projected_seq FROM perp_projector_checkpoint WHERE stream = $1",
            &[&stream],
        )
        .await?;
    Ok(row.map(|row| row.get::<_, i64>(0).max(0) as u64))
}

pub async fn apply_page(
    client: &mut Client,
    stream: &str,
    page: &ProjectionFeedPage,
) -> Result<ProjectorProgress, ProjectorError> {
    let transaction = client.transaction().await?;
    transaction
        .execute(
            "SELECT pg_advisory_xact_lock($1)",
            &[&stream_lock_key(stream)],
        )
        .await?;
    let current = transaction
        .query_opt(
            "SELECT projected_seq FROM perp_projector_checkpoint WHERE stream = $1",
            &[&stream],
        )
        .await?
        .map_or(0, |row| row.get::<_, i64>(0).max(0) as u64);
    let plan = plan_page(current, page)?;
    let progress = match plan {
        PagePlan::Noop { checkpoint } => ProjectorProgress {
            checkpoint,
            applied_entries: 0,
            replaced: false,
        },
        PagePlan::Replace { seq } => {
            let snapshot = page.snapshot.as_ref().ok_or_else(|| {
                ProjectorError::Protocol("replace plan without snapshot".to_string())
            })?;
            crate::projector_batch::replace_stream(&transaction, stream, snapshot).await?;
            set_checkpoint(&transaction, stream, seq).await?;
            ProjectorProgress {
                checkpoint: seq,
                applied_entries: 0,
                replaced: true,
            }
        }
        PagePlan::Apply {
            entries,
            checkpoint,
        } => {
            crate::projector_batch::write_entries(&transaction, stream, &entries).await?;
            set_checkpoint(&transaction, stream, checkpoint).await?;
            ProjectorProgress {
                checkpoint,
                applied_entries: entries.len(),
                replaced: false,
            }
        }
    };
    transaction.commit().await?;
    Ok(progress)
}

async fn set_checkpoint(
    transaction: &Transaction<'_>,
    stream: &str,
    seq: u64,
) -> Result<(), ProjectorError> {
    let seq = seq_i64(seq)?;
    transaction
        .execute(
            "INSERT INTO perp_projector_checkpoint (stream, projected_seq, updated_at)\n\
             VALUES ($1, $2, now())\n\
             ON CONFLICT (stream) DO UPDATE\n\
             SET projected_seq = EXCLUDED.projected_seq, updated_at = now()",
            &[&stream, &seq],
        )
        .await?;
    Ok(())
}

async fn wait_or_shutdown(shutdown: &mut watch::Receiver<bool>, wait: Duration) {
    if *shutdown.borrow() {
        return;
    }
    tokio::select! {
        _ = shutdown.changed() => {}
        _ = tokio::time::sleep(wait) => {}
    }
}

const ENTRY_BASE_BYTES: usize = 128;
const ENTRY_ROW_BYTES: usize = 256;

fn projection_entry_bytes(entry: &ProjectionEntry) -> usize {
    entry.command_payload.len()
        + entry.response_payload.len()
        + ENTRY_BASE_BYTES
        + (entry.delta.orders.len() + entry.delta.fills.len() + entry.delta.transfers.len())
            * ENTRY_ROW_BYTES
}

#[derive(Debug, Clone, Copy)]
struct BatchLimits {
    max_entries: usize,
    max_bytes: usize,
    max_age: Duration,
}

#[derive(Debug, Default)]
struct BatchAccumulator {
    entries: Vec<ProjectionEntry>,
    bytes: usize,
    started_at: Option<Instant>,
}

impl BatchAccumulator {
    fn push(&mut self, mut entries: Vec<ProjectionEntry>, now: Instant) {
        if self.entries.is_empty() && !entries.is_empty() {
            self.started_at = Some(now);
        }
        self.bytes += entries.iter().map(projection_entry_bytes).sum::<usize>();
        self.entries.append(&mut entries);
    }

    fn should_flush(&self, limits: &BatchLimits, now: Instant) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        self.entries.len() >= limits.max_entries
            || self.bytes >= limits.max_bytes
            || limits.max_age.is_zero()
            || self
                .started_at
                .is_some_and(|start| now.saturating_duration_since(start) >= limits.max_age)
    }

    fn wait_duration(&self, limits: &BatchLimits, poll: Duration, now: Instant) -> Duration {
        if self.entries.is_empty() {
            return poll;
        }
        let elapsed = self
            .started_at
            .map_or(Duration::ZERO, |start| now.saturating_duration_since(start));
        limits.max_age.saturating_sub(elapsed).min(poll)
    }

    fn take(&mut self) -> Vec<ProjectionEntry> {
        let entries = std::mem::take(&mut self.entries);
        self.bytes = 0;
        self.started_at = None;
        entries
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
        self.started_at = None;
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

async fn flush_accumulated(
    client: &mut Client,
    stream: &str,
    committed_checkpoint: u64,
    accumulator: &mut BatchAccumulator,
) -> Result<ProjectorProgress, ProjectorError> {
    let entries = accumulator.take();
    let head_seq = entries
        .last()
        .map_or(committed_checkpoint, |entry| entry.seq);
    let page = ProjectionFeedPage {
        after_seq: committed_checkpoint,
        head_seq,
        floor_seq: 0,
        entries,
        snapshot: None,
    };
    apply_page(client, stream, &page).await
}

pub async fn run(
    ledger: PerpLedgerClient,
    database_url: String,
    config: ProjectorConfig,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(), ProjectorError> {
    let page_size = config.batch_size.clamp(1, 4096);
    let poll = Duration::from_millis(config.poll_ms.max(1));
    let limits = BatchLimits {
        max_entries: config.commit_max_entries.max(1),
        max_bytes: config.commit_max_bytes.max(1),
        max_age: Duration::from_millis(config.commit_max_age_ms),
    };
    let mut client: Option<Client> = None;
    let mut current_checkpoint = 0u64;
    let mut fetch_checkpoint = 0u64;
    let mut accumulator = BatchAccumulator::default();
    loop {
        if *shutdown.borrow() {
            return Ok(());
        }
        if client.is_none() {
            match connect(&database_url).await {
                Ok(mut connected) => {
                    if let Err(error) = migrate(&mut connected).await {
                        tracing::warn!(%error, "perp projection migration failed; retrying");
                        wait_or_shutdown(&mut shutdown, poll).await;
                        continue;
                    }
                    match checkpoint(&connected, &config.stream).await {
                        Ok(value) => {
                            current_checkpoint = value.unwrap_or(0);
                            fetch_checkpoint = current_checkpoint;
                            accumulator.clear();
                            client = Some(connected);
                            tracing::info!(
                                stream = %config.stream,
                                checkpoint = current_checkpoint,
                                "perp projection database connected"
                            );
                        }
                        Err(error) => {
                            tracing::warn!(%error, "perp projection checkpoint read failed; retrying");
                            wait_or_shutdown(&mut shutdown, poll).await;
                            continue;
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "perp projection database connection failed; retrying");
                    wait_or_shutdown(&mut shutdown, poll).await;
                    continue;
                }
            }
        }

        if accumulator.should_flush(&limits, Instant::now()) {
            let entries = accumulator.len();
            let bytes = accumulator.bytes;
            let age_ms = accumulator
                .started_at
                .map_or(0, |started| started.elapsed().as_millis());
            let Some(active) = client.as_mut() else {
                continue;
            };
            match flush_accumulated(active, &config.stream, current_checkpoint, &mut accumulator)
                .await
            {
                Ok(progress) => {
                    current_checkpoint = progress.checkpoint;
                    fetch_checkpoint = current_checkpoint;
                    if progress.did_work() {
                        tracing::debug!(
                            stream = %config.stream,
                            checkpoint = progress.checkpoint,
                            entries = progress.applied_entries,
                            batch_entries = entries,
                            batch_bytes = bytes,
                            batch_age_ms = age_ms,
                            "perp projection batch applied"
                        );
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        stream = %config.stream,
                        "perp projection batch failed; retrying"
                    );
                    accumulator.clear();
                    fetch_checkpoint = current_checkpoint;
                    if matches!(
                        &error,
                        ProjectorError::Postgres(pg) if pg.as_db_error().is_none()
                    ) {
                        client = None;
                    }
                    wait_or_shutdown(&mut shutdown, poll).await;
                }
            }
            continue;
        }

        let page = match ledger.projection_feed(fetch_checkpoint, page_size).await {
            Ok(page) => page,
            Err(error) => {
                tracing::warn!(%error, "perp projection feed failed; retrying");
                wait_or_shutdown(&mut shutdown, poll).await;
                continue;
            }
        };

        if page.snapshot.is_some() {
            if !accumulator.is_empty() {
                let entries = accumulator.len();
                let bytes = accumulator.bytes;
                let age_ms = accumulator
                    .started_at
                    .map_or(0, |started| started.elapsed().as_millis());
                let Some(active) = client.as_mut() else {
                    continue;
                };
                match flush_accumulated(
                    active,
                    &config.stream,
                    current_checkpoint,
                    &mut accumulator,
                )
                .await
                {
                    Ok(progress) => {
                        current_checkpoint = progress.checkpoint;
                        fetch_checkpoint = current_checkpoint;
                        if progress.did_work() {
                            tracing::debug!(
                                stream = %config.stream,
                                checkpoint = progress.checkpoint,
                                entries = progress.applied_entries,
                                batch_entries = entries,
                                batch_bytes = bytes,
                                batch_age_ms = age_ms,
                                "perp projection batch applied before snapshot"
                            );
                        }
                    }
                    Err(error) => {
                        tracing::warn!(
                            %error,
                            stream = %config.stream,
                            "perp projection batch before snapshot failed; retrying"
                        );
                        accumulator.clear();
                        fetch_checkpoint = current_checkpoint;
                        if matches!(
                            &error,
                            ProjectorError::Postgres(pg) if pg.as_db_error().is_none()
                        ) {
                            client = None;
                        }
                        wait_or_shutdown(&mut shutdown, poll).await;
                    }
                }
                continue;
            }
            let Some(active) = client.as_mut() else {
                continue;
            };
            match apply_page(active, &config.stream, &page).await {
                Ok(progress) => {
                    current_checkpoint = progress.checkpoint;
                    fetch_checkpoint = current_checkpoint;
                    if progress.did_work() {
                        tracing::info!(
                            stream = %config.stream,
                            checkpoint = progress.checkpoint,
                            entries = progress.applied_entries,
                            "perp projection snapshot replaced"
                        );
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        stream = %config.stream,
                        "perp projection snapshot failed; retrying"
                    );
                    accumulator.clear();
                    fetch_checkpoint = current_checkpoint;
                    if matches!(
                        &error,
                        ProjectorError::Postgres(pg) if pg.as_db_error().is_none()
                    ) {
                        client = None;
                    }
                    wait_or_shutdown(&mut shutdown, poll).await;
                }
            }
            continue;
        }

        if page.entries.is_empty() {
            let wait = accumulator.wait_duration(&limits, poll, Instant::now());
            if !wait.is_zero() {
                wait_or_shutdown(&mut shutdown, wait).await;
            }
            continue;
        }

        let page_len = page.entries.len();
        let last_seq = page
            .entries
            .last()
            .map_or(fetch_checkpoint, |entry| entry.seq);
        let now = Instant::now();
        accumulator.push(page.entries, now);
        fetch_checkpoint = last_seq;
        if accumulator.should_flush(&limits, now) {
            continue;
        }
        if page_len == page_size as usize {
            continue;
        }
        let wait = accumulator.wait_duration(&limits, poll, now);
        if !wait.is_zero() {
            wait_or_shutdown(&mut shutdown, wait).await;
        }
    }
}

/// Spawns a projector loop on the current Tokio runtime.
pub fn spawn(
    ledger: PerpLedgerClient,
    database_url: String,
    config: ProjectorConfig,
    shutdown: watch::Receiver<bool>,
) -> JoinHandle<Result<(), ProjectorError>> {
    tokio::spawn(run(ledger, database_url, config, shutdown))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projection::ProjectionDelta;
    use crate::projection::ProjectionSnapshot;

    fn entry(seq: u64) -> ProjectionEntry {
        ProjectionEntry {
            seq,
            entry_no: 0,
            ok: true,
            command_payload: Vec::new(),
            response_payload: Vec::new(),
            delta: ProjectionDelta::default(),
        }
    }

    fn page(
        entries: Vec<ProjectionEntry>,
        snapshot: Option<ProjectionSnapshot>,
    ) -> ProjectionFeedPage {
        ProjectionFeedPage {
            after_seq: entries
                .first()
                .map_or(0, |entry| entry.seq.saturating_sub(1)),
            head_seq: entries
                .last()
                .map_or_else(|| snapshot.as_ref().map_or(0, |s| s.seq), |entry| entry.seq),
            floor_seq: 0,
            entries,
            snapshot,
        }
    }

    #[test]
    fn migrations_include_history_schema() {
        assert_eq!(MIGRATIONS.len(), 3);
        assert!(
            MIGRATIONS[0]
                .1
                .contains("CREATE TABLE IF NOT EXISTS perp_order_history")
        );
        assert!(
            MIGRATIONS[0]
                .1
                .contains("CREATE TABLE IF NOT EXISTS perp_fills")
        );
        assert!(
            MIGRATIONS[0]
                .1
                .contains("CREATE TABLE IF NOT EXISTS perp_transfers")
        );
        assert!(
            MIGRATIONS[0]
                .1
                .contains("CREATE TABLE IF NOT EXISTS perp_projector_checkpoint")
        );
        assert_eq!(MIGRATIONS[1].0, "perp_0002_fill_order_sequence_index");
        assert!(MIGRATIONS[1].1.contains("perp_fills_user_order_idx"));
        assert_eq!(MIGRATIONS[2].0, "perp_0003_backfill_zero_timestamps");
        assert!(MIGRATIONS[2].1.contains("perp_fills"));
        assert!(MIGRATIONS[2].1.contains("perp_order_history"));
        assert!(MIGRATIONS[2].1.contains("committed_at"));
    }

    #[test]
    fn plan_applies_contiguous_entries_and_skips_checkpointed() {
        let plan = plan_page(0, &page(vec![entry(1), entry(2)], None)).unwrap();
        assert_eq!(
            plan,
            PagePlan::Apply {
                entries: vec![entry(1), entry(2)],
                checkpoint: 2,
            }
        );
        let plan = plan_page(1, &page(vec![entry(1), entry(2)], None)).unwrap();
        assert_eq!(
            plan,
            PagePlan::Apply {
                entries: vec![entry(2)],
                checkpoint: 2,
            }
        );
        assert_eq!(
            plan_page(2, &page(vec![entry(2)], None)).unwrap(),
            PagePlan::Noop { checkpoint: 2 }
        );
    }

    #[test]
    fn plan_rejects_gaps_and_stale_snapshots() {
        let error = plan_page(0, &page(vec![entry(2)], None)).unwrap_err();
        assert!(error.to_string().contains("perp projection gap"));
        let error = plan_page(
            5,
            &page(
                vec![],
                Some(ProjectionSnapshot {
                    seq: 4,
                    orders: Vec::new(),
                    transfers: Vec::new(),
                }),
            ),
        )
        .unwrap_err();
        assert!(error.to_string().contains("behind projection checkpoint"));
        let plan = plan_page(
            5,
            &page(
                vec![],
                Some(ProjectionSnapshot {
                    seq: 5,
                    orders: Vec::new(),
                    transfers: Vec::new(),
                }),
            ),
        )
        .unwrap();
        assert_eq!(plan, PagePlan::Noop { checkpoint: 5 });
        let plan = plan_page(
            5,
            &page(
                vec![],
                Some(ProjectionSnapshot {
                    seq: 6,
                    orders: Vec::new(),
                    transfers: Vec::new(),
                }),
            ),
        )
        .unwrap();
        assert_eq!(plan, PagePlan::Replace { seq: 6 });
    }

    #[test]
    fn stream_lock_is_deterministic() {
        assert_eq!(stream_lock_key("a"), stream_lock_key("a"));
        assert_ne!(stream_lock_key("a"), stream_lock_key("b"));
        assert_eq!(seq_i64(4).unwrap(), 4);
        assert!(seq_i64(u64::MAX).is_err());
    }

    #[test]
    fn batch_accumulator_flushes_on_entries_age_and_take() {
        let now = Instant::now();
        let first = entry(1);
        let one_bytes = projection_entry_bytes(&first);
        let limits = BatchLimits {
            max_entries: 2,
            max_bytes: usize::MAX,
            max_age: Duration::from_millis(100),
        };
        let mut accumulator = BatchAccumulator::default();
        accumulator.push(vec![first], now);
        assert!(!accumulator.should_flush(&limits, now));
        assert_eq!(
            accumulator.wait_duration(&limits, Duration::from_millis(200), now),
            Duration::from_millis(100)
        );
        assert!(accumulator.should_flush(&limits, now + Duration::from_millis(100)));
        accumulator.push(vec![entry(2)], now);
        assert!(accumulator.should_flush(&limits, now));
        assert_eq!(accumulator.take().len(), 2);
        assert!(accumulator.is_empty());
        assert_eq!(accumulator.bytes, 0);

        let byte_limits = BatchLimits {
            max_entries: 100,
            max_bytes: one_bytes,
            max_age: Duration::from_secs(1),
        };
        accumulator.push(vec![entry(3)], now);
        assert!(accumulator.should_flush(&byte_limits, now));
    }

    #[tokio::test]
    async fn spawned_projector_exits_immediately_when_shutdown_is_set() {
        let ledger = PerpLedgerClient::connect_lazy_uri("http://127.0.0.1:1").unwrap();
        let (_, shutdown) = watch::channel(true);
        let task = spawn(
            ledger,
            "postgres://127.0.0.1:1/unused".to_string(),
            ProjectorConfig::default(),
            shutdown,
        );
        assert!(task.await.unwrap().is_ok());
        let config = ProjectorConfig::default();
        assert_eq!(config.stream, "perp-ledger");
        assert_eq!(config.batch_size, 512);
        assert_eq!(config.poll_ms, 200);
        assert_eq!(config.commit_max_entries, 1024);
        assert_eq!(config.commit_max_bytes, 4 * 1024 * 1024);
        assert_eq!(config.commit_max_age_ms, 1000);
        assert!(
            ProjectorProgress {
                checkpoint: 1,
                applied_entries: 1,
                replaced: false,
            }
            .did_work()
        );
        assert!(
            !ProjectorProgress {
                checkpoint: 1,
                applied_entries: 0,
                replaced: false,
            }
            .did_work()
        );
    }
}
