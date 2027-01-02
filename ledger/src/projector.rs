//! PostgreSQL projector for the spot ledger (#38a).
//!
//! The projector tails committed ledger entries from the ledger's
//! `ProjectionFeed` RPC. Each batch writes the journal rows, all row deltas and
//! the checkpoint in one PostgreSQL transaction. `(stream, ledger_seq,
//! entry_no)` and the checkpoint make retries exactly-once: a crash before
//! commit leaves neither rows nor checkpoint, and a retry after commit finds
//! the checkpoint already advanced and does not apply the batch again.
//!
//! When a checkpoint falls outside the ledger's bounded in-memory journal, the
//! feed returns a full snapshot. The projector replaces the stream's
//! current-state tables (`account_balances`, `holds`, `ledger_orders`,
//! `order_intents`, `dispatch_outbox`) and advances the checkpoint in one
//! transaction as well. `ledger_journal` and `ledger_entries` remain the
//! append-only record of entries the projector actually received: a snapshot
//! resync does not backfill skipped sequences, so those tables can have a
//! sequence gap until the #38b journal rebuild/backfill slice exists.

use std::fmt;
use std::time::Duration;
use std::time::Instant;

use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_postgres::Client;
use tokio_postgres::NoTls;
use tokio_postgres::Transaction;

use crate::client::ClientError;
use crate::client::LedgerClient;

use crate::projection::ProjectionEntry;
use crate::projection::ProjectionFeedPage;

/// Ordered SQL migrations embedded in the binary.
pub const MIGRATIONS: &[(&str, &str)] = &[
    (
        "0001_initial",
        include_str!("../migrations/0001_initial.sql"),
    ),
    (
        "0002_history",
        include_str!("../migrations/0002_history.sql"),
    ),
    (
        "0003_fill_order_sequence_index",
        include_str!("../migrations/0003_fill_order_sequence_index.sql"),
    ),
    (
        "0004_backfill_zero_timestamps",
        include_str!("../migrations/0004_backfill_zero_timestamps.sql"),
    ),
];

/// Advisory-lock key serializing schema migrations across projector replicas.
const MIGRATION_LOCK_KEY: i64 = 0x4d41_5443_4850_524a;

#[derive(Debug)]
pub enum ProjectorError {
    Postgres(tokio_postgres::Error),
    Ledger(ClientError),
    Protocol(String),
}

impl fmt::Display for ProjectorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Postgres(error) => write!(f, "projection postgres: {error}"),
            Self::Ledger(error) => write!(f, "projection ledger: {error}"),
            Self::Protocol(message) => write!(f, "projection protocol: {message}"),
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

/// What one locked transaction should do for a fetched page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PagePlan {
    /// The page is empty or already covered by the checkpoint.
    Noop { checkpoint: u64 },
    /// Replace the stream's projection tables from a full snapshot.
    Replace { seq: u64 },
    /// Apply these contiguous entries and advance the checkpoint to the last.
    Apply {
        entries: Vec<ProjectionEntry>,
        checkpoint: u64,
    },
}

/// Result of one `apply_page` transaction.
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

/// Projector worker settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectorConfig {
    /// Stable stream/cell key in PostgreSQL (for example `quick-spot-ledger`).
    pub stream: String,
    /// Maximum ledger entries requested per feed page (1..=4096).
    pub batch_size: u32,
    /// Idle poll interval while the ledger has no new committed entries.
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
            stream: "spot-ledger".to_string(),
            batch_size: 512,
            poll_ms: 200,
            commit_max_entries: 1024,
            commit_max_bytes: 4 * 1024 * 1024,
            commit_max_age_ms: 1000,
        }
    }
}

/// Deterministic PostgreSQL advisory-lock key for one stream.
pub fn stream_lock_key(stream: &str) -> i64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"matchengine-projection-lock:");
    hasher.update(stream.as_bytes());
    let bytes = hasher.finalize();
    i64::from_le_bytes(bytes.as_bytes()[..8].try_into().expect("8 bytes"))
}

