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

use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_postgres::Client;
use tokio_postgres::NoTls;
use tokio_postgres::Transaction;

use crate::client::ClientError;
use crate::client::LedgerClient;
use matchengine_raft::order_book::OrderType;
use matchengine_raft::order_book::TimeInForce;
use matchengine_raft::order_book::VolumeUnit;

use crate::projection::ProjectedFill;
use crate::projection::ProjectedOrder;
use crate::projection::ProjectionDelta;
use crate::projection::ProjectionEntry;
use crate::projection::ProjectionFeedPage;
use crate::projection::ProjectionSnapshot;
use crate::projection::account_columns;
use crate::projection::fixed_decimal;
use crate::projection::id_decimal;
use crate::projection::order_side_code;
use crate::projection::outbox_kind_code;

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
}

impl Default for ProjectorConfig {
    fn default() -> Self {
        Self {
            stream: "spot-ledger".to_string(),
            batch_size: 512,
            poll_ms: 200,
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

fn attempts_i32(attempts: u32) -> Result<i32, ProjectorError> {
    i32::try_from(attempts)
        .map_err(|_| ProjectorError::Protocol(format!("attempts {attempts} exceeds integer")))
}

fn user_decimal(user: u64) -> String {
    user.to_string()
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
            replace_stream(&transaction, stream, snapshot).await?;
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
            for entry in &entries {
                write_entry(&transaction, stream, entry).await?;
            }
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

async fn write_entry(
    transaction: &Transaction<'_>,
    stream: &str,
    entry: &ProjectionEntry,
) -> Result<(), ProjectorError> {
    let seq = seq_i64(entry.seq)?;
    let entry_no = i32::try_from(entry.entry_no).map_err(|_| {
        ProjectorError::Protocol(format!("entry_no {} exceeds integer", entry.entry_no))
    })?;
    let hash = entry.payload_hash();
    let hash_slice = &hash[..];
    let inserted = transaction
        .execute(
            "INSERT INTO ledger_journal (stream, ledger_seq, entry_no, payload_hash)\n\
             VALUES ($1, $2, $3, $4)\n\
             ON CONFLICT (stream, ledger_seq, entry_no) DO NOTHING",
            &[&stream, &seq, &entry_no, &hash_slice],
        )
        .await?;
    if inserted == 0 {
        let existing = transaction
            .query_one(
                "SELECT payload_hash FROM ledger_journal\n\
                 WHERE stream = $1 AND ledger_seq = $2 AND entry_no = $3",
                &[&stream, &seq, &entry_no],
            )
            .await?;
        let existing: Vec<u8> = existing.get(0);
        if existing.as_slice() != hash_slice {
            return Err(ProjectorError::Protocol(format!(
                "ledger journal payload hash mismatch at {stream} seq {} entry {}",
                entry.seq, entry.entry_no
            )));
        }
    }
    transaction
        .execute(
            "INSERT INTO ledger_entries\n\
             (stream, ledger_seq, entry_no, ok, command_payload, response_payload)\n\
             VALUES ($1, $2, $3, $4, $5, $6)\n\
             ON CONFLICT (stream, ledger_seq, entry_no) DO NOTHING",
            &[
                &stream,
                &seq,
                &entry_no,
                &entry.ok,
                &entry.command_payload,
                &entry.response_payload,
            ],
        )
        .await?;
    apply_row_delta(transaction, stream, seq, &entry.delta).await
}

async fn replace_stream(
    transaction: &Transaction<'_>,
    stream: &str,
    snapshot: &ProjectionSnapshot,
) -> Result<(), ProjectorError> {
    for table in [
        "account_balances",
        "holds",
        "ledger_orders",
        "order_intents",
        "dispatch_outbox",
    ] {
        transaction
            .execute(
                &format!("DELETE FROM {table} WHERE stream = $1"),
                &[&stream],
            )
            .await?;
    }
    let seq = seq_i64(snapshot.seq)?;
    let delta = snapshot.clone().into_replace_delta();
    apply_row_delta(transaction, stream, seq, &delta).await?;
    // Current-state order rows were just replaced, but historical reads are
    // append-only: merge the retained snapshot orders into history without
    // deleting rows that aged out of ledger retention.
    for chunk in snapshot.orders.chunks(32) {
        futures::future::try_join_all(chunk.iter().map(|(order_id, order)| {
            upsert_order_history(transaction, stream, seq, *order_id, order)
        }))
        .await?;
    }
    Ok(())
}

fn order_kind_code(live: OrderType) -> i16 {
    match live {
        OrderType::Limit => 0,
        OrderType::Market => 1,
    }
}

fn volume_unit_code(unit: VolumeUnit) -> i16 {
    match unit {
        VolumeUnit::Base => 0,
        VolumeUnit::Quote => 1,
    }
}

fn time_in_force_label(tif: TimeInForce) -> &'static str {
    match tif {
        TimeInForce::Gtc | TimeInForce::Day => "GTC",
        TimeInForce::Ioc => "IOC",
        TimeInForce::Fok => "FOK",
        TimeInForce::Gtd(_) => "GTD",
    }
}

async fn upsert_order_history(
    transaction: &Transaction<'_>,
    stream: &str,
    seq: i64,
    order_id: u128,
    projected: &ProjectedOrder,
) -> Result<(), ProjectorError> {
    let order_id = id_decimal(order_id);
    let intent = &projected.intent;
    let user = user_decimal(intent.user);
    let target = intent.target.to_string();
    let client_key = id_decimal(intent.client_key);
    let side = order_side_code(intent.side);
    let base_asset = i64::from(intent.base_asset);
    let quote_asset = i64::from(intent.quote_asset);
    let price = fixed_decimal(intent.price);
    let volume = fixed_decimal(intent.volume);
    let filled = fixed_decimal(intent.filled_volume);
    let state = intent.state.as_str();
    let engine_id = intent.engine_id.map(|id| id.to_string());
    let engine_sequence = intent.engine_sequence.map(|id| id.to_string());
    let client_order_id = projected.client_order_id.as_deref();
    let engine_timestamp = i64::try_from(intent.engine_order.timestamp).map_err(|_| {
        ProjectorError::Protocol(format!(
            "engine timestamp {} exceeds bigint",
            intent.engine_order.timestamp
        ))
    })?;
    let order_kind = order_kind_code(intent.engine_order.live);
    let post_only = intent.engine_order.post_only;
    let time_in_force = time_in_force_label(intent.engine_order.tif);
    let stop_price = fixed_decimal(intent.engine_order.stop_price);
    let display_volume = fixed_decimal(intent.engine_order.display_volume);
    let volume_unit = volume_unit_code(intent.engine_order.volume_unit);
    let requested_volume = fixed_decimal(intent.engine_order.requested_volume);
    let created_seq = seq_i64(intent.created_seq)?;
    let updated_seq = seq_i64(intent.updated_seq)?;
    transaction
        .execute(
            "INSERT INTO spot_order_history
             (stream, order_id, user_id, target_id, client_key, side, base_asset, quote_asset,
              price, volume, filled_volume, state, cancel_pending, pending_amend,
              engine_id, engine_sequence, client_order_id, engine_timestamp, order_kind,
              post_only, time_in_force, stop_price, display_volume, volume_unit,
              requested_volume, created_seq, updated_seq, last_seq)
             VALUES ($1, CAST($2::text AS numeric(39, 0)), CAST($3::text AS numeric(39, 0)),
                     CAST($4::text AS numeric(39, 0)), CAST($5::text AS numeric(39, 0)), $6, $7, $8,
                     CAST($9::text AS numeric(39, 18)), CAST($10::text AS numeric(39, 18)),
                     CAST($11::text AS numeric(39, 18)), $12, $13, $14,
                     CAST($15::text AS numeric(39, 0)), CAST($16::text AS numeric(39, 0)),
                     $17, $18, $19, $20, $21,
                     CAST($22::text AS numeric(39, 18)), CAST($23::text AS numeric(39, 18)),
                     $24, CAST($25::text AS numeric(39, 18)), $26, $27, $28)
             ON CONFLICT (stream, order_id) DO UPDATE
             SET user_id = EXCLUDED.user_id, target_id = EXCLUDED.target_id,
                 client_key = EXCLUDED.client_key, side = EXCLUDED.side,
                 base_asset = EXCLUDED.base_asset, quote_asset = EXCLUDED.quote_asset,
                 price = EXCLUDED.price, volume = EXCLUDED.volume,
                 filled_volume = EXCLUDED.filled_volume, state = EXCLUDED.state,
                 cancel_pending = EXCLUDED.cancel_pending,
                 pending_amend = EXCLUDED.pending_amend, engine_id = EXCLUDED.engine_id,
                 engine_sequence = EXCLUDED.engine_sequence,
                 client_order_id = EXCLUDED.client_order_id,
                 engine_timestamp = EXCLUDED.engine_timestamp,
                 order_kind = EXCLUDED.order_kind, post_only = EXCLUDED.post_only,
                 time_in_force = EXCLUDED.time_in_force, stop_price = EXCLUDED.stop_price,
                 display_volume = EXCLUDED.display_volume, volume_unit = EXCLUDED.volume_unit,
                 requested_volume = EXCLUDED.requested_volume,
                 created_seq = EXCLUDED.created_seq, updated_seq = EXCLUDED.updated_seq,
                 last_seq = EXCLUDED.last_seq",
            &[
                &stream,
                &order_id,
                &user,
                &target,
                &client_key,
                &side,
                &base_asset,
                &quote_asset,
                &price,
                &volume,
                &filled,
                &state,
                &intent.cancel_pending,
                &intent.pending_amend.is_some(),
                &engine_id,
                &engine_sequence,
                &client_order_id,
                &engine_timestamp,
                &order_kind,
                &post_only,
                &time_in_force,
                &stop_price,
                &display_volume,
                &volume_unit,
                &requested_volume,
                &created_seq,
                &updated_seq,
                &seq,
            ],
        )
        .await?;
    Ok(())
}

async fn insert_fill(
    transaction: &Transaction<'_>,
    stream: &str,
    seq: i64,
    fill: &ProjectedFill,
) -> Result<(), ProjectorError> {
    let target = fill.target.to_string();
    let engine_id = fill.engine_id.to_string();
    let log_index = fill.log_index.to_string();
    let ordinal = i32::try_from(fill.ordinal).map_err(|_| {
        ProjectorError::Protocol(format!("fill ordinal {} exceeds integer", fill.ordinal))
    })?;
    let order_id = id_decimal(fill.order_id);
    let order_sequence = fill.order_sequence.to_string();
    let user = user_decimal(fill.user);
    let client_order_id = fill.client_order_id.as_deref();
    let side = order_side_code(fill.side);
    let is_maker = fill.is_maker;
    let price = fixed_decimal(fill.price);
    let volume = fixed_decimal(fill.volume);
    let notional = fixed_decimal(fill.notional);
    let fee = fixed_decimal(fill.fee);
    let fee_asset = i64::from(fill.fee_asset);
    let realized_pnl = fixed_decimal(fill.realized_pnl);
    let time_ms = i64::try_from(fill.time_ms).map_err(|_| {
        ProjectorError::Protocol(format!("fill time {} exceeds bigint", fill.time_ms))
    })?;
    let trade_id = fill.trade_id().to_string();
    transaction
        .execute(
            "INSERT INTO spot_fills
             (stream, target_id, engine_id, log_index, ordinal, order_id, order_sequence,
              user_id, client_order_id, side, is_maker, price, volume, notional, fee,
              fee_asset, realized_pnl, time_ms, trade_id, last_seq)
             VALUES ($1, CAST($2::text AS numeric(39, 0)), CAST($3::text AS numeric(39, 0)),
                     CAST($4::text AS numeric(39, 0)), $5, CAST($6::text AS numeric(39, 0)),
                     CAST($7::text AS numeric(39, 0)), CAST($8::text AS numeric(39, 0)),
                     $9, $10, $11, CAST($12::text AS numeric(39, 18)),
                     CAST($13::text AS numeric(39, 18)), CAST($14::text AS numeric(39, 18)),
                     CAST($15::text AS numeric(39, 18)), $16,
                     CAST($17::text AS numeric(39, 18)), $18, CAST($19::text AS numeric(39, 0)), $20)
             ON CONFLICT (stream, target_id, engine_id, log_index, ordinal, order_id)
             DO UPDATE SET order_sequence = EXCLUDED.order_sequence,
                           client_order_id = EXCLUDED.client_order_id,
                           is_maker = EXCLUDED.is_maker, fee = EXCLUDED.fee,
                           fee_asset = EXCLUDED.fee_asset, realized_pnl = EXCLUDED.realized_pnl,
                           time_ms = EXCLUDED.time_ms, trade_id = EXCLUDED.trade_id,
                           last_seq = EXCLUDED.last_seq",
            &[
                &stream,
                &target,
                &engine_id,
                &log_index,
                &ordinal,
                &order_id,
                &order_sequence,
                &user,
                &client_order_id,
                &side,
                &is_maker,
                &price,
                &volume,
                &notional,
                &fee,
                &fee_asset,
                &realized_pnl,
                &time_ms,
                &trade_id,
                &seq,
            ],
        )
        .await?;
    Ok(())
}

async fn apply_row_delta(
    transaction: &Transaction<'_>,
    stream: &str,
    seq: i64,
    delta: &ProjectionDelta,
) -> Result<(), ProjectorError> {
    macro_rules! write_rows {
        ($rows:expr, |$pattern:pat_param| $body:block) => {
            for chunk in $rows.chunks(32) {
                futures::future::try_join_all(
                    chunk.iter().map(|$pattern| async move $body)
                )
                .await?;
            }
        };
    }
    write_rows!(&delta.accounts, |(key, value)| {
        let columns = account_columns(key);
        let owner_user = user_decimal(columns.owner_user);
        let strategy_id = id_decimal(u128::from(columns.strategy_id));
        if let Some(balance) = value {
            let balance = fixed_decimal(*balance);
            transaction
                .execute(
                    "INSERT INTO account_balances\n\
                     (stream, owner_kind, owner_user, strategy_id, asset_id, bucket, balance, last_seq)\n\
                     VALUES ($1, $2, CAST($3::text AS numeric(39, 0)), CAST($4::text AS numeric(39, 0)),\n\
                             $5, $6, CAST($7::text AS numeric(39, 18)), $8)\n\
                     ON CONFLICT (stream, owner_kind, owner_user, strategy_id, asset_id, bucket)\n\
                     DO UPDATE SET balance = EXCLUDED.balance, last_seq = EXCLUDED.last_seq",
                    &[
                        &stream,
                        &columns.owner_kind,
                        &owner_user,
                        &strategy_id,
                        &columns.asset_id,
                        &columns.bucket,
                        &balance,
                        &seq,
                    ],
                )
                    .await?;
        } else {
            transaction
                .execute(
                    "DELETE FROM account_balances\n\
                     WHERE stream = $1 AND owner_kind = $2\n\
                       AND owner_user = CAST($3::text AS numeric(39, 0))\n\
                       AND strategy_id = CAST($4::text AS numeric(39, 0))\n\
                       AND asset_id = $5 AND bucket = $6",
                    &[
                        &stream,
                        &columns.owner_kind,
                        &owner_user,
                        &strategy_id,
                        &columns.asset_id,
                        &columns.bucket,
                    ],
                )
                .await?;
        }
        Ok::<(), ProjectorError>(())
    });
    write_rows!(&delta.holds, |(hold_id, value)| {
        let hold_id = id_decimal(*hold_id);
        if let Some(hold) = value {
            let user = user_decimal(hold.user);
            let order_id = hold.order_id.map(id_decimal);
            let asset_id = i64::from(hold.asset);
            let remaining = fixed_decimal(hold.remaining);
            transaction
                .execute(
                    "INSERT INTO holds\n\
                     (stream, hold_id, user_id, asset_id, remaining, order_id, last_seq)\n\
                     VALUES ($1, CAST($2::text AS numeric(39, 0)), CAST($3::text AS numeric(39, 0)),\n\
                             $4, CAST($5::text AS numeric(39, 18)), CAST($6::text AS numeric(39, 0)), $7)\n\
                     ON CONFLICT (stream, hold_id) DO UPDATE\n\
                     SET user_id = EXCLUDED.user_id, asset_id = EXCLUDED.asset_id,\n\
                         remaining = EXCLUDED.remaining, order_id = EXCLUDED.order_id,\n\
                         last_seq = EXCLUDED.last_seq",
                    &[
                        &stream,
                        &hold_id,
                        &user,
                        &asset_id,
                        &remaining,
                        &order_id,
                        &seq,
                    ],
                )
                    .await?;
        } else {
            transaction
                .execute(
                    "DELETE FROM holds WHERE stream = $1 AND hold_id = CAST($2::text AS numeric(39, 0))",
                    &[&stream, &hold_id],
                )
                    .await?;
        }
        Ok::<(), ProjectorError>(())
    });
    write_rows!(&delta.orders, |(order_id, value)| {
        let order_id = id_decimal(*order_id);
        if let Some(projected) = value {
            let intent = &projected.intent;
            let user = user_decimal(intent.user);
            let target = intent.target.to_string();
            let side = order_side_code(intent.side);
            let base_asset = i64::from(intent.base_asset);
            let quote_asset = i64::from(intent.quote_asset);
            let price = fixed_decimal(intent.price);
            let volume = fixed_decimal(intent.volume);
            let filled = fixed_decimal(intent.filled_volume);
            let state = intent.state.as_str();
            let engine_id = intent.engine_id.map(|id| id.to_string());
            let engine_sequence = intent.engine_sequence.map(|id| id.to_string());
            let hold_id = id_decimal(intent.hold_id);
            let hold_asset = i64::from(intent.hold_asset);
            let hold_amount = fixed_decimal(intent.hold_amount);
            let client_order_id = projected.client_order_id.as_deref();
            let placement_price = fixed_decimal(intent.placement_price);
            let placement_volume = fixed_decimal(intent.placement_volume);
            let placement_hold = fixed_decimal(intent.placement_hold_amount);
            let client_key = id_decimal(intent.client_key);
            let created_seq = seq_i64(intent.created_seq)?;
            let updated_seq = seq_i64(intent.updated_seq)?;
            transaction
                .execute(
                    "INSERT INTO ledger_orders\n\
                     (stream, order_id, user_id, target_id, side, base_asset, quote_asset,\n\
                      price, volume, filled_volume, state, cancel_pending, engine_id,\n\
                      engine_sequence, hold_id, hold_asset, hold_amount, client_order_id,\n\
                      created_seq, updated_seq, last_seq)\n\
                     VALUES ($1, CAST($2::text AS numeric(39, 0)), CAST($3::text AS numeric(39, 0)),\n\
                             CAST($4::text AS numeric(39, 0)), $5, $6, $7,\n\
                             CAST($8::text AS numeric(39, 18)), CAST($9::text AS numeric(39, 18)),\n\
                             CAST($10::text AS numeric(39, 18)), $11, $12,\n\
                             CAST($13::text AS numeric(39, 0)), CAST($14::text AS numeric(39, 0)),\n\
                             CAST($15::text AS numeric(39, 0)), $16, CAST($17::text AS numeric(39, 18)),\n\
                             $18, $19, $20, $21)\n\
                     ON CONFLICT (stream, order_id) DO UPDATE\n\
                     SET user_id = EXCLUDED.user_id, target_id = EXCLUDED.target_id,\n\
                         side = EXCLUDED.side, base_asset = EXCLUDED.base_asset,\n\
                         quote_asset = EXCLUDED.quote_asset, price = EXCLUDED.price,\n\
                         volume = EXCLUDED.volume, filled_volume = EXCLUDED.filled_volume,\n\
                         state = EXCLUDED.state, cancel_pending = EXCLUDED.cancel_pending,\n\
                         engine_id = EXCLUDED.engine_id,\n\
                         engine_sequence = EXCLUDED.engine_sequence,\n\
                         hold_id = EXCLUDED.hold_id, hold_asset = EXCLUDED.hold_asset,\n\
                         hold_amount = EXCLUDED.hold_amount,\n\
                         client_order_id = EXCLUDED.client_order_id,\n\
                         created_seq = EXCLUDED.created_seq,\n\
                         updated_seq = EXCLUDED.updated_seq, last_seq = EXCLUDED.last_seq",
                    &[
                        &stream,
                        &order_id,
                        &user,
                        &target,
                        &side,
                        &base_asset,
                        &quote_asset,
                        &price,
                        &volume,
                        &filled,
                        &state,
                        &intent.cancel_pending,
                        &engine_id,
                        &engine_sequence,
                        &hold_id,
                        &hold_asset,
                        &hold_amount,
                        &client_order_id,
                        &created_seq,
                        &updated_seq,
                        &seq,
                    ],
                )
                .await?;
            transaction
                .execute(
                    "INSERT INTO order_intents\n\
                     (stream, order_id, client_key, user_id, target_id, side,\n\
                      base_asset, quote_asset, placement_price, placement_volume,\n\
                      placement_hold_amount, hold_id, hold_asset, client_order_id,\n\
                      created_seq, updated_seq, last_seq)\n\
                     VALUES ($1, CAST($2::text AS numeric(39, 0)), CAST($3::text AS numeric(39, 0)),\n\
                             CAST($4::text AS numeric(39, 0)), CAST($5::text AS numeric(39, 0)), $6,\n\
                             $7, $8, CAST($9::text AS numeric(39, 18)),\n\
                             CAST($10::text AS numeric(39, 18)), CAST($11::text AS numeric(39, 18)),\n\
                             CAST($12::text AS numeric(39, 0)), $13, $14, $15, $16, $17)\n\
                     ON CONFLICT (stream, order_id) DO UPDATE\n\
                     SET client_key = EXCLUDED.client_key, user_id = EXCLUDED.user_id,\n\
                         target_id = EXCLUDED.target_id, side = EXCLUDED.side,\n\
                         base_asset = EXCLUDED.base_asset, quote_asset = EXCLUDED.quote_asset,\n\
                         placement_price = EXCLUDED.placement_price,\n\
                         placement_volume = EXCLUDED.placement_volume,\n\
                         placement_hold_amount = EXCLUDED.placement_hold_amount,\n\
                         hold_id = EXCLUDED.hold_id, hold_asset = EXCLUDED.hold_asset,\n\
                         client_order_id = EXCLUDED.client_order_id,\n\
                         created_seq = EXCLUDED.created_seq,\n\
                         updated_seq = EXCLUDED.updated_seq, last_seq = EXCLUDED.last_seq",
                    &[
                        &stream,
                        &order_id,
                        &client_key,
                        &user,
                        &target,
                        &side,
                        &base_asset,
                        &quote_asset,
                        &placement_price,
                        &placement_volume,
                        &placement_hold,
                        &hold_id,
                        &hold_asset,
                        &client_order_id,
                        &created_seq,
                        &updated_seq,
                        &seq,
                    ],
                )
                .await?;
        } else {
            transaction
                .execute(
                    "DELETE FROM ledger_orders WHERE stream = $1 AND order_id = CAST($2::text AS numeric(39, 0))",
                    &[&stream, &order_id],
                )
                .await?;
            transaction
                .execute(
                    "DELETE FROM order_intents WHERE stream = $1 AND order_id = CAST($2::text AS numeric(39, 0))",
                    &[&stream, &order_id],
                )
                    .await?;
        }
        Ok::<(), ProjectorError>(())
    });
    write_rows!(&delta.outbox, |((order_id, kind), value)| {
        let order_id = id_decimal(*order_id);
        let kind_code = outbox_kind_code(*kind);
        if let Some(record) = value {
            let state = record.state.as_str();
            let attempts = attempts_i32(record.attempts)?;
            let record_seq = seq_i64(record.seq)?;
            transaction
                .execute(
                    "INSERT INTO dispatch_outbox\n\
                     (stream, order_id, kind, state, attempts, seq, last_seq)\n\
                     VALUES ($1, CAST($2::text AS numeric(39, 0)), $3, $4, $5, $6, $7)\n\
                     ON CONFLICT (stream, order_id, kind) DO UPDATE\n\
                     SET state = EXCLUDED.state, attempts = EXCLUDED.attempts,\n\
                         seq = EXCLUDED.seq, last_seq = EXCLUDED.last_seq",
                    &[
                        &stream,
                        &order_id,
                        &kind_code,
                        &state,
                        &attempts,
                        &record_seq,
                        &seq,
                    ],
                )
                .await?;
        } else {
            transaction
                .execute(
                    "DELETE FROM dispatch_outbox\n\
                     WHERE stream = $1 AND order_id = CAST($2::text AS numeric(39, 0)) AND kind = $3",
                    &[&stream, &order_id, &kind_code],
                )
                    .await?;
        }
        Ok::<(), ProjectorError>(())
    });
    write_rows!(&delta.order_history, |(order_id, projected)| {
        upsert_order_history(transaction, stream, seq, *order_id, projected).await
    });
    write_rows!(&delta.fills, |fill| {
        insert_fill(transaction, stream, seq, fill).await
    });
    Ok(())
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
    let batch_size = config.batch_size.clamp(1, 4096);
    let poll = Duration::from_millis(config.poll_ms.max(1));
    let mut client: Option<Client> = None;
    let mut current_checkpoint = 0u64;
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
        let page = match ledger.projection_feed(current_checkpoint, batch_size).await {
            Ok(page) => page,
            Err(error) => {
                tracing::warn!(%error, "projection feed failed; retrying");
                wait_or_shutdown(&mut shutdown, poll).await;
                continue;
            }
        };
        let Some(active) = client.as_mut() else {
            continue;
        };
        match apply_page(active, &config.stream, &page).await {
            Ok(progress) => {
                let changed = progress.checkpoint != current_checkpoint || progress.did_work();
                current_checkpoint = progress.checkpoint;
                if progress.did_work() {
                    if progress.replaced {
                        tracing::info!(
                            stream = %config.stream,
                            checkpoint = progress.checkpoint,
                            entries = progress.applied_entries,
                            "projection snapshot replaced"
                        );
                    } else {
                        tracing::debug!(
                            stream = %config.stream,
                            checkpoint = progress.checkpoint,
                            entries = progress.applied_entries,
                            "projection batch applied"
                        );
                    }
                }
                if !changed || !progress.did_work() {
                    wait_or_shutdown(&mut shutdown, poll).await;
                }
            }
            Err(error) => {
                tracing::warn!(%error, stream = %config.stream, "projection batch failed; retrying");
                // Reconnect on connection-level failures; protocol errors keep
                // the same connection and checkpoint so they cannot advance it.
                if matches!(&error, ProjectorError::Postgres(pg) if pg.as_db_error().is_none()) {
                    client = None;
                }
                wait_or_shutdown(&mut shutdown, poll).await;
            }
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
        assert_eq!(attempts_i32(1).unwrap(), 1);
        assert!(attempts_i32(u32::MAX).is_err());
        assert_eq!(user_decimal(u64::MAX), u64::MAX.to_string());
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