/// Decides the transaction action from the locked checkpoint and fetched page.
///
/// Entries at or below the checkpoint are ignored so concurrent or repeated
/// feeds are idempotent. Entries above the checkpoint must be contiguous;
/// a gap is a hard error rather than an accepted partial batch. A conflicting
/// same-sequence payload is rejected by the journal payload-hash check when
/// rows are written.
pub fn plan_page(checkpoint: u64, page: &ProjectionFeedPage) -> Result<PagePlan, ProjectorError> {
    if let Some(snapshot) = &page.snapshot {
        if snapshot.seq == checkpoint {
            return Ok(PagePlan::Noop { checkpoint });
        }
        if snapshot.seq < checkpoint {
            return Err(ProjectorError::Protocol(format!(
                "ledger snapshot seq {} is behind projection checkpoint {checkpoint}",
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
                "projection gap: checkpoint {checkpoint} expected seq {expected}, got {}",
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

/// Connects to PostgreSQL and spawns the connection driver task.
pub async fn connect(database_url: &str) -> Result<Client, ProjectorError> {
    let (client, connection) = tokio_postgres::connect(database_url, NoTls).await?;
    tokio::spawn(async move {
        if let Err(error) = connection.await {
            tracing::warn!(%error, "postgres projection connection closed");
        }
    });
    Ok(client)
}

/// Applies ordered embedded SQL migrations under a transaction-scoped lock.
pub async fn migrate(client: &mut Client) -> Result<(), ProjectorError> {
    let transaction = client.transaction().await?;
    transaction
        .execute("SELECT pg_advisory_xact_lock($1)", &[&MIGRATION_LOCK_KEY])
        .await?;
    transaction
        .batch_execute(
            "CREATE TABLE IF NOT EXISTS schema_migrations (\n\
             version text PRIMARY KEY,\n\
             applied_at timestamptz NOT NULL DEFAULT now()\n\
             )",
        )
        .await?;
    for (version, sql) in MIGRATIONS {
        let applied = transaction
            .query_opt(
                "SELECT 1 FROM schema_migrations WHERE version = $1",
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
                "INSERT INTO schema_migrations (version) VALUES ($1)",
                &[version],
            )
            .await?;
    }
    transaction.commit().await?;
    Ok(())
}

/// Reads one stream's checkpoint, or `None` before the first projected batch.
pub async fn checkpoint(client: &Client, stream: &str) -> Result<Option<u64>, ProjectorError> {
    let row = client
        .query_opt(
            "SELECT projected_seq FROM projector_checkpoint WHERE stream = $1",
            &[&stream],
        )
        .await?;
    Ok(row.map(|row| row.get::<_, i64>(0).max(0) as u64))
}

/// Applies one feed page in a single PostgreSQL transaction.
///
/// A transaction-scoped advisory lock serializes concurrent projector replicas
/// for the same stream. The checkpoint is re-read after taking that lock, so a
/// stale replica observes the newer checkpoint and skips already-projected
/// entries instead of applying them again.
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
            "SELECT projected_seq FROM projector_checkpoint WHERE stream = $1",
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
            "INSERT INTO projector_checkpoint (stream, projected_seq, updated_at)\n\
             VALUES ($1, $2, now())\n\
             ON CONFLICT (stream) DO UPDATE\n\
             SET projected_seq = EXCLUDED.projected_seq, updated_at = now()",
            &[&stream, &seq],
        )
        .await?;
    Ok(())
}

const ENTRY_BASE_BYTES: usize = 128;
const ENTRY_ROW_BYTES: usize = 256;

fn projection_entry_bytes(entry: &ProjectionEntry) -> usize {
    entry.command_payload.len()
        + entry.response_payload.len()
        + ENTRY_BASE_BYTES
        + (entry.delta.accounts.len()
            + entry.delta.holds.len()
            + entry.delta.orders.len()
            + entry.delta.outbox.len()
            + entry.delta.order_history.len()
            + entry.delta.fills.len())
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

/// Runs the projector poll loop until `shutdown` becomes true or closed.
///
/// A PostgreSQL outage drops and reconnects the client; a ledger outage is
/// retried on the same checkpoint. The checkpoint is always read back from the
/// database after reconnect, so progress is never assumed from memory.
pub async fn run(
    ledger: LedgerClient,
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
                        tracing::warn!(%error, "projection migration failed; retrying");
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
                                "projection database connected"
                            );
                        }
                        Err(error) => {
                            tracing::warn!(%error, "projection checkpoint read failed; retrying");
                            wait_or_shutdown(&mut shutdown, poll).await;
                            continue;
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "projection database connection failed; retrying");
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
                            "projection batch applied"
                        );
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        stream = %config.stream,
                        "projection batch failed; retrying"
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
                tracing::warn!(%error, "projection feed failed; retrying");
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
                                "projection batch applied before snapshot"
                            );
                        }
                    }
                    Err(error) => {
                        tracing::warn!(
                            %error,
                            stream = %config.stream,
                            "projection batch before snapshot failed; retrying"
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
                // Re-fetch after advancing the checkpoint. The snapshot page
                // is recomputed from the new checkpoint and is never applied
                // on top of a stale in-memory batch.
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
                            "projection snapshot replaced"
                        );
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        stream = %config.stream,
                        "projection snapshot failed; retrying"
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
            // There may be a backlog; drain it before waiting for the age bound.
            continue;
        }
        let wait = accumulator.wait_duration(&limits, poll, now);
        if !wait.is_zero() {
            wait_or_shutdown(&mut shutdown, wait).await;
        }
    }
}

async fn wait_or_shutdown(shutdown: &mut watch::Receiver<bool>, duration: Duration) {
    if *shutdown.borrow() {
        return;
    }
    if duration.is_zero() {
        return;
    }
    tokio::select! {
        _ = shutdown.changed() => {}
        _ = tokio::time::sleep(duration) => {}
    }
}

/// Keeps `JoinHandle` referenced for callers that store the connection task.
pub type ConnectionTask = JoinHandle<()>;

/// Runs one `change` future with a timeout helper used by tests.
pub async fn with_timeout<F: std::future::Future>(
    duration: Duration,
    future: F,
) -> Option<F::Output> {
    tokio::time::timeout(duration, future).await.ok()
}

#[cfg(test)]
mod tests {
    use matchengine_raft::order_book::Fixed;

    use super::*;
    use crate::projection::ProjectionDelta;
    use crate::projection::ProjectionSnapshot;

    fn entry(seq: u64) -> ProjectionEntry {
        ProjectionEntry {
            seq,
            entry_no: 0,
            ok: true,
            command_payload: vec![seq as u8],
            response_payload: vec![seq as u8],
            delta: ProjectionDelta::default(),
        }
    }

    fn page(
        entries: Vec<ProjectionEntry>,
        snapshot: Option<ProjectionSnapshot>,
    ) -> ProjectionFeedPage {
        let head = entries.last().map_or(0, |e| e.seq);
        ProjectionFeedPage {
            after_seq: 0,
            head_seq: head,
            floor_seq: 0,
            entries,
            snapshot,
        }
    }

    #[test]
    fn migration_set_is_ordered_and_nonempty() {
        assert!(!MIGRATIONS.is_empty());
        let names: Vec<&str> = MIGRATIONS.iter().map(|(name, _)| *name).collect();
        assert_eq!(names.first().copied(), Some("0001_initial"));
        assert!(
            MIGRATIONS[0]
                .1
                .contains("CREATE TABLE projector_checkpoint")
        );
        assert!(MIGRATIONS[0].1.contains("numeric(39, 18)"));
        assert!(MIGRATIONS[0].1.contains("ledger_journal"));
        assert!(MIGRATIONS[0].1.contains("reconciliation_breaks"));
        assert!(names.contains(&"0003_fill_order_sequence_index"));
        assert!(MIGRATIONS.iter().any(|(name, sql)| {
            *name == "0003_fill_order_sequence_index" && sql.contains("spot_fills_user_order_idx")
        }));
        assert!(MIGRATIONS.iter().any(|(name, sql)| {
            *name == "0004_backfill_zero_timestamps"
                && sql.contains("spot_fills")
                && sql.contains("spot_order_history")
                && sql.contains("committed_at")
        }));
    }

    #[test]
    fn stream_lock_keys_are_stable_and_distinct() {
        let a = stream_lock_key("quick-spot-ledger");
        assert_eq!(a, stream_lock_key("quick-spot-ledger"));
        assert_ne!(a, stream_lock_key("quick-spot-ledger-1"));
        assert_ne!(a, MIGRATION_LOCK_KEY);
    }

    #[test]
    fn plan_page_applies_contiguous_entries_and_skips_duplicates() {
        let feed = page(vec![entry(1), entry(2), entry(3)], None);
        let plan = plan_page(0, &feed).unwrap();
        let PagePlan::Apply {
            entries,
            checkpoint,
        } = plan
        else {
            panic!("expected apply plan: {plan:?}");
        };
        assert_eq!(entries.len(), 3);
        assert_eq!(checkpoint, 3);

        // A concurrent projector already advanced to 2: skip 1/2, apply 3.
        let PagePlan::Apply {
            entries,
            checkpoint,
        } = plan_page(2, &feed).unwrap()
        else {
            panic!("expected apply");
        };
        assert_eq!(entries.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![3]);
        assert_eq!(checkpoint, 3);

        // Already current: no-op even when the page repeats history.
        let PagePlan::Noop { checkpoint } = plan_page(3, &feed).unwrap() else {
            panic!("expected noop");
        };
        assert_eq!(checkpoint, 3);
    }

    #[test]
    fn plan_page_rejects_gaps_and_overflow() {
        let feed = page(vec![entry(2)], None);
        let error = plan_page(0, &feed).unwrap_err();
        assert!(matches!(error, ProjectorError::Protocol(_)));
        assert!(error.to_string().contains("projection gap"));

        let mut overflow = entry(2);
        overflow.seq = u64::MAX;
        let feed = page(vec![overflow], None);
        assert!(
            plan_page(u64::MAX - 1, &feed)
                .unwrap_err()
                .to_string()
                .contains("overflow")
        );
        assert!(
            plan_page(u64::MAX, &feed)
                .unwrap_err()
                .to_string()
                .contains("overflow")
        );
    }

    #[test]
    fn plan_page_replaces_for_snapshot_and_rejects_rollback() {
        let snapshot = ProjectionSnapshot {
            seq: 10,
            accounts: vec![(
                crate::state::AccountKey::user(1, 2, crate::state::Bucket::Available),
                Fixed::from_units(5),
            )],
            holds: Vec::new(),
            orders: Vec::new(),
            outbox: Vec::new(),
        };
        let feed = ProjectionFeedPage {
            after_seq: 1,
            head_seq: 10,
            floor_seq: 8,
            entries: vec![entry(9)],
            snapshot: Some(snapshot.clone()),
        };
        assert_eq!(plan_page(1, &feed).unwrap(), PagePlan::Replace { seq: 10 });
        assert_eq!(
            plan_page(10, &feed).unwrap(),
            PagePlan::Noop { checkpoint: 10 }
        );
        let error = plan_page(11, &feed).unwrap_err();
        assert!(error.to_string().contains("behind projection checkpoint"));
    }

    #[test]
    fn snapshot_and_empty_pages_are_noops_when_current() {
        let feed = page(Vec::new(), None);
        assert_eq!(
            plan_page(7, &feed).unwrap(),
            PagePlan::Noop { checkpoint: 7 }
        );
        assert!(
            !ProjectorProgress {
                checkpoint: 7,
                applied_entries: 0,
                replaced: false,
            }
            .did_work()
        );
        assert!(
            ProjectorProgress {
                checkpoint: 8,
                applied_entries: 1,
                replaced: false,
            }
            .did_work()
        );
        assert!(ProjectorConfig::default().batch_size >= 1);
        assert!(ProjectorConfig::default().poll_ms >= 1);
    }

    #[test]
    fn row_encoding_helpers_check_ranges() {
        assert_eq!(seq_i64(1).unwrap(), 1);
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
        assert_eq!(
            accumulator.wait_duration(&limits, Duration::from_millis(200), now),
            Duration::from_millis(200)
        );
        accumulator.push(vec![first], now);
        assert!(!accumulator.should_flush(&limits, now));
        assert_eq!(
            accumulator.wait_duration(&limits, Duration::from_millis(200), now),
            Duration::from_millis(100)
        );
        assert!(accumulator.should_flush(&limits, now + Duration::from_millis(100)));
        accumulator.push(vec![entry(2)], now);
        assert!(accumulator.should_flush(&limits, now));
        let taken = accumulator.take();
        assert_eq!(taken.len(), 2);
        assert!(accumulator.is_empty());
        assert_eq!(accumulator.bytes, 0);
        assert!(accumulator.started_at.is_none());

        let byte_limits = BatchLimits {
            max_entries: 100,
            max_bytes: one_bytes,
            max_age: Duration::from_secs(1),
        };
        accumulator.push(vec![entry(3)], now);
        assert!(accumulator.should_flush(&byte_limits, now));

        let immediate = BatchLimits {
            max_entries: 100,
            max_bytes: usize::MAX,
            max_age: Duration::ZERO,
        };
        accumulator.clear();
        accumulator.push(vec![entry(4)], now);
        assert!(accumulator.should_flush(&immediate, now));
    }

    #[test]
    fn apply_page_noop_requires_no_database() {
        // Exercise the pure plan for a page with a stale checkpoint; the SQL
        // transaction path is covered by the env-gated integration test and
        // the live Postgres drill.
        let feed = page(vec![entry(1)], None);
        let empty = ProjectionFeedPage {
            after_seq: 1,
            head_seq: 1,
            floor_seq: 0,
            entries: Vec::new(),
            snapshot: None,
        };
        assert_eq!(
            plan_page(1, &empty).unwrap(),
            PagePlan::Noop { checkpoint: 1 }
        );
        assert!(matches!(
            plan_page(0, &feed).unwrap(),
            PagePlan::Apply { checkpoint: 1, .. }
        ));
    }

    #[tokio::test]
    async fn default_config_and_timeout_helper() {
        let config = ProjectorConfig::default();
        assert_eq!(config.stream, "spot-ledger");
        assert_eq!(config.batch_size, 512);
        assert_eq!(config.poll_ms, 200);
        assert_eq!(config.commit_max_entries, 1024);
        assert_eq!(config.commit_max_bytes, 4 * 1024 * 1024);
        assert_eq!(config.commit_max_age_ms, 1000);
        let result = with_timeout(Duration::from_secs(1), async { 42 }).await;
        assert_eq!(result, Some(42));
        let timeout = with_timeout(Duration::from_millis(1), async {
            tokio::time::sleep(Duration::from_secs(1)).await;
        })
        .await;
        assert!(timeout.is_none());
    }

    #[tokio::test]
    async fn run_retries_unavailable_dependencies_and_stops_on_shutdown() {
        let ledger = LedgerClient::connect_lazy_uri("http://127.0.0.1:1")
            .expect("lazy endpoint accepts an unreachable target");
        let config = ProjectorConfig {
            stream: "shutdown-test".to_string(),
            batch_size: 1,
            poll_ms: 1,
            ..Default::default()
        };
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let task = tokio::spawn(run(
            ledger,
            "postgres://invalid:invalid@127.0.0.1:1/unreachable".to_string(),
            config,
            shutdown_rx,
        ));
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = shutdown_tx.send(true);
        let result = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("projector loop must observe shutdown")
            .expect("task join");
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn error_variants_format_with_context() {
        assert!(
            ProjectorError::Protocol("gap".to_string())
                .to_string()
                .contains("gap")
        );
    }
}
